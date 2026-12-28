//! The core thread: owns the backend, runs commands one at a time (attachment loads beside
//! them), sends events.
//!
//! Shape from `research/rust-best-practices.md` §4 and `research/qt-bridges-best-practices.md`
//! §5: one dedicated thread with a `current_thread` runtime and a `LocalSet` (presage is
//! `!Send`), bounded channels both ways, and a cancellation token for shutdown.

use futures_util::StreamExt as _;
use futures_util::stream::FuturesUnordered;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use tokio::time::Instant;

use crate::api::{
    API_VERSION, AccountSummary, Command, DEVICE_NAME_MAX_CHARS, ErrorCode, Event,
    LINK_TIMEOUT_MAX_SECS, LOAD_MESSAGES_MAX, LOG_LINES_MAX, REACTION_MAX_CHARS,
    SEND_FILE_MAX_BYTES, SEND_FILES_MAX, SEND_FILES_TOTAL_MAX_BYTES, StartupFailure, StartupState,
    TEXT_MAX_CHARS,
};
use crate::app_lock::{Accounts, LockError, MemoryLock};
use crate::backend::{
    Backend, BackendError, BackendErrorKind, CatchUp, ChatResponse, HeldFile, OutgoingFile, Update,
};
use crate::chat::{ATTACHMENT_DATA_MAX_BYTES, VIDEO_MAX_BYTES};
use crate::chat::{ChatId, Message, MessageId, content_type_for};
use crate::db::AppDb;
use crate::error::CoreError;
use crate::guard::SendAllowList;
use crate::ids::{AccountId, RequestId};
use crate::media_server::MediaServer;
use crate::passphrase::{Passphrase, PassphraseError};
use crate::schedule::{self, SCHEDULE_TICK, Scheduler};
use crate::search::{
    self, SEARCH_LIMIT_MAX, SEARCH_QUERY_MAX_CHARS, SearchFilters, SearchRequest, SearchResults,
};
use crate::secrets::{KeyError, MemorySecretStore, SecretStore, keyring_locked};
use crate::startup::{OpenError, StartupPlan, open_app_db};
use crate::storage::InstanceLock;
use crate::telegram::commit::{self, ImportStore, TelegramMemory};
use crate::telegram::stage::{self, StagingStore};
use crate::voice::VoiceNotes;

/// How many commands may wait for the core before senders get [`ErrorCode::Busy`].
pub const COMMAND_QUEUE: usize = 64;
/// How many events may wait for the UI or CLI before the core waits for them.
pub const EVENT_QUEUE: usize = 256;
/// The core thread's stack. Decrypting a message runs deep, generic futures (presage's
/// and libsignal-service's); unoptimised in debug builds they overflowed the default
/// 2 MiB on the first message received. vernam hit the same and uses the same size
/// (`crates/backend/src/lib.rs`, `BACKEND_STACK`, rev 671cd81).
pub const CORE_STACK_BYTES: usize = 16 * 1024 * 1024;
/// How long stopping the core waits for blocking work still running on its runtime. A
/// keyring call on macOS or Windows runs on tokio's blocking pool and cannot be
/// cancelled; past this limit it is left behind, so a stuck keyring can't hang quitting
/// (review of #72, point 4).
pub const RUNTIME_SHUTDOWN_LIMIT: Duration = Duration::from_secs(2);
/// How long [`Core::shutdown`] gives the core to answer the commands already queued (a
/// draft saved while quitting, say) before it stops anyway.
pub const SHUTDOWN_DRAIN_LIMIT: Duration = Duration::from_secs(1);

/// Runs one command against a backend and returns its one answer.
///
/// This is the only place commands are carried out. The return type guarantees that every
/// command gets exactly one answer. Progress events (such as [`Event::LinkUrl`]) go to
/// `progress` before the answer is returned.
///
/// Sends to a backend that talks to a Signal server go through `allow` first
/// ([`crate::guard`]): a chat not on it gets [`ErrorCode::NotAllowed`], and the backend
/// never sees the send.
///
/// Needs a tokio runtime with timers enabled: some commands have a timeout.
///
/// ```
/// use lunfa_core::{dispatch, Command, Event, FakeBackend, RequestId, SendAllowList};
///
/// let rt = tokio::runtime::Builder::new_current_thread().enable_time().build()?;
/// let ping = Command::Ping { request_id: RequestId(1) };
/// let allow = SendAllowList::default();
/// let event = rt.block_on(dispatch(&FakeBackend::new(), &allow, ping, &mut |_| {}));
/// assert_eq!(event, Event::Pong { request_id: RequestId(1) });
/// # Ok::<(), std::io::Error>(())
/// ```
pub async fn dispatch<B: Backend>(
    backend: &B,
    allow: &SendAllowList,
    command: Command,
    progress: &mut dyn FnMut(Event),
) -> Event {
    match command {
        Command::Ping { request_id } => Event::Pong { request_id },
        Command::GetInfo { request_id } => Event::Info {
            request_id,
            core_version: env!("CARGO_PKG_VERSION").to_owned(),
            api_version: API_VERSION,
            backend: backend.name().to_owned(),
            server: backend.server(),
            production_link: backend.production_link(),
        },
        Command::SetProductionLink { request_id, on } => {
            match backend.set_production_link(on).await {
                Ok(()) => Event::ProductionLinkSet { request_id, on },
                Err(err) => backend_error(request_id, err),
            }
        }
        // A running core answers these itself, from the startup it runs (keyring and
        // database included). Alone, dispatch can only say where the backend is.
        Command::GetStartupState { request_id }
        | Command::RetryStartup { request_id }
        | Command::UsePassphrase { request_id, .. } => {
            let mut progress = Progress::new();
            progress.enter(StartupState::ShowCachedUi);
            let stage = backend.catch_up(None).await;
            progress.caught_up(stage);
            progress.event(Some(request_id))
        }
        // A running core answers these itself, from its startup (keyring and databases,
        // or the in-memory lock of the fakes). Alone, dispatch has no lock to change, so
        // it answers that the lock is off, as for the startup commands above.
        Command::GetAppLock { request_id }
        | Command::EnableAppLock { request_id, .. }
        | Command::ChangeAppLock { request_id, .. }
        | Command::DisableAppLock { request_id, .. }
        | Command::LockApp { request_id }
        | Command::UnlockApp { request_id, .. } => Event::AppLock {
            request_id: Some(request_id),
            enabled: false,
            locked: false,
            old_key_copies: false,
        },
        // A running core keeps staged Telegram imports (with the accounts' databases or
        // in memory); alone, dispatch has neither.
        Command::StageTelegramImport { request_id, .. }
        | Command::GetTelegramStaged { request_id, .. }
        | Command::SetTelegramMatch { request_id, .. }
        | Command::CommitTelegramImport { request_id, .. }
        | Command::CancelTelegramImport { request_id, .. }
        | Command::SetTelegramImportMatch { request_id, .. }
        | Command::ListTelegramImports { request_id, .. }
        | Command::RemoveTelegramImport { request_id, .. }
        | Command::DiscardTelegramImport { request_id, .. } => Event::Error {
            request_id: Some(request_id),
            code: ErrorCode::Unavailable,
            message: "Telegram imports are staged by the running core".to_owned(),
        },
        // A running core keeps the schedules (with the accounts' databases); alone,
        // dispatch has none.
        Command::ScheduleSend { request_id, .. }
        | Command::ListScheduled { request_id, .. }
        | Command::EditScheduled { request_id, .. }
        | Command::SendScheduledNow { request_id, .. }
        | Command::CancelScheduled { request_id, .. } => Event::Error {
            request_id: Some(request_id),
            code: ErrorCode::Unavailable,
            message: "scheduled sends are kept by the running core".to_owned(),
        },
        Command::GetLog { request_id, limit } => {
            if limit == 0 || limit > LOG_LINES_MAX {
                return invalid(request_id, format!("limit must be 1 to {LOG_LINES_MAX}"));
            }
            Event::Log {
                request_id,
                lines: crate::logging::recent_lines(usize::try_from(limit).unwrap_or(usize::MAX)),
            }
        }
        Command::Reconnect {
            request_id,
            account,
        } => match backend.reconnect(account.as_ref()).await {
            Ok(()) => Event::ReconnectStarted { request_id },
            Err(err) => backend_error(request_id, err),
        },
        Command::GetConnectionState {
            request_id,
            account,
        } => match backend.connection_state(&account).await {
            Ok(state) => Event::ConnectionState {
                request_id: Some(request_id),
                account,
                state,
            },
            Err(err) => backend_error(request_id, err),
        },
        Command::ListAccounts { request_id } => match backend.accounts().await {
            Ok(accounts) => Event::Accounts {
                request_id,
                accounts,
            },
            Err(err) => backend_error(request_id, err),
        },
        Command::ListChats {
            request_id,
            account,
        } => match backend.chats(&account).await {
            Ok(chats) => Event::Chats {
                request_id,
                account,
                chats,
            },
            Err(err) => backend_error(request_id, err),
        },
        Command::LoadMessages {
            request_id,
            account,
            chat,
            before,
            after,
            around,
            limit,
        } => {
            if limit == 0 || limit > LOAD_MESSAGES_MAX {
                return invalid(
                    request_id,
                    format!("limit must be 1 to {LOAD_MESSAGES_MAX}"),
                );
            }
            let window = match (before, after, around) {
                (None, None, None) => Window::Newest,
                (Some(id), None, None) => Window::Before(id),
                (None, Some(id), None) => Window::After(id),
                (None, None, Some(id)) => Window::Around(id),
                _ => {
                    return invalid(
                        request_id,
                        "give at most one of before, after and around".to_owned(),
                    );
                }
            };
            match load_window(backend, &account, &chat, window, limit).await {
                Ok(page) => Event::Messages {
                    request_id,
                    account,
                    chat,
                    messages: page.messages,
                    has_more: page.has_more,
                    has_newer: page.has_newer,
                },
                Err(err) => backend_error(request_id, err),
            }
        }
        Command::SendText {
            request_id,
            account,
            chat,
            text,
            quote,
            mentions,
        } => {
            if let Some(refused) = text_refused(
                backend,
                allow,
                request_id,
                &account,
                &chat,
                &text,
                quote.as_ref(),
                &mentions,
            )
            .await
            {
                return refused;
            }
            let sent = match (&quote, mentions.is_empty()) {
                (_, false) => {
                    backend
                        .send_with_mentions(&account, &chat, &text, quote.as_ref(), &mentions)
                        .await
                }
                (Some(quote), true) => backend.send_reply(&account, &chat, &text, quote).await,
                (None, true) => backend.send_text(&account, &chat, &text).await,
            };
            match sent {
                Ok(message) => Event::MessageSent {
                    request_id,
                    account,
                    message,
                },
                Err(err) => backend_error(request_id, err),
            }
        }
        Command::SendFiles {
            request_id,
            account,
            chat,
            files,
            text,
            quote,
            view_once,
            voice,
            duration_ms,
        } => {
            let text = caption(text);
            let read = match files_to_send(
                backend,
                allow,
                request_id,
                &account,
                &chat,
                files,
                &text,
                quote.as_ref(),
                (view_once, voice, duration_ms),
            )
            .await
            {
                Ok(read) => read,
                Err(refused) => {
                    // Kept as it was asked for, refused before its files went: it failed.
                    if !view_once {
                        backend
                            .unhold_files(&account, &chat, &text, quote.as_ref())
                            .await;
                    }
                    return *refused;
                }
            };
            if view_once {
                // One file: checked above.
                let Some(file) = read.into_iter().next() else {
                    return invalid(request_id, "no file to send".to_owned());
                };
                match backend
                    .send_view_once(&account, &chat, file, quote.as_ref())
                    .await
                {
                    Ok(message) => Event::MessageSent {
                        request_id,
                        account,
                        message,
                    },
                    Err(err) => backend_error(request_id, err),
                }
            } else {
                send_read_files(backend, allow, request_id, account, chat, text, read, quote).await
            }
        }
        Command::ForwardMessage {
            request_id,
            account,
            chat,
            message,
            to,
            comment,
        } => {
            let ask = crate::forward::Forward {
                request_id,
                account,
                chat,
                message,
                to,
                comment,
            };
            crate::forward::forward(backend, allow, ask, progress).await
        }
        Command::ListGroupMembers {
            request_id,
            account,
            chat,
        } => match backend.group_members(&account, &chat).await {
            Ok(members) => Event::GroupMembers {
                request_id,
                account,
                chat,
                members,
            },
            Err(err) => backend_error(request_id, err),
        },
        Command::ListContacts {
            request_id,
            account,
            query,
        } => match backend.contacts(&account).await {
            Ok(mut contacts) => {
                if let Some(query) = query.map(|q| q.trim().to_lowercase())
                    && !query.is_empty()
                {
                    contacts.retain(|c| c.name.to_lowercase().contains(&query));
                }
                contacts.sort_by_cached_key(|c| (c.name.to_lowercase(), c.recipient.clone()));
                Event::Contacts {
                    request_id,
                    account,
                    contacts,
                }
            }
            Err(err) => backend_error(request_id, err),
        },
        Command::OpenDirectChat {
            request_id,
            account,
            recipient,
        } => match backend.open_direct_chat(&account, &recipient).await {
            Ok(chat) => Event::DirectChatOpened {
                request_id,
                account,
                chat,
            },
            Err(err) => backend_error(request_id, err),
        },
        Command::RetrySend {
            request_id,
            account,
            chat,
            message,
        } => {
            if let Some(refused) = check_allowed(backend, allow, request_id, &account, &chat).await
            {
                return refused;
            }
            match backend.retry_send(&account, &chat, &message).await {
                Ok(message) => Event::SendRetried {
                    request_id,
                    account,
                    message,
                },
                Err(err) => backend_error(request_id, err),
            }
        }
        Command::EditText {
            request_id,
            account,
            chat,
            message,
            text,
            mentions,
        } => {
            // An edit would go out over Signal for a Telegram message.
            if let Some(refused) = imported_stays(request_id, &message) {
                return refused;
            }
            if let Some(refused) =
                check_outgoing(backend, allow, request_id, &account, &chat, &text).await
            {
                return refused;
            }
            if let Err(why) = crate::chat::check_mentions(&text, &mentions) {
                return invalid(request_id, why.to_owned());
            }
            let edited = if mentions.is_empty() {
                backend.edit_text(&account, &chat, &message, &text).await
            } else {
                backend
                    .edit_with_mentions(&account, &chat, &message, &text, &mentions)
                    .await
            };
            match edited {
                Ok(message) => Event::MessageEdited {
                    request_id,
                    account,
                    message,
                },
                Err(err) => backend_error(request_id, err),
            }
        }
        Command::React {
            request_id,
            account,
            chat,
            message,
            emoji,
            remove,
        } => {
            if let Some(refused) = imported_stays(request_id, &message) {
                return refused;
            }
            if emoji.is_empty()
                || emoji.chars().count() > REACTION_MAX_CHARS
                || emoji.chars().any(char::is_whitespace)
            {
                return invalid(
                    request_id,
                    format!("emoji must be 1 to {REACTION_MAX_CHARS} characters, no spaces"),
                );
            }
            if let Some(refused) = check_allowed(backend, allow, request_id, &account, &chat).await
            {
                return refused;
            }
            match backend
                .react(&account, &chat, &message, &emoji, remove)
                .await
            {
                Ok(message) => Event::Reacted {
                    request_id,
                    account,
                    message,
                },
                Err(err) => backend_error(request_id, err),
            }
        }
        Command::DeleteMessage {
            request_id,
            account,
            chat,
            message,
            for_everyone,
        } => {
            if let Some(refused) = imported_stays(request_id, &message) {
                return refused;
            }
            if for_everyone
                && let Some(refused) =
                    check_allowed(backend, allow, request_id, &account, &chat).await
            {
                return refused;
            }
            match backend
                .delete_message(&account, &chat, &message, for_everyone)
                .await
            {
                Ok(()) => Event::MessageDeleted {
                    request_id,
                    account,
                    chat,
                    message,
                    for_everyone,
                },
                Err(err) => backend_error(request_id, err),
            }
        }
        Command::SetChatTimer {
            request_id,
            account,
            chat,
            seconds,
        } => {
            if seconds.is_some_and(|s| s == 0 || s > crate::CHAT_TIMER_MAX_S) {
                return Event::Error {
                    request_id: Some(request_id),
                    code: ErrorCode::InvalidCommand,
                    message: format!(
                        "a timer is 1 to {} seconds, or none to turn it off",
                        crate::CHAT_TIMER_MAX_S
                    ),
                };
            }
            if let Some(refused) = check_allowed(backend, allow, request_id, &account, &chat).await
            {
                return refused;
            }
            match backend.set_chat_timer(&account, &chat, seconds).await {
                Ok(()) => Event::ChatTimerSet {
                    request_id,
                    account,
                    chat,
                    seconds,
                },
                Err(err) => backend_error(request_id, err),
            }
        }
        Command::GetReadReceipts {
            request_id,
            account,
        } => match backend.read_receipts(&account).await {
            Ok(list) => Event::ReadReceipts {
                request_id,
                account,
                signal: list.signal,
                people: list.people,
            },
            Err(err) => backend_error(request_id, err),
        },
        Command::SetReadReceipts {
            request_id,
            account,
            chat,
            on,
        } => match backend.set_read_receipts(&account, &chat, on).await {
            // Lunfa's own list (#85), kept locally: allowed while unlinked too (#50).
            Ok(()) => Event::ReadReceiptsSet {
                request_id,
                account,
                chat,
                on,
            },
            Err(err) => backend_error(request_id, err),
        },
        Command::GetSafetyNumber {
            request_id,
            account,
            chat,
        } => match backend.safety_number(&account, &chat).await {
            Ok(number) => Event::SafetyNumber {
                request_id,
                account,
                chat,
                digits: number.digits,
                scannable: number.scannable,
                verified: number.verified,
                changed: number.changed,
            },
            Err(err) => backend_error(request_id, err),
        },
        // Local: allowed while unlinked too.
        Command::AcceptSafetyNumber {
            request_id,
            account,
            chat,
        } => match backend.accept_safety_number(&account, &chat).await {
            Ok(()) => Event::SafetyNumberAccepted {
                request_id,
                account,
                chat,
            },
            Err(err) => backend_error(request_id, err),
        },
        Command::ListHeldPeople {
            request_id,
            account,
            chat,
        } => match backend.held_people(&account, &chat).await {
            Ok(people) => Event::HeldPeople {
                request_id,
                account,
                chat,
                people,
            },
            Err(err) => backend_error(request_id, err),
        },
        Command::AcceptChat {
            request_id,
            account,
            chat,
        } => respond(backend, request_id, account, chat, ChatResponse::Accept).await,
        Command::BlockChat {
            request_id,
            account,
            chat,
        } => respond(backend, request_id, account, chat, ChatResponse::Block).await,
        Command::UnblockChat {
            request_id,
            account,
            chat,
        } => respond(backend, request_id, account, chat, ChatResponse::Unblock).await,
        Command::DeleteChat {
            request_id,
            account,
            chat,
        } => respond(backend, request_id, account, chat, ChatResponse::Delete).await,
        command @ Command::Search { .. } => {
            let request_id = command.request_id();
            match search_request(command) {
                Ok(request) => match backend.search(&request).await {
                    Ok(found) => search_results(request_id, found),
                    Err(err) => backend_error(request_id, err),
                },
                Err(refused) => invalid(request_id, refused),
            }
        }
        Command::SetTyping {
            request_id,
            account,
            chat,
            typing,
        } => {
            // Refused quietly: the UI sends this on every key press.
            let allowed = backend.server().is_none() || allow.allows(&chat);
            let sent = if !allowed {
                tracing::debug!(%account, %chat, "typing not sent: not on the send allow-list");
                Ok(())
            } else if is_unlinked(backend, &account).await {
                tracing::debug!(%account, %chat, "typing not sent: unlinked");
                Ok(())
            } else if let Some(why) = backend.closed_to_sends(&account, &chat).await {
                // A message request or a blocked chat (#208).
                tracing::debug!(%account, %chat, why, "typing not sent");
                Ok(())
            } else {
                backend.set_typing(&account, &chat, typing).await
            };
            match sent {
                Ok(()) => Event::TypingSent {
                    request_id,
                    account,
                    chat,
                },
                Err(err) => backend_error(request_id, err),
            }
        }
        Command::MarkRead {
            request_id,
            account,
            chat,
            up_to,
        } => match backend.mark_read(&account, &chat, &up_to).await {
            Ok(()) => Event::MarkedRead {
                request_id,
                account,
                chat,
            },
            Err(err) => backend_error(request_id, err),
        },
        Command::SetDraft {
            request_id,
            account,
            chat,
            text,
        } => {
            if text.chars().count() > TEXT_MAX_CHARS {
                return invalid(
                    request_id,
                    format!("a draft is at most {TEXT_MAX_CHARS} characters"),
                );
            }
            let text = (!text.is_empty()).then_some(text.as_str());
            match backend.set_draft(&account, &chat, text).await {
                Ok(()) => Event::ChatStateSaved {
                    request_id,
                    account,
                    chat,
                },
                Err(err) => backend_error(request_id, err),
            }
        }
        Command::SetScrollAnchor {
            request_id,
            account,
            chat,
            message,
            offset,
        } => {
            let anchor = message.as_ref().map(|message| (message, offset));
            match backend.set_scroll_anchor(&account, &chat, anchor).await {
                Ok(()) => Event::ChatStateSaved {
                    request_id,
                    account,
                    chat,
                },
                Err(err) => backend_error(request_id, err),
            }
        }
        Command::LinkDevice {
            request_id,
            device_name,
            timeout_secs,
            history,
            account,
        } => {
            let link = LinkRequest {
                request_id,
                device_name: &device_name,
                timeout_secs,
                history,
                account,
            };
            link_device(backend, link, progress).await
        }
        // Links run beside the loop in `run`, which answers this while one runs; here
        // none does.
        Command::CancelLink { request_id, link } => Event::Error {
            request_id: Some(request_id),
            code: ErrorCode::NotFound,
            message: format!("no link {link} is running"),
        },
        // A running core keeps the recordings folder; alone, dispatch has none.
        Command::VoiceNotePath { request_id, .. }
        | Command::DiscardVoiceNote { request_id, .. } => Event::Error {
            request_id: Some(request_id),
            code: ErrorCode::Unavailable,
            message: "voice notes are recorded through the running core".to_owned(),
        },
        // A running core serves videos (it owns the media server); alone, dispatch has
        // none.
        Command::OpenVideo { request_id, .. } | Command::CloseVideo { request_id, .. } => {
            Event::Error {
                request_id: Some(request_id),
                code: ErrorCode::Unavailable,
                message: "videos are served by the running core".to_owned(),
            }
        }
        Command::LoadAttachment {
            request_id,
            account,
            chat,
            message,
            attachment,
            variant,
        } => match backend
            .load_attachment(&account, &chat, &message, &attachment, variant)
            .await
        {
            Ok(bytes) => {
                if u64::try_from(bytes.data.len()).unwrap_or(u64::MAX) > ATTACHMENT_DATA_MAX_BYTES {
                    return Event::Error {
                        request_id: Some(request_id),
                        code: ErrorCode::TooLarge,
                        message: format!(
                            "attachment {attachment} is over {ATTACHMENT_DATA_MAX_BYTES} bytes"
                        ),
                    };
                }
                Event::AttachmentData {
                    request_id,
                    account,
                    chat,
                    message,
                    attachment,
                    variant,
                    content_type: bytes.content_type,
                    data: crate::base64::encode(&bytes.data),
                }
            }
            Err(err) => backend_error(request_id, err),
        },
        Command::OpenViewOnce {
            request_id,
            account,
            chat,
            message,
        } => match backend.open_view_once(&account, &chat, &message).await {
            // No size check here: by now the backend has forgotten the media, so it must
            // refuse what is too large itself, before marking it viewed.
            Ok(bytes) => Event::ViewOnceOpened {
                request_id,
                account,
                chat,
                message,
                content_type: bytes.content_type,
                data: crate::base64::encode(&bytes.data),
            },
            Err(err) => backend_error(request_id, err),
        },
        Command::ImportBackup {
            request_id,
            account,
            folder,
            recovery_key,
            media,
        } => {
            // The core may run in another working directory than whoever sent it. The
            // demo's made-up folder has no drive letter, so it isn't absolute on Windows.
            let path = std::path::Path::new(&folder);
            if !path.is_absolute() && folder != crate::backup::DEMO_BACKUP_PATH {
                return invalid(request_id, "folder must be an absolute path".to_owned());
            }
            match backend
                .import_backup(&account, path, &recovery_key, media)
                .await
            {
                Ok(found) => Event::BackupImportStarted {
                    request_id,
                    account,
                    snapshot: found.snapshot,
                },
                Err(err) => backend_error(request_id, err),
            }
        }
        Command::InspectBackup { request_id, folder } => {
            // As ImportBackup's: the demo's folder has no drive letter on Windows.
            let path = std::path::Path::new(&folder);
            if !path.is_absolute() && folder != crate::backup::DEMO_BACKUP_PATH {
                return invalid(request_id, "folder must be an absolute path".to_owned());
            }
            match backend.inspect_backup(path).await {
                Ok(found) => Event::BackupInspected {
                    request_id,
                    snapshot: found.snapshot,
                    media_files: found.media_files,
                    media_bytes: found.media_bytes,
                    missing_files: found.missing_files,
                },
                Err(err) => backend_error(request_id, err),
            }
        }
        Command::CreateBackup {
            request_id,
            account,
            folder,
        } => {
            // As ImportBackup's: the demo's folder has no drive letter on Windows.
            let path = std::path::Path::new(&folder);
            if !path.is_absolute() && folder != crate::backup::DEMO_BACKUP_TARGET {
                return invalid(request_id, "folder must be an absolute path".to_owned());
            }
            match backend.create_backup(&account, path).await {
                Ok(()) => Event::BackupCreateStarted {
                    request_id,
                    account,
                },
                Err(err) => backend_error(request_id, err),
            }
        }
        Command::CancelBackupImport {
            request_id,
            account,
        } => match backend.cancel_backup_import(&account).await {
            Ok(stopped) => Event::BackupImportCancelled {
                request_id,
                account,
                stopped,
            },
            Err(err) => backend_error(request_id, err),
        },
    }
}

/// A [`Command::LinkDevice`]'s fields.
struct LinkRequest<'a> {
    request_id: RequestId,
    device_name: &'a str,
    timeout_secs: u32,
    history: bool,
    /// An unlinked account to link again (#50).
    account: Option<AccountId>,
}

async fn link_device<B: Backend>(
    backend: &B,
    link: LinkRequest<'_>,
    progress: &mut dyn FnMut(Event),
) -> Event {
    let LinkRequest {
        request_id,
        device_name,
        timeout_secs,
        history,
        account,
    } = link;
    let name_chars = device_name.chars().count();
    if device_name.trim().is_empty()
        || name_chars > DEVICE_NAME_MAX_CHARS
        || device_name.chars().any(char::is_control)
    {
        return invalid(
            request_id,
            format!("device_name must be 1 to {DEVICE_NAME_MAX_CHARS} printable characters"),
        );
    }
    if timeout_secs == 0 || timeout_secs > LINK_TIMEOUT_MAX_SECS {
        return invalid(
            request_id,
            format!("timeout_secs must be 1 to {LINK_TIMEOUT_MAX_SECS}"),
        );
    }
    let mut on_url = |url: String| {
        progress(Event::LinkUrl {
            for_request: request_id,
            url,
            expires_in_secs: crate::api::LINK_CODE_SECS,
        });
    };
    if let Some(account) = &account {
        match backend.connection_state(account).await {
            Ok(crate::api::ConnectionState::Unlinked) => {}
            Ok(_) => {
                return Event::Error {
                    request_id: Some(request_id),
                    code: ErrorCode::NotAllowed,
                    message: format!(
                        "{account} is still linked: only an unlinked account is linked again"
                    ),
                };
            }
            Err(err) => return backend_error(request_id, err),
        }
    }
    let limit = Duration::from_secs(u64::from(timeout_secs));
    let linked = match &account {
        Some(account) => {
            tokio::time::timeout(
                limit,
                backend.relink_device(account, device_name, history, &mut on_url),
            )
            .await
        }
        None => {
            tokio::time::timeout(
                limit,
                backend.link_device(device_name, history, &mut on_url),
            )
            .await
        }
    };
    match linked {
        Ok(Ok(account)) => Event::Linked {
            request_id,
            account,
        },
        Ok(Err(err)) => backend_error(request_id, err),
        Err(_) => {
            // Timed out just as the phone linked: the account stays.
            if let Some(account) = backend.link_abandoned().await {
                return Event::Linked {
                    request_id,
                    account,
                };
            }
            Event::Error {
                request_id: Some(request_id),
                code: ErrorCode::Timeout,
                message: format!("no phone scanned the code within {timeout_secs} s"),
            }
        }
    }
}

/// Which messages a `LoadMessages` asks for.
enum Window {
    Newest,
    Before(MessageId),
    After(MessageId),
    Around(MessageId),
}

/// A `LoadMessages` answer before it becomes an event.
struct Loaded {
    messages: Vec<Message>,
    has_more: bool,
    has_newer: bool,
}

/// Builds the window from the backend's two primitives: [`Backend::messages`] (newest,
/// or older than a message) and [`Backend::messages_from`] (a message and newer ones).
async fn load_window<B: Backend>(
    backend: &B,
    account: &AccountId,
    chat: &ChatId,
    window: Window,
    limit: u32,
) -> Result<Loaded, BackendError> {
    match window {
        Window::Newest | Window::Before(_) => {
            let before = match &window {
                Window::Before(id) => Some(id),
                _ => None,
            };
            let page = backend.messages(account, chat, before, limit).await?;
            Ok(Loaded {
                messages: page.messages,
                has_more: page.has_more,
                // `before` itself is newer than this page.
                has_newer: before.is_some(),
            })
        }
        Window::After(id) => {
            let page = backend
                .messages_from(account, chat, &id, limit.saturating_add(1))
                .await?;
            let mut messages = page.messages;
            if messages.first().is_some_and(|m| m.id == id) {
                messages.remove(0);
            }
            Ok(Loaded {
                messages,
                // `after` itself is older than this page.
                has_more: true,
                has_newer: page.has_newer,
            })
        }
        Window::Around(id) => {
            let older_wanted = limit / 2;
            let newer = backend
                .messages_from(account, chat, &id, limit - older_wanted)
                .await?;
            // With a limit of 1 no older message fits, but has_more still needs an answer.
            let older = backend
                .messages(account, chat, Some(&id), older_wanted.max(1))
                .await?;
            let (mut messages, has_more) = if older_wanted == 0 {
                (Vec::new(), !older.messages.is_empty())
            } else {
                (older.messages, older.has_more)
            };
            messages.extend(newer.messages);
            Ok(Loaded {
                messages,
                has_more,
                has_newer: newer.has_newer,
            })
        }
    }
}

/// Answers a chat (#208) and names the answer after the response.
async fn respond<B: Backend>(
    backend: &B,
    request_id: RequestId,
    account: AccountId,
    chat: ChatId,
    response: ChatResponse,
) -> Event {
    // Accepting, blocking or deleting tells the phone and the sender: refused before the
    // local consent changes, so the two can't drift apart (#50).
    if let Some(refused) = refuse_unlinked(backend, request_id, &account).await {
        return refused;
    }
    if let Err(err) = backend.respond_to_chat(&account, &chat, response).await {
        return backend_error(request_id, err);
    }
    match response {
        ChatResponse::Accept => Event::ChatAccepted {
            request_id,
            account,
            chat,
        },
        ChatResponse::Block => Event::ChatBlocked {
            request_id,
            account,
            chat,
        },
        ChatResponse::Unblock => Event::ChatUnblocked {
            request_id,
            account,
            chat,
        },
        ChatResponse::Delete => Event::ChatDeleted {
            request_id,
            account,
            chat,
        },
    }
}

/// The checks every outgoing text passes before the backend sees it: the text rules, and
/// the send allow-list for a backend that talks to a server. `Some` is the refusal.
async fn check_outgoing<B: Backend>(
    backend: &B,
    allow: &SendAllowList,
    request_id: RequestId,
    account: &AccountId,
    chat: &ChatId,
    text: &str,
) -> Option<Event> {
    if text.trim().is_empty() || text.chars().count() > TEXT_MAX_CHARS {
        return Some(invalid(
            request_id,
            format!("text must be 1 to {TEXT_MAX_CHARS} characters, not only spaces"),
        ));
    }
    check_allowed(backend, allow, request_id, account, chat).await
}

/// Refuses a reply, reaction or delete aimed at an imported message (#81): Signal never
/// had it, so nothing about it can be sent, and it goes only with its whole import
/// ([`Command::RemoveTelegramImport`]).
/// Why a [`Command::SendText`] can't go, answered at once; `None` if it can.
#[allow(clippy::too_many_arguments)]
async fn text_refused<B: Backend>(
    backend: &B,
    allow: &SendAllowList,
    request_id: RequestId,
    account: &AccountId,
    chat: &ChatId,
    text: &str,
    quote: Option<&MessageId>,
    mentions: &[crate::OutgoingMention],
) -> Option<Event> {
    if let Some(refused) = quote.and_then(|q| imported_stays(request_id, q)) {
        return Some(refused);
    }
    if let Some(refused) = check_outgoing(backend, allow, request_id, account, chat, text).await {
        return Some(refused);
    }
    if let Err(why) = crate::chat::check_mentions(text, mentions) {
        return Some(invalid(request_id, why.to_owned()));
    }
    None
}

pub(crate) fn imported_stays(request_id: RequestId, message: &MessageId) -> Option<Event> {
    message.as_str().starts_with("tg:").then(|| Event::Error {
        request_id: Some(request_id),
        code: ErrorCode::NotAllowed,
        message: "imported messages stay as they are: remove the whole import instead".to_owned(),
    })
}

/// Why a send from an unlinked account (#50) is refused.
pub const UNLINKED: &str = "this device was unlinked from the phone: link it again to send";

/// Whether the phone unlinked `account` (#50): it can't send anything then.
async fn is_unlinked<B: Backend>(backend: &B, account: &AccountId) -> bool {
    matches!(
        backend.connection_state(account).await,
        Ok(crate::api::ConnectionState::Unlinked)
    )
}

/// Refuses anything an unlinked account (#50) would have to send, before any local write.
async fn refuse_unlinked<B: Backend>(
    backend: &B,
    request_id: RequestId,
    account: &AccountId,
) -> Option<Event> {
    is_unlinked(backend, account).await.then(|| Event::Error {
        request_id: Some(request_id),
        code: ErrorCode::NotAllowed,
        message: UNLINKED.to_owned(),
    })
}

/// Refuses an outgoing change to a chat the send allow-list (the testing guard) doesn't
/// name. Only real servers are guarded: the fake sends nothing anywhere.
pub(crate) async fn check_allowed<B: Backend>(
    backend: &B,
    allow: &SendAllowList,
    request_id: RequestId,
    account: &AccountId,
    chat: &ChatId,
) -> Option<Event> {
    // An unlinked device can't send at all (#50), scheduled sends included.
    if let Some(refused) = refuse_unlinked(backend, request_id, account).await {
        return Some(refused);
    }
    // A message request or a blocked chat takes nothing from us (#208).
    if let Some(why) = backend.closed_to_sends(account, chat).await {
        return Some(Event::Error {
            request_id: Some(request_id),
            code: ErrorCode::NotAllowed,
            message: why.to_owned(),
        });
    }
    if backend.server().is_some() && !allow.allows(chat) {
        tracing::warn!(%account, %chat, "send refused by the allow-list");
        return Some(Event::Error {
            request_id: Some(request_id),
            code: ErrorCode::NotAllowed,
            message: format!(
                "{chat} is not on the send allow-list (the testing guard in \
                 AGENTS.md); add it with --allow-send or LUNFA_SEND_ALLOW_LIST"
            ),
        });
    }
    None
}

/// [`Command::SendFiles`]'s checks, then its files read: what it sends, or why it can't.
/// `text` is its caption, trimmed ([`caption`]).
#[allow(clippy::too_many_arguments)]
async fn files_to_send<B: Backend>(
    backend: &B,
    allow: &SendAllowList,
    request_id: RequestId,
    account: &AccountId,
    chat: &ChatId,
    files: Vec<String>,
    text: &str,
    quote: Option<&MessageId>,
    (view_once, voice, duration_ms): (bool, bool, Option<u64>),
) -> Result<Vec<OutgoingFile>, Box<Event>> {
    if let Some(refused) = files_refused(
        backend,
        allow,
        request_id,
        account,
        chat,
        &files,
        text,
        quote,
        (view_once, voice, duration_ms),
    )
    .await
    {
        return Err(Box::new(refused));
    }
    match tokio::task::spawn_blocking(move || read_files(&files)).await {
        Ok(Ok(mut read)) => {
            if voice && let Some(refused) = mark_voice_note(request_id, &mut read) {
                return Err(Box::new(refused));
            }
            Ok(read)
        }
        Ok(Err((code, message))) => Err(Box::new(Event::Error {
            request_id: Some(request_id),
            code,
            message,
        })),
        Err(err) => Err(Box::new(Event::Error {
            request_id: Some(request_id),
            code: ErrorCode::Backend,
            message: format!("reading the files stopped: {err}"),
        })),
    }
}

/// A caption of only spaces is no caption.
fn caption(text: String) -> String {
    if text.trim().is_empty() {
        String::new()
    } else {
        text
    }
}

/// Why a [`Command::SendFiles`] can't go, before any file is read; `None` if it may.
/// `text` is its caption, trimmed ([`caption`]).
#[allow(clippy::too_many_arguments)]
async fn files_refused<B: Backend>(
    backend: &B,
    allow: &SendAllowList,
    request_id: RequestId,
    account: &AccountId,
    chat: &ChatId,
    files: &[String],
    text: &str,
    quote: Option<&MessageId>,
    (view_once, voice, duration_ms): (bool, bool, Option<u64>),
) -> Option<Event> {
    if let Some(refused) = quote.and_then(|q| imported_stays(request_id, q)) {
        return Some(refused);
    }
    if let Some(refused) = check_voice(request_id, files, text, view_once, voice, duration_ms) {
        return Some(refused);
    }
    if files.is_empty() || files.len() > SEND_FILES_MAX {
        return Some(invalid(
            request_id,
            format!("send 1 to {SEND_FILES_MAX} files at once"),
        ));
    }
    if text.chars().count() > TEXT_MAX_CHARS {
        return Some(invalid(
            request_id,
            format!("a caption has at most {TEXT_MAX_CHARS} characters"),
        ));
    }
    if view_once && !is_view_once_media(files, text) {
        return Some(invalid(
            request_id,
            "view-once is for one photo or video, with no caption".to_owned(),
        ));
    }
    check_allowed(backend, allow, request_id, account, chat).await
}

/// What is known of `paths` before they are read ([`Backend::hold_files`]); `None` if
/// one can't be looked at (its send then says why).
fn held_files(paths: &[String], voice: bool) -> Option<Vec<HeldFile>> {
    paths
        .iter()
        .map(|path| {
            let path = std::path::Path::new(path);
            let meta = std::fs::metadata(path)
                .ok()
                .filter(std::fs::Metadata::is_file)?;
            let file_name = path.file_name()?.to_string_lossy().into_owned();
            Some(HeldFile {
                content_type: content_type_for(&file_name).to_owned(),
                file_name,
                size_bytes: meta.len(),
                voice_note: voice,
            })
        })
        .collect()
}

/// Sends files already read, with their caption: [`Command::SendFiles`] once its files
/// are read, and a scheduled send with files when it comes due (checked again then).
#[expect(
    clippy::too_many_arguments,
    reason = "a command's fields, passed on as they are"
)]
pub(crate) async fn send_read_files<B: Backend>(
    backend: &B,
    allow: &SendAllowList,
    request_id: RequestId,
    account: AccountId,
    chat: ChatId,
    text: String,
    files: Vec<OutgoingFile>,
    quote: Option<MessageId>,
) -> Event {
    // Here too, not only in SendFiles: scheduled sends with files come this way.
    if let Some(refused) = quote.as_ref().and_then(|q| imported_stays(request_id, q)) {
        return refused;
    }
    if let Some(refused) = check_allowed(backend, allow, request_id, &account, &chat).await {
        return refused;
    }
    match backend
        .send_files(&account, &chat, &text, files, quote.as_ref())
        .await
    {
        Ok(message) => Event::MessageSent {
            request_id,
            account,
            message,
        },
        Err(err) => backend_error(request_id, err),
    }
}

/// Reads the files [`Command::SendFiles`] names, checking each size before reading it.
/// Errors never name the file: a path can say a lot about someone.
pub(crate) fn read_files(paths: &[String]) -> Result<Vec<OutgoingFile>, (ErrorCode, String)> {
    let mut total: u64 = 0;
    let mut read = Vec::with_capacity(paths.len());
    for (n, path) in paths.iter().enumerate() {
        let n = n.saturating_add(1);
        let path = std::path::Path::new(path);
        if !path.is_absolute() {
            return Err((
                ErrorCode::InvalidCommand,
                format!("file {n}: give its absolute path"),
            ));
        }
        let not_read = |err: std::io::Error| {
            (
                ErrorCode::NotFound,
                format!("file {n} can't be read: {}", err.kind()),
            )
        };
        let meta = std::fs::metadata(path).map_err(not_read)?;
        if !meta.is_file() {
            return Err((ErrorCode::InvalidCommand, format!("file {n} is not a file")));
        }
        let too_large = || {
            (
                ErrorCode::TooLarge,
                format!(
                    "file {n} is too large: at most {} MiB each and {} MiB in all",
                    SEND_FILE_MAX_BYTES / (1024 * 1024),
                    SEND_FILES_TOTAL_MAX_BYTES / (1024 * 1024)
                ),
            )
        };
        if meta.len() > SEND_FILE_MAX_BYTES
            || total.saturating_add(meta.len()) > SEND_FILES_TOTAL_MAX_BYTES
        {
            return Err(too_large());
        }
        // Read at most one byte past the cap: a file that grew since the check still
        // can't get past it.
        let mut data = Vec::new();
        std::io::Read::read_to_end(
            &mut std::io::Read::take(
                std::fs::File::open(path).map_err(not_read)?,
                SEND_FILE_MAX_BYTES.saturating_add(1),
            ),
            &mut data,
        )
        .map_err(not_read)?;
        let size = u64::try_from(data.len()).unwrap_or(u64::MAX);
        total = total.saturating_add(size);
        if size > SEND_FILE_MAX_BYTES || total > SEND_FILES_TOTAL_MAX_BYTES {
            return Err(too_large());
        }
        let file_name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        read.push(OutgoingFile {
            content_type: content_type_for(&file_name).to_owned(),
            file_name,
            data,
            voice_note: false,
        });
    }
    Ok(read)
}

/// [`Command::SendFiles`]'s voice-note rules, before any file is read: one file named
/// `.m4a` or `.ogg`, no caption, not view-once, and a duration only with `voice`.
fn check_voice(
    request_id: RequestId,
    files: &[String],
    text: &str,
    view_once: bool,
    voice: bool,
    duration_ms: Option<u64>,
) -> Option<Event> {
    if !voice {
        return duration_ms.is_some().then(|| {
            invalid(
                request_id,
                "duration_ms is only for a voice note".to_owned(),
            )
        });
    }
    let [file] = files else {
        return Some(invalid(request_id, "a voice note is one file".to_owned()));
    };
    let extension = file
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .unwrap_or_default();
    if !crate::voice::VOICE_NOTE_EXTENSIONS.contains(&extension.as_str()) {
        return Some(invalid(
            request_id,
            "a voice note is .m4a or .ogg".to_owned(),
        ));
    }
    if !text.trim().is_empty() || view_once {
        return Some(invalid(
            request_id,
            "a voice note goes alone: no caption, not view-once".to_owned(),
        ));
    }
    if duration_ms.is_some_and(|ms| ms == 0 || ms > crate::voice::VOICE_NOTE_MAX_MS) {
        return Some(invalid(
            request_id,
            format!(
                "a voice note lasts 1 ms to {} minutes",
                crate::voice::VOICE_NOTE_MAX_MS / 60_000
            ),
        ));
    }
    None
}

/// Marks the one file read as a voice note, under the type its bytes show; a file that
/// isn't what its name says is refused.
fn mark_voice_note(request_id: RequestId, read: &mut [OutgoingFile]) -> Option<Event> {
    let [file] = read else {
        return Some(invalid(request_id, "a voice note is one file".to_owned()));
    };
    let Some(content_type) = crate::voice::voice_content_type(&file.file_name, &file.data) else {
        return Some(invalid(
            request_id,
            "the voice note isn't AAC in .m4a or Opus in .ogg".to_owned(),
        ));
    };
    content_type.clone_into(&mut file.content_type);
    file.voice_note = true;
    None
}

/// Whether a [`Command::SendFiles`] may go as view-once media: one photo or video, by its
/// name, and no caption.
fn is_view_once_media(files: &[String], text: &str) -> bool {
    let [file] = files else {
        return false;
    };
    let kind = crate::content_type_for(file);
    text.is_empty() && (kind.starts_with("image/") || kind.starts_with("video/"))
}

pub(crate) fn backend_error(request_id: RequestId, err: BackendError) -> Event {
    let code = match err.kind {
        BackendErrorKind::Failed => ErrorCode::Backend,
        BackendErrorKind::NotFound => ErrorCode::NotFound,
        BackendErrorKind::Unsupported => ErrorCode::Unsupported,
        BackendErrorKind::TooLarge => ErrorCode::TooLarge,
        BackendErrorKind::NotAllowed => ErrorCode::NotAllowed,
        BackendErrorKind::UntrustedIdentity => ErrorCode::UntrustedIdentity,
        BackendErrorKind::MaybeSent => ErrorCode::MaybeSent,
    };
    Event::Error {
        request_id: Some(request_id),
        code,
        message: err.message,
    }
}

/// The event the core pushes for a backend update.
fn pushed(update: Update) -> Event {
    match update {
        Update::MessageAdded { account, message } => Event::MessageAdded { account, message },
        Update::MessageUpdated { account, message } => Event::MessageUpdated { account, message },
        Update::MessageRemoved {
            account,
            chat,
            message,
        } => Event::MessageRemoved {
            account,
            chat,
            message,
        },
        Update::ChatRemoved { account, chat } => Event::ChatRemoved { account, chat },
        Update::Typing {
            account,
            chat,
            person,
            name,
            typing,
        } => Event::Typing {
            account,
            chat,
            person,
            name,
            typing,
        },
        Update::UploadProgress {
            account,
            chat,
            message,
            sent_bytes,
            total_bytes,
        } => Event::UploadProgress {
            account,
            chat,
            message,
            sent_bytes,
            total_bytes,
        },
        Update::ChatUpdated { account, chat } => Event::ChatUpdated { account, chat },
        Update::HistoryImport { account, progress } => Event::HistoryImport { account, progress },
        Update::BackupImport { account, progress } => Event::BackupImport { account, progress },
        Update::BackupCreate { account, progress } => Event::BackupCreate { account, progress },
        Update::AccountUpdated { account } => Event::AccountUpdated { account },
        Update::ConnectionState { account, state } => Event::ConnectionState {
            request_id: None,
            account,
            state,
        },
    }
}

/// Checks a [`Command::Search`] and turns it into what a search runs on; `Err` says
/// what is wrong with it.
fn search_request(command: Command) -> Result<SearchRequest, String> {
    let Command::Search {
        query,
        account,
        chat,
        sender,
        kind,
        from_ms,
        to_ms,
        before,
        limit,
        ..
    } = command
    else {
        return Err("not a search".to_owned());
    };
    if limit == 0 || limit > SEARCH_LIMIT_MAX {
        return Err(format!("limit must be 1 to {SEARCH_LIMIT_MAX}"));
    }
    if query.chars().count() > SEARCH_QUERY_MAX_CHARS {
        return Err(format!(
            "query must be at most {SEARCH_QUERY_MAX_CHARS} characters"
        ));
    }
    Ok(SearchRequest {
        query,
        account,
        filters: SearchFilters {
            chat,
            sender,
            kind,
            from_ms,
            to_ms,
        },
        before,
        limit,
    })
}

/// The answer to a search.
fn search_results(request_id: RequestId, found: SearchResults) -> Event {
    Event::SearchResults {
        request_id,
        chats: found.chats,
        messages: found.page.hits,
        next: found.page.next,
    }
}

fn invalid(request_id: RequestId, message: String) -> Event {
    Event::Error {
        request_id: Some(request_id),
        code: ErrorCode::InvalidCommand,
        message,
    }
}

/// A handle for sending commands to the core. Cheap to clone.
#[derive(Debug, Clone)]
pub struct CommandSender {
    tx: mpsc::Sender<Command>,
}

/// A command that could not be queued. [`SubmitError::into_event`] gives the
/// [`Event::Error`] to report for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{}", self.message())]
pub struct SubmitError {
    /// The command's id.
    pub request_id: RequestId,
    /// [`ErrorCode::Busy`] when the queue is full, [`ErrorCode::Unavailable`] when the
    /// core has stopped.
    pub code: ErrorCode,
}

impl SubmitError {
    fn message(self) -> &'static str {
        match self.code {
            ErrorCode::Busy => "the core is busy",
            _ => "the core has stopped",
        }
    }

    /// The error event to report for the command.
    #[must_use]
    pub fn into_event(self) -> Event {
        Event::Error {
            request_id: Some(self.request_id),
            code: self.code,
            message: self.message().to_owned(),
        }
    }
}

impl CommandSender {
    /// Queues a command without waiting. Safe to call from the Qt thread.
    ///
    /// # Errors
    ///
    /// [`SubmitError`] with [`ErrorCode::Busy`] when the queue is full, or
    /// [`ErrorCode::Unavailable`] when the core has stopped.
    pub fn try_submit(&self, command: Command) -> Result<(), SubmitError> {
        let request_id = command.request_id();
        self.tx.try_send(command).map_err(|err| SubmitError {
            request_id,
            code: match err {
                mpsc::error::TrySendError::Full(_) => ErrorCode::Busy,
                mpsc::error::TrySendError::Closed(_) => ErrorCode::Unavailable,
            },
        })
    }

    /// Queues a command, waiting for room. For plain threads only (the CLI): it must not
    /// be called from async code.
    ///
    /// # Errors
    ///
    /// [`SubmitError`] with [`ErrorCode::Unavailable`] if the core has stopped.
    pub fn submit_blocking(&self, command: Command) -> Result<(), SubmitError> {
        let request_id = command.request_id();
        self.tx.blocking_send(command).map_err(|_| SubmitError {
            request_id,
            code: ErrorCode::Unavailable,
        })
    }
}

/// The running core. Dropping it without [`Core::shutdown`] or [`Core::finish`] leaves the
/// thread running until every [`CommandSender`] is gone.
#[derive(Debug)]
#[must_use = "a core that is never shut down keeps its thread running"]
pub struct Core {
    commands: CommandSender,
    /// Asks the core to answer what's queued, then stop ([`Core::shutdown`]).
    drain: CancellationToken,
    thread: std::thread::JoinHandle<()>,
}

impl Core {
    /// Starts the core thread with an empty send allow-list: a backend that talks to a
    /// Signal server can send nothing ([`crate::guard`]). See [`Core::spawn_with`].
    ///
    /// # Errors
    ///
    /// Returns [`CoreError`] if the runtime or the thread cannot be created.
    pub fn spawn<B, F>(make_backend: F) -> Result<(Self, mpsc::Receiver<Event>), CoreError>
    where
        B: Backend + 'static,
        F: FnOnce() -> B + Send + 'static,
    {
        Self::spawn_with(SendAllowList::default(), make_backend)
    }

    /// Starts the core thread. `make_backend` runs on that thread, so the backend never
    /// has to be `Send`. Sends go only to the chats on `allow` ([`crate::guard`]).
    ///
    /// The first event is always [`Event::StartupState`] with no request id. Events then
    /// arrive on the returned receiver; read them with `blocking_recv` from a plain thread
    /// or `recv` from async code.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError`] if the runtime or the thread cannot be created.
    pub fn spawn_with<B, F>(
        allow: SendAllowList,
        make_backend: F,
    ) -> Result<(Self, mpsc::Receiver<Event>), CoreError>
    where
        B: Backend + 'static,
        F: FnOnce() -> B + Send + 'static,
    {
        Self::spawn_with_startup(allow, None::<StartupPlan<MemorySecretStore>>, make_backend)
    }

    /// Like [`Core::spawn_with`], and at startup opens every account's app database with
    /// its key from `plan`'s keyring ([`crate::startup`]). The core pushes
    /// [`StartupState::Keyring`] and [`StartupState::OpenDatabase`] as it goes, then
    /// [`StartupState::Ready`] (straight to ready when no account is linked). An account whose database does not open gets an
    /// [`Event::Error`] with no request id, and the core carries on without it (until
    /// startup failures get their own state, #29).
    ///
    /// # Errors
    ///
    /// Returns [`CoreError`] if the runtime or the thread cannot be created.
    pub fn spawn_with_startup<B, F, S>(
        allow: SendAllowList,
        plan: Option<StartupPlan<S>>,
        make_backend: F,
    ) -> Result<(Self, mpsc::Receiver<Event>), CoreError>
    where
        B: Backend + 'static,
        F: FnOnce() -> B + Send + 'static,
        S: SecretStore + 'static,
    {
        let (command_tx, command_rx) = mpsc::channel(COMMAND_QUEUE);
        let (event_tx, event_rx) = mpsc::channel(EVENT_QUEUE);
        let drain = CancellationToken::new();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(CoreError::Runtime)?;

        let thread_drain = drain.clone();
        let thread = std::thread::Builder::new()
            .name("lunfa-core".to_owned())
            .stack_size(CORE_STACK_BYTES)
            .spawn(move || {
                let local = tokio::task::LocalSet::new();
                local.block_on(
                    &runtime,
                    run(
                        make_backend,
                        plan,
                        allow,
                        command_rx,
                        event_tx,
                        thread_drain,
                    ),
                );
                drop(local);
                // Dropping a runtime waits for its blocking tasks, forever if one is stuck.
                runtime.shutdown_timeout(RUNTIME_SHUTDOWN_LIMIT);
            })
            .map_err(CoreError::Thread)?;

        let core = Self {
            commands: CommandSender { tx: command_tx },
            drain,
            thread,
        };
        Ok((core, event_rx))
    }

    /// A new handle for sending commands.
    #[must_use]
    pub fn sender(&self) -> CommandSender {
        self.commands.clone()
    }

    /// Stops the core soon: it answers the commands already queued (and the one it is
    /// running), for at most [`SHUTDOWN_DRAIN_LIMIT`], then stops. Updates are no longer
    /// pushed, and whatever is still running or queued at the limit is dropped
    /// unanswered. Blocks until the core thread has stopped.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Panicked`] if the core thread panicked.
    pub fn shutdown(self) -> Result<(), CoreError> {
        self.drain.cancel();
        self.thread.join().map_err(|_| CoreError::Panicked)
    }

    /// Lets the core answer every queued command, then stops it. Blocks until every
    /// [`CommandSender`] has been dropped.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Panicked`] if the core thread panicked.
    pub fn finish(self) -> Result<(), CoreError> {
        drop(self.commands);
        self.thread.join().map_err(|_| CoreError::Panicked)
    }
}

async fn run<B, F, S>(
    make_backend: F,
    plan: Option<StartupPlan<S>>,
    allow: SendAllowList,
    mut commands: mpsc::Receiver<Command>,
    events: mpsc::Sender<Event>,
    drain: CancellationToken,
) where
    B: Backend,
    F: FnOnce() -> B,
    S: SecretStore,
{
    // Shutdown first drains the queue; this stops everything once the drain's time is up.
    let cancel = CancellationToken::new();
    let stop = cancel.clone();
    let deadline = drain.clone();
    let _timer = tokio::task::spawn_local(async move {
        deadline.cancelled().await;
        tokio::time::sleep(SHUTDOWN_DRAIN_LIMIT).await;
        stop.cancel();
    });
    let backend = make_backend();
    tracing::info!(
        backend = backend.name(),
        allowed_chats = allow.len(),
        "core started"
    );
    let mut startup = Startup::new(plan);
    // Held until the core stops, after the databases are closed.
    let instance = startup
        .hold_instance(&mut commands, &events, &cancel, &drain)
        .await;
    if instance.is_some() {
        startup.open_databases(&backend, &events, &cancel).await;
    }
    if instance.is_some() && !cancel.is_cancelled() {
        run_commands(
            &backend,
            &allow,
            &mut startup,
            &mut commands,
            &events,
            &cancel,
            &drain,
        )
        .await;
    }
    // Open databases must be closed before the process exits (see `AppDb`): the
    // backend's first, since its tasks write to the app databases.
    backend.close().await;
    for (_, db) in startup.databases {
        db.close().await;
    }
    drop(instance);
    tracing::info!("core stopped");
}

/// Startup as the core runs it (`SPEC.md`, Startup; #29, #62).
struct Startup<S> {
    plan: Option<StartupPlan<S>>,
    /// From [`Command::UsePassphrase`], until every database is open.
    passphrase: Option<Passphrase>,
    progress: Progress,
    /// The app databases open so far, closed when the core stops.
    databases: Vec<(AccountId, AppDb)>,
    /// Whether the window is locked ([`Command::LockApp`]).
    locked: bool,
    /// Whether an older keyring entry still holds a key while the lock is on, as last
    /// found with the passphrase ([`Event::AppLock`]'s `old_key_copies`).
    old_key_copies: bool,
    /// The app lock without a plan (the demo and fake backends).
    memory_lock: MemoryLock,
    /// Startup stopped at the keyring step because the keyring is locked: the core
    /// watches it and starts the step again by itself once the user unlocks it (#80).
    keyring_locked: bool,
    /// Scheduled sends (#39), read from each account's database once it opens.
    schedules: Scheduler,
    /// Whether a backend without databases gave its starting schedules.
    schedules_seeded: bool,
    /// Staged Telegram imports (#81) without databases (the demo and fake backends).
    telegram: TelegramMemory,
    /// Accounts whose database did not open for a reason of their own (a key gone, a
    /// file the key doesn't open): Lunfa goes on without them, and Retry tries them
    /// again. Nothing of theirs is made anew or written over meanwhile. Each keeps its
    /// [`AccountSummary::problem`], for the account list.
    broken: Vec<AccountSummary>,
}

/// How often a locked keyring is looked at while startup waits for the user to unlock
/// it. Each look is one uncached D-Bus property read.
const UNLOCK_POLL: Duration = Duration::from_secs(1);

/// Waits until `store` says it is unlocked. Pending forever when it can't tell, so the
/// Retry button stays the only way on. Cancellation safe: it keeps no state.
async fn keyring_unlocked(store: &impl SecretStore) {
    loop {
        tokio::time::sleep(UNLOCK_POLL).await;
        if keyring_locked(store).await == Some(false) {
            return;
        }
    }
}

/// Where startup is: the step, since when, and why it stopped if it did.
///
/// It goes forward only, except that `keyring` and `open_database` repeat for each
/// account; `ready` comes once per run. A failure holds it at its step until
/// [`Progress::retry`].
#[derive(Debug)]
struct Progress {
    state: StartupState,
    /// The account `state` is about, during the database steps.
    account: Option<AccountId>,
    since: Instant,
    failure: Option<StartupFailure>,
    /// The backend's catch-up stage last seen; `None` asks for the current one.
    seen: Option<CatchUp>,
}

impl Progress {
    fn new() -> Self {
        Self {
            state: StartupState::Starting,
            account: None,
            since: Instant::now(),
            failure: None,
            seen: None,
        }
    }

    fn event(&self, request_id: Option<RequestId>) -> Event {
        Event::StartupState {
            request_id,
            state: self.state,
            account: self.account.clone(),
            elapsed_ms: u64::try_from(self.since.elapsed().as_millis()).unwrap_or(u64::MAX),
            failure: self.failure.clone(),
        }
    }

    /// Moves to `state`, about `account`. Returns whether that is a change.
    fn enter_for(&mut self, state: StartupState, account: Option<&AccountId>) -> bool {
        if self.state == state && self.account.as_ref() == account {
            return false;
        }
        self.state = state;
        self.account = account.cloned();
        self.since = Instant::now();
        true
    }

    /// Moves to `state`, about all of Lunfa. Returns whether that is a change.
    fn enter(&mut self, state: StartupState) -> bool {
        self.enter_for(state, None)
    }

    /// Moves to `state` if it is further on. Returns whether it moved.
    fn advance(&mut self, state: StartupState) -> bool {
        state > self.state && self.enter(state)
    }

    fn fail(&mut self, code: ErrorCode, account: Option<AccountId>, reason: String) {
        tracing::warn!(
            state = self.state.as_str(),
            account = account.as_ref().map(AccountId::as_str),
            reason,
            "startup stopped"
        );
        self.failure = Some(StartupFailure {
            code,
            account,
            reason,
        });
    }

    /// Clears a failure so its step runs again. Returns whether there was one.
    fn retry(&mut self) -> bool {
        if self.failure.take().is_none() {
            return false;
        }
        self.since = Instant::now();
        self.seen = None;
        true
    }

    /// Whether startup waits for the backend to catch up.
    fn waits_on_backend(&self) -> bool {
        self.failure.is_none()
            && self.state >= StartupState::ShowCachedUi
            && self.state < StartupState::Ready
    }

    /// Takes in the backend's answer to [`Backend::catch_up`]. Returns the event to push,
    /// if any.
    fn caught_up(&mut self, stage: Result<CatchUp, BackendError>) -> Option<Event> {
        match stage {
            Ok(stage) => {
                self.seen = Some(stage);
                let state = match stage {
                    CatchUp::Connecting => StartupState::Connect,
                    CatchUp::Draining => StartupState::DrainQueue,
                    CatchUp::Drained => StartupState::Ready,
                };
                // A reconnect before ready (draining, then connecting again) changes
                // nothing here: the connection state shows it (#63).
                self.advance(state).then(|| self.event(None))
            }
            Err(err) => {
                // Catching up failed before it started: a connection failure.
                self.advance(StartupState::Connect);
                self.fail(ErrorCode::Backend, None, err.message);
                Some(self.event(None))
            }
        }
    }
}

/// How often startup looks again whether the other Lunfa has quit.
const INSTANCE_POLL: Duration = Duration::from_secs(1);

impl<S: SecretStore> Startup<S> {
    /// Takes the plan's server directory for this process ([`InstanceLock`]) before
    /// anything reads it. While another Lunfa holds it, startup stops at `starting` with
    /// [`ErrorCode::AlreadyRunning`] and nothing reaches the backend: every command but
    /// the startup ones is refused. It goes on by itself once the other one quits, or at
    /// Retry. `None` if the core stopped meanwhile; `Some(None)` without a plan (the
    /// fakes) or on a file system without locks, where it goes on unguarded.
    async fn hold_instance(
        &mut self,
        commands: &mut mpsc::Receiver<Command>,
        events: &mpsc::Sender<Event>,
        cancel: &CancellationToken,
        drain: &CancellationToken,
    ) -> Option<Option<InstanceLock>> {
        let Some(plan) = &self.plan else {
            return Some(None);
        };
        let dir = plan.server_dir.clone();
        loop {
            match InstanceLock::try_acquire(&dir) {
                Ok(Some(lock)) => {
                    if self.progress.retry() {
                        push_now(events, self.progress.event(None));
                    }
                    return Some(Some(lock));
                }
                Ok(None) if self.progress.failure.is_none() => {
                    self.progress.fail(
                        ErrorCode::AlreadyRunning,
                        None,
                        format!(
                            "Lunfa is already running with this data ({}). Quit the other \
                             one (a window, or lunfa-cli) and this one goes on by itself",
                            dir.display()
                        ),
                    );
                    push_now(events, self.progress.event(None));
                }
                Ok(None) => {}
                Err(err) => {
                    tracing::warn!(error = %err, "could not check for another Lunfa: going on");
                    return Some(None);
                }
            }
            let command = tokio::select! {
                biased;
                () = cancel.cancelled() => return None,
                () = drain.cancelled() => return None,
                command = commands.recv() => match command {
                    Some(command) => command,
                    None => return None,
                },
                () = tokio::time::sleep(INSTANCE_POLL) => continue,
            };
            let request_id = command.request_id();
            let answer = match command {
                Command::GetStartupState { .. } => self.progress.event(Some(request_id)),
                Command::RetryStartup { .. } => {
                    // Looked at again right away; a new failure is pushed if still held.
                    self.progress.retry();
                    self.progress.event(Some(request_id))
                }
                _ => Event::Error {
                    request_id: Some(request_id),
                    code: ErrorCode::AlreadyRunning,
                    message: "Lunfa is already running with this data; quit the other one \
                              first"
                        .to_owned(),
                },
            };
            if !send(events, cancel, answer).await {
                return None;
            }
        }
    }

    fn new(plan: Option<StartupPlan<S>>) -> Self {
        Self {
            plan,
            passphrase: None,
            progress: Progress::new(),
            databases: Vec::new(),
            locked: false,
            old_key_copies: false,
            memory_lock: MemoryLock::default(),
            keyring_locked: false,
            schedules: Scheduler::default(),
            schedules_seeded: false,
            telegram: TelegramMemory::default(),
            broken: Vec::new(),
        }
    }

    /// Reads the schedules of accounts whose databases opened since last time; without
    /// databases, takes the backend's starting ones, once.
    async fn load_schedules<B: Backend>(&mut self, backend: &B) {
        if self.plan.is_none() {
            if !self.schedules_seeded {
                self.schedules_seeded = true;
                for (account, send) in backend.demo_scheduled() {
                    self.schedules.put(&account, send);
                }
            }
            return;
        }
        for (account, db) in &self.databases {
            if let Err(err) = self.schedules.load(account, db).await {
                tracing::warn!(%account, error = %err, "could not read the scheduled sends");
            }
        }
    }

    /// The keyring and database steps for each account whose database is not open yet,
    /// then `show_cached_ui`. Pushes each step as it begins, and stops at the first
    /// failure. Without a plan (the fake and demo backends) it goes straight to
    /// `show_cached_ui`.
    async fn open_databases<B: Backend>(
        &mut self,
        backend: &B,
        events: &mpsc::Sender<Event>,
        cancel: &CancellationToken,
    ) {
        // Steps are queued without waiting, like progress: they are few, and the first
        // goes into an empty queue.
        let push = |event: Event| {
            if events.try_send(event).is_err() {
                tracing::warn!("dropped a startup event: the event queue is full or closed");
            }
        };
        if let Some(plan) = &self.plan {
            let accounts = match backend.accounts().await {
                Ok(accounts) => accounts,
                Err(err) => {
                    self.keyring_locked = false;
                    self.progress.enter(StartupState::Keyring);
                    self.progress.fail(
                        ErrorCode::Backend,
                        None,
                        format!("could not list the accounts: {err}"),
                    );
                    push(self.progress.event(None));
                    return;
                }
            };
            for account in accounts {
                if self.databases.iter().any(|(id, _)| *id == account.id) {
                    continue;
                }
                let progress = &mut self.progress;
                let id = &account.id;
                let mut on_step = |state: StartupState| {
                    if progress.enter_for(state, Some(id)) {
                        push(progress.event(None));
                    }
                };
                let opening = open_app_db(
                    &plan.store,
                    plan.server,
                    &plan.server_dir,
                    &account.id,
                    self.passphrase.as_ref(),
                    cancel,
                    &mut on_step,
                );
                // `open_app_db` watches `cancel` itself, so that a database half-way open
                // is finished and closed rather than dropped.
                match opening.await {
                    Ok((db, store_key)) => {
                        backend.attach_store_key(&account.id, store_key);
                        backend.attach_app_db(&account.id, db.clone());
                        self.databases.push((account.id, db));
                    }
                    Err(OpenError::Cancelled) => return,
                    // This account only: the others go on (Nico's project lead, 24/12).
                    Err(err) if only_this_account(&err) => {
                        if !self.broken.iter().any(|b| b.id == account.id) {
                            push(broken_account(&account.id, &err));
                            let account = AccountSummary {
                                problem: Some(problem(&err)),
                                ..account
                            };
                            push(Event::AccountUpdated {
                                account: account.clone(),
                            });
                            self.broken.push(account);
                        }
                    }
                    Err(err) => {
                        let code = match err {
                            OpenError::Key(KeyError::Timeout(_)) => ErrorCode::Timeout,
                            OpenError::NeedsPassphrase => ErrorCode::PassphraseNeeded,
                            OpenError::Passphrase(PassphraseError::WrongPassphrase) => {
                                ErrorCode::WrongPassphrase
                            }
                            OpenError::Passphrase(PassphraseError::BadPassphrase) => {
                                ErrorCode::InvalidCommand
                            }
                            _ => ErrorCode::Backend,
                        };
                        // A locked keyring is waited on: unlocking it starts the step again.
                        let keyring_failed = matches!(
                            err,
                            OpenError::Key(KeyError::Timeout(_) | KeyError::Store(_))
                        );
                        self.keyring_locked =
                            keyring_failed && keyring_locked(&plan.store).await == Some(true);
                        let mut reason = format!("the app database did not open: {err}");
                        if self.keyring_locked {
                            reason.push_str(
                                ". The keyring is locked: unlock it and Lunfa goes on by \
                                 itself, or use a passphrase",
                            );
                        }
                        // A wrong passphrase must not be tried again by a plain Retry.
                        self.passphrase = None;
                        self.progress.fail(code, Some(account.id), reason);
                        push(self.progress.event(None));
                        return;
                    }
                }
            }
        }
        // Every database is open. With the app lock on the passphrase is kept, so an
        // account linked later gets its key wrapped too; otherwise it isn't needed.
        if !self
            .lock_accounts()
            .is_some_and(|accounts| accounts.enabled())
        {
            self.passphrase = None;
        }
        if self.progress.advance(StartupState::ShowCachedUi) {
            push(self.progress.event(None));
        }
    }
}

/// [`keyring_unlocked`] for the plan's keyring; pending forever without a plan.
async fn unlocked<S: SecretStore>(plan: Option<&StartupPlan<S>>) {
    match plan {
        Some(plan) => keyring_unlocked(&plan.store).await,
        None => std::future::pending().await,
    }
}

/// Queues `event` without waiting, like startup progress.
fn push_now(events: &mpsc::Sender<Event>, event: Event) {
    if events.try_send(event).is_err() {
        tracing::warn!("dropped a startup event: the event queue is full or closed");
    }
}

/// An attachment load or a video to open, running beside the command loop.
type Load<'a> = std::pin::Pin<Box<dyn std::future::Future<Output = Event> + 'a>>;

/// What a [`Load`] is, so its answer goes the right way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Beside {
    /// An attachment load or a video to open: at most [`ATTACHMENTS_AT_ONCE`].
    Load,
    /// Saving a Telegram import (#81).
    Import,
    /// A send, another change that goes out over the network, or a read report, in
    /// its [`Lane`] (by its place in [`Lanes`]): one at a time, in order.
    Send(usize),
}

/// Sends and the other changes that go out over the network, run beside the command
/// loop one at a time, in the order asked. A send waits on the network (for the queued
/// messages to come in first, then for the server's answer, which a dead connection
/// holds until its keepalive gives up), and opening or reading a chat must not wait
/// behind it.
#[derive(Default)]
struct Lane {
    /// Waiting their turn, each with the voice recording it sends, if it does.
    queue: VecDeque<(Command, Option<std::path::PathBuf>)>,
    /// Whether one is running, and the voice recording it sends.
    running: Option<Option<std::path::PathBuf>>,
}

impl Lane {
    /// Takes `command`: it comes back to start now if nothing else is running.
    fn take(&mut self, command: Command, recording: Option<std::path::PathBuf>) -> Option<Command> {
        if self.running.is_some() {
            self.queue.push_back((command, recording));
            None
        } else {
            self.running = Some(recording);
            Some(command)
        }
    }

    /// The running one answered `event`: deletes its voice recording once sent, and
    /// hands back the next to start.
    fn finished(&mut self, voice: &VoiceNotes, event: &Event) -> Option<Command> {
        if let Some(Some(path)) = self.running.take()
            && matches!(event, Event::MessageSent { .. })
            && let Err(err) = voice.discard(&path)
        {
            // The next start sweeps it.
            tracing::warn!(error = %err.kind(), "could not delete a sent voice recording");
        }
        let (next, recording) = self.queue.pop_front()?;
        self.running = Some(recording);
        Some(next)
    }
}

/// Which [`Lane`] a command runs in.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LaneKey {
    /// Each account has its own lanes: one account's dead connection must not hold
    /// another's sends.
    account: AccountId,
    /// Marking read has a lane of its own: its read sync and receipts go out over the
    /// network too, but a chat's unread count must not wait behind a stuck send.
    reports: bool,
}

/// Every [`Lane`] made so far, found by its place: lanes are few (two an account) and
/// stay for the run.
#[derive(Default)]
struct Lanes(Vec<(LaneKey, Lane)>);

impl Lanes {
    /// The place of `key`'s lane, made if new.
    fn place(&mut self, key: LaneKey) -> usize {
        if let Some(at) = self.0.iter().position(|(k, _)| *k == key) {
            return at;
        }
        self.0.push((key, Lane::default()));
        self.0.len() - 1
    }

    fn lane(&mut self, at: usize) -> Option<&mut Lane> {
        self.0.get_mut(at).map(|(_, lane)| lane)
    }

    fn running(&self) -> bool {
        self.0.iter().any(|(_, lane)| lane.running.is_some())
    }
}

/// The [`Lane`] `command` runs in, if it goes out over the network.
fn lane_of(command: &Command) -> Option<LaneKey> {
    let (account, reports) = match command {
        Command::SendText { account, .. }
        | Command::SendFiles { account, .. }
        | Command::ForwardMessage { account, .. }
        | Command::RetrySend { account, .. }
        | Command::EditText { account, .. }
        | Command::React { account, .. }
        | Command::DeleteMessage { account, .. }
        | Command::AcceptChat { account, .. }
        | Command::BlockChat { account, .. }
        | Command::UnblockChat { account, .. }
        | Command::DeleteChat { account, .. }
        | Command::SetTyping { account, .. }
        | Command::SetChatTimer { account, .. } => (account, false),
        Command::MarkRead { account, .. } => (account, true),
        _ => return None,
    };
    Some(LaneKey {
        account: account.clone(),
        reports,
    })
}

/// Runs one [`Lane`] command. What it pushes on the way (a forward's new messages) goes
/// out before its answer.
async fn send_beside<B: Backend>(
    backend: &B,
    allow: &SendAllowList,
    command: Command,
    events: &mpsc::Sender<Event>,
) -> Event {
    let mut pushed = Vec::new();
    let answer = dispatch(backend, allow, command, &mut |event| pushed.push(event)).await;
    for event in pushed {
        if events.send(event).await.is_err() {
            break;
        }
    }
    answer
}

/// The work running beside the command loop: started through `start`, answered
/// through `done`.
struct Loads<'a> {
    start: mpsc::UnboundedSender<(Beside, Load<'a>)>,
    done: mpsc::UnboundedReceiver<(Beside, Event)>,
    /// Attachment loads and video opens running.
    running: usize,
}

impl<'a> Loads<'a> {
    fn start(&mut self, kind: Beside, load: Load<'a>) {
        if self.start.send((kind, load)).is_ok() && kind == Beside::Load {
            self.running += 1;
        }
    }
}

/// Runs every load it is handed until it answers, whatever the command loop is waiting
/// on. A load can hold the app database's only connection across a wait; if it moved
/// only when the loop polled it, a command waiting for that connection would wait for
/// ever (the stall of 27/12/2026).
async fn run_loads(
    mut started: mpsc::UnboundedReceiver<(Beside, Load<'_>)>,
    done: mpsc::UnboundedSender<(Beside, Event)>,
) {
    let mut running = FuturesUnordered::new();
    loop {
        tokio::select! {
            load = started.recv() => match load {
                Some((kind, load)) => running.push(async move { (kind, load.await) }),
                None => break,
            },
            Some(event) = running.next(), if !running.is_empty() => {
                if done.send(event).is_err() {
                    break;
                }
            }
        }
    }
}

/// Answers commands, pushes updates and follows the backend's catch-up until shutdown.
async fn run_commands<B: Backend, S: SecretStore>(
    backend: &B,
    allow: &SendAllowList,
    startup: &mut Startup<S>,
    commands: &mut mpsc::Receiver<Command>,
    events: &mpsc::Sender<Event>,
    cancel: &CancellationToken,
    drain: &CancellationToken,
) {
    // Attachment loads run beside the other commands, a few at a time: a download (400 ms
    // in the demo, a CDN round trip on Signal) must not hold up opening a chat. They run
    // in their own future, polled whatever the loop waits on.
    let (start, started) = mpsc::unbounded_channel();
    let (finished, done) = mpsc::unbounded_channel();
    let loads = Loads {
        start,
        done,
        running: 0,
    };
    tokio::select! {
        () = command_loop(backend, allow, startup, commands, events, cancel, drain, loads) => {}
        () = run_loads(started, finished) => {}
    }
}

/// [`run_commands`]'s loop, with the loads running beside it.
#[allow(clippy::too_many_arguments)]
async fn command_loop<'a, B: Backend, S: SecretStore>(
    backend: &'a B,
    allow: &'a SendAllowList,
    startup: &mut Startup<S>,
    commands: &mut mpsc::Receiver<Command>,
    events: &'a mpsc::Sender<Event>,
    cancel: &CancellationToken,
    drain: &CancellationToken,
    mut loads: Loads<'a>,
) {
    let mut waiting: VecDeque<(Command, Option<VideoSlot>)> = VecDeque::new();
    // Videos being played (#237), served from memory on loopback; started the first time
    // one opens. Dropping it at the end of the loop stops it and frees every video.
    let mut videos: Option<Arc<Videos>> = None;
    // A link runs beside the other commands too (#213): it waits minutes for a phone.
    let mut linking: Option<Linking<'_>> = None;
    // Saving a Telegram import runs beside the other commands as well (#81): a large
    // one takes minutes.
    let mut importing: Option<Importing> = None;
    // Sends run beside the other commands too, one at a time and in order, in a lane per
    // account; read reports in another.
    let mut lanes = Lanes::default();
    // Recordings for voice notes: one owner-only folder, emptied now, so a
    // recording left by a crash or a failed send doesn't stay on disk. The instance lock
    // is held, so no other Lunfa is recording there.
    let voice = match &startup.plan {
        Some(plan) => VoiceNotes::new(crate::voice::voice_dir(&plan.server_dir)),
        None => VoiceNotes::temporary(),
    };
    let swept = voice.sweep();
    if swept > 0 {
        tracing::info!(
            recordings = swept,
            "removed voice recordings left from before"
        );
    }
    loop {
        let waits = startup.progress.waits_on_backend();
        let seen = startup.progress.seen;
        let watch_unlock = startup.keyring_locked
            && startup.progress.failure.is_some()
            && startup.progress.state == StartupState::Keyring;
        // Shutting down: answer what is already queued, nothing new from the backend
        // (`cancel` still ends it at SHUTDOWN_DRAIN_LIMIT).
        if drain.is_cancelled() {
            // A send under way, and those asked before it, finish first, as they would
            // have before the stop.
            if lanes.running() {
                let done = tokio::select! {
                    biased;
                    () = cancel.cancelled() => None,
                    done = loads.done.recv() => done,
                };
                let Some((kind, event)) = done else {
                    break;
                };
                if let Beside::Send(at) = kind
                    && let Some(next) = lanes.lane(at).and_then(|l| l.finished(&voice, &event))
                {
                    let next = send_beside(backend, allow, next, events);
                    loads.start(Beside::Send(at), Box::pin(next));
                }
                if !send(events, cancel, event).await {
                    break;
                }
                continue;
            }
            match commands.try_recv() {
                Ok(command) if cancel.is_cancelled() => drop(command),
                Ok(Command::GetStartupState { request_id }) => {
                    if !send(events, cancel, startup.progress.event(Some(request_id))).await {
                        break;
                    }
                    continue;
                }
                Ok(command) => {
                    if !answer_while_draining(backend, allow, command, events, cancel).await {
                        break;
                    }
                    continue;
                }
                Err(_) => break,
            }
            break;
        }
        // Disappearing messages whose time came go first, wherever the core is: at
        // startup that is right after each database opens, before the UI reads it (#38).
        let (next_expiry, gone) = sweep_expired(backend, &startup.databases).await;
        let mut stopped = false;
        for event in gone {
            if !send(events, cancel, event).await {
                stopped = true;
                break;
            }
        }
        if stopped {
            break;
        }
        let expiry_wait = next_expiry
            .map(|at| Duration::from_millis(at.saturating_sub(wall_clock_ms())).min(EXPIRY_TICK));
        // Scheduled sends go out once startup is done. The sleep is at most a tick, so a
        // clock change or a suspend is seen; `due_now` says whether it ends at the send's
        // time.
        startup.load_schedules(backend).await;
        let due = (startup.progress.state == StartupState::Ready)
            .then(|| startup.schedules.next_due())
            .flatten();
        let (wait, due_now) = match &due {
            Some((_, send)) => {
                let left =
                    Duration::from_millis(send.send_at_ms.saturating_sub(schedule::now_ms()));
                if left <= SCHEDULE_TICK {
                    (left, true)
                } else {
                    (SCHEDULE_TICK, false)
                }
            }
            None => (SCHEDULE_TICK, false),
        };
        // `recv`, `cancelled`, `next_update` and `catch_up` are all cancellation safe
        // (the last two by the Backend contract), and so is `loads.done` and the
        // schedule's sleep. Commands come first, then updates, so the backlog is pushed
        // before `ready`.
        let command = tokio::select! {
            biased;
            () = cancel.cancelled() => break,
            () = drain.cancelled() => continue,
            command = commands.recv() => match command {
                Some(command) => command,
                None => break,
            },
            () = unlocked(startup.plan.as_ref()), if watch_unlock => {
                tracing::info!("the keyring was unlocked: starting the keyring step again");
                startup.keyring_locked = false;
                if startup.progress.retry() {
                    push_now(events, startup.progress.event(None));
                    // Not raced against `cancel`: it watches it itself (see above).
                    startup.open_databases(backend, events, cancel).await;
                }
                continue;
            }
            event = poll_link(&mut linking), if linking.is_some() => {
                let (tried_first, made) = linking
                    .take()
                    .map_or((None, None), |link| (link.tried_first, link.made));
                let linked = match &event {
                    Event::Linked { account, .. } => Some(account.id.clone()),
                    _ => None,
                };
                if !send(events, cancel, event).await {
                    break;
                }
                // Not again if it was tried before the link and failed: that was said once.
                match (linked, made) {
                    (Some(account), _) if tried_first.as_ref() != Some(&account) => {
                        startup.open_linked(backend, &account, events, cancel).await;
                    }
                    (None, Some(account)) => startup.forget_unlinked(&account).await,
                    _ => {}
                }
                continue;
            }
            Some((kind, event)) = loads.done.recv() => {
                match kind {
                    Beside::Import => importing = None,
                    Beside::Send(at) => {
                        if let Some(next) = lanes.lane(at).and_then(|l| l.finished(&voice, &event)) {
                            let next = send_beside(backend, allow, next, events);
                            loads.start(Beside::Send(at), Box::pin(next));
                        }
                    }
                    Beside::Load => {
                        loads.running -= 1;
                        if let Some((next, slot)) = waiting.pop_front() {
                            let next = beside(backend, allow, slot, next, events);
                            loads.start(Beside::Load, Box::pin(next));
                        }
                    }
                }
                if !send(events, cancel, event).await {
                    break;
                }
                continue;
            }
            () = tokio::time::sleep(expiry_wait.unwrap_or(EXPIRY_TICK)), if expiry_wait.is_some() => continue,
            () = tokio::time::sleep(wait), if due.is_some() => {
                if due_now && let Some((account, due)) = due {
                    let store = store_for(startup.plan.is_some(), &startup.databases, &account);
                    let fired =
                        schedule::fire(backend, allow, &mut startup.schedules, store, &account, due)
                            .await;
                    for event in fired {
                        if !send(events, cancel, event).await {
                            break;
                        }
                    }
                }
                continue;
            }
            update = backend.next_update() => {
                if let Update::ChatRemoved { account, chat } = &update {
                    let store = store_for(startup.plan.is_some(), &startup.databases, account);
                    schedule::drop_chat(&mut startup.schedules, &store, account, chat).await;
                }
                if !send(events, cancel, pushed(update)).await {
                    break;
                }
                continue;
            }
            stage = backend.catch_up(seen), if waits => {
                if let Some(event) = startup.progress.caught_up(stage)
                    && !send(events, cancel, event).await
                {
                    break;
                }
                continue;
            }
        };
        tracing::debug!(kind = <&str>::from(command.kind()), request_id = %command.request_id(), "command");
        // A video takes its slot before its download starts, so a fourth is refused at
        // once, not after up to 128 MiB.
        let mut slot = None;
        if let Command::OpenVideo { request_id, .. } = command {
            let taken = if startup.is_locked() {
                // The lock covers what the window shows.
                Err((ErrorCode::NotAllowed, "Lunfa is locked".to_owned()))
            } else {
                open_videos(&mut videos)
                    .map_err(|message| (ErrorCode::Unavailable, message))
                    .and_then(|videos| {
                        videos.reserve().ok_or_else(|| {
                            (
                                ErrorCode::Busy,
                                format!(
                                    "{VIDEOS_AT_ONCE} videos are open already: close one first"
                                ),
                            )
                        })
                    })
            };
            match taken {
                Ok(taken) => slot = Some(taken),
                Err((code, message)) => {
                    let event = Event::Error {
                        request_id: Some(request_id),
                        code,
                        message,
                    };
                    if !send(events, cancel, event).await {
                        break;
                    }
                    continue;
                }
            }
        }
        if matches!(
            command,
            Command::VoiceNotePath { .. } | Command::DiscardVoiceNote { .. }
        ) {
            let event = voice_command(&voice, startup.is_locked(), command);
            if !send(events, cancel, event).await {
                break;
            }
            continue;
        }
        // A recording is deleted once its voice note is sent: the upload has its bytes.
        let recording = match &command {
            Command::SendFiles {
                files, voice: true, ..
            } => files
                .first()
                .map(std::path::PathBuf::from)
                .filter(|path| voice.owns(path)),
            _ => None,
        };
        // A text is kept as it's asked for, not when its turn comes: one waiting behind
        // a slow send then shows when its chat is opened again, and outlives a kill.
        // What can't go is answered now, so nothing is kept for it.
        if let Command::SendText {
            request_id,
            account,
            chat,
            text,
            quote,
            mentions,
        } = &command
        {
            if let Some(refused) = text_refused(
                backend,
                allow,
                *request_id,
                account,
                chat,
                text,
                quote.as_ref(),
                mentions,
            )
            .await
            {
                if !send(events, cancel, refused).await {
                    break;
                }
                continue;
            }
            backend
                .hold_text(account, chat, text, quote.as_ref(), mentions)
                .await;
        }
        // Files too, with what is known of them before they're read (never view-once).
        if let Command::SendFiles {
            request_id,
            account,
            chat,
            files,
            text,
            quote,
            view_once,
            voice,
            duration_ms,
        } = &command
        {
            let text = caption(text.clone());
            if let Some(refused) = files_refused(
                backend,
                allow,
                *request_id,
                account,
                chat,
                files,
                &text,
                quote.as_ref(),
                (*view_once, *voice, *duration_ms),
            )
            .await
            {
                if !send(events, cancel, refused).await {
                    break;
                }
                continue;
            }
            let (paths, voice) = (files.clone(), *voice);
            if !*view_once
                && let Ok(Some(held)) =
                    tokio::task::spawn_blocking(move || held_files(&paths, voice)).await
            {
                backend
                    .hold_files(account, chat, &text, &held, quote.as_ref())
                    .await;
            }
        }
        if let Some(key) = lane_of(&command) {
            let at = lanes.place(key);
            if let Some(now) = lanes.lane(at).and_then(|l| l.take(command, recording)) {
                let now = send_beside(backend, allow, now, events);
                loads.start(Beside::Send(at), Box::pin(now));
            }
            continue;
        }
        if matches!(
            command,
            Command::LoadAttachment { .. } | Command::OpenVideo { .. }
        ) {
            if loads.running < ATTACHMENTS_AT_ONCE {
                loads.start(
                    Beside::Load,
                    Box::pin(beside(backend, allow, slot, command, events)),
                );
            } else {
                waiting.push_back((command, slot));
            }
            continue;
        }
        if let Command::CloseVideo { request_id, url } = &command {
            if let Some(videos) = &videos {
                videos.server.forget(url);
            }
            let event = Event::VideoClosed {
                request_id: *request_id,
            };
            if !send(events, cancel, event).await {
                break;
            }
            continue;
        }
        if let Command::CancelTelegramImport {
            request_id,
            account,
            batch,
        } = &command
        {
            // Nothing saving (it just ended, say) is fine: there is nothing to stop.
            if let Some(running) = &importing
                && running.account == *account
                && running.batch == *batch
            {
                tracing::info!("the Telegram import was cancelled");
                running.stop.cancel();
            }
            let answer = Event::TelegramImportCancelled {
                request_id: *request_id,
            };
            if !send(events, cancel, answer).await {
                break;
            }
            continue;
        }
        if stage::account_of(&command).is_some() && importing.is_some() {
            let busy = Event::Error {
                request_id: Some(command.request_id()),
                code: ErrorCode::Busy,
                message: "a Telegram import is being saved: wait for it to finish".to_owned(),
            };
            if !send(events, cancel, busy).await {
                break;
            }
            continue;
        }
        if let Command::CommitTelegramImport {
            request_id,
            account,
            batch,
        } = &command
            && startup.plan.is_some()
            && let Some((_, db)) = startup.databases.iter().find(|(id, _)| id == account)
        {
            let (request_id, account, batch, db) =
                (*request_id, account.clone(), batch.clone(), db.clone());
            let stop = CancellationToken::new();
            let (running_account, running_batch, running_stop) =
                (account.clone(), batch.clone(), stop.clone());
            importing = Some(Importing {
                account: running_account,
                batch: running_batch,
                stop: running_stop,
            });
            loads.start(
                Beside::Import,
                Box::pin(async move {
                    // Progress is rare and must not wait on a slow reader; the rows that
                    // follow must all arrive, so they are sent after, waiting.
                    let mut rows = Vec::new();
                    let answer = {
                        let mut push = |event: Event| {
                            if matches!(event, Event::TelegramCommitting { .. }) {
                                if events.try_send(event).is_err() {
                                    tracing::warn!(
                                        "dropped a progress event: the event queue is full"
                                    );
                                }
                            } else {
                                rows.push(event);
                            }
                        };
                        commit::commit(
                            backend,
                            ImportStore::Db(&db),
                            request_id,
                            account,
                            batch,
                            &mut push,
                            &stop,
                        )
                        .await
                    };
                    for row in rows {
                        if events.send(row).await.is_err() {
                            break;
                        }
                    }
                    answer
                }),
            );
            continue;
        }
        if let Command::CancelLink { request_id, link } = command {
            let not_running = |message: String| Event::Error {
                request_id: Some(request_id),
                code: ErrorCode::NotFound,
                message,
            };
            let answer = match linking.take() {
                Some(running) if running.request_id == link => {
                    // Dropping the future stops the link; then what it began goes.
                    let Linking {
                        tried_first,
                        made,
                        run,
                        ..
                    } = running;
                    drop(run);
                    if let Some(account) = backend.link_abandoned().await {
                        // Too late: the phone had linked it. It stays, as any link.
                        tracing::info!("a cancel came after the phone linked: kept");
                        let linked = Event::Linked {
                            request_id: link,
                            account: account.clone(),
                        };
                        if !send(events, cancel, linked).await {
                            break;
                        }
                        if tried_first.as_ref() != Some(&account.id) {
                            startup
                                .open_linked(backend, &account.id, events, cancel)
                                .await;
                        }
                        not_running(format!("link {link} had already finished"))
                    } else {
                        tracing::info!("the link was cancelled");
                        if let Some(account) = &made {
                            startup.forget_unlinked(account).await;
                        }
                        let stopped = Event::Error {
                            request_id: Some(link),
                            code: ErrorCode::Cancelled,
                            message: "the link was cancelled".to_owned(),
                        };
                        if !send(events, cancel, stopped).await {
                            break;
                        }
                        Event::LinkCancelled { request_id }
                    }
                }
                other => {
                    linking = other;
                    not_running(format!("no link {link} is running"))
                }
            };
            if !send(events, cancel, answer).await {
                break;
            }
            continue;
        }
        if let Command::LinkDevice {
            request_id,
            account: relinked,
            ..
        } = &command
        {
            let request_id = *request_id;
            let relink = relinked.is_some();
            if linking.is_some() {
                let busy = Event::Error {
                    request_id: Some(request_id),
                    code: ErrorCode::Busy,
                    message: "a link is already running: cancel it first".to_owned(),
                };
                if !send(events, cancel, busy).await {
                    break;
                }
                continue;
            }
            // A relink keeps the account's app database, so it needs one that opens; the
            // backend would only say its store's key isn't read.
            if let Some(account) = relinked
                && let Some(broken) = startup.broken.iter().find(|b| &b.id == account)
            {
                let why = broken
                    .problem
                    .as_ref()
                    .map(|problem| format!(" ({problem})"))
                    .unwrap_or_default();
                let refused = Event::Error {
                    request_id: Some(request_id),
                    code: ErrorCode::NotAllowed,
                    message: format!(
                        "{account} can't be linked again: its database doesn't open{why}. \
                         Link it as a new account instead"
                    ),
                };
                if !send(events, cancel, refused).await {
                    break;
                }
                continue;
            }
            // A new account's database (and so its key) comes before the link, so the
            // backend's own store is encrypted from its first write (#28).
            // A relink keeps its account's database, already open: marked as tried, so
            // it isn't opened a second time once linked.
            let mut tried_first = relinked.clone();
            let mut made = None;
            if !relink && let Some(account) = backend.link_slot().await {
                // Only an app database this link makes may go if the link fails: one
                // already there (history kept from an earlier link) never does.
                let existed = startup.has_app_db(&account);
                startup.open_linked(backend, &account, events, cancel).await;
                if !existed && startup.has_app_db(&account) {
                    made = Some(account.clone());
                }
                tried_first = Some(account);
            }
            linking = Some(Linking {
                request_id,
                tried_first,
                made,
                run: Box::pin(async move {
                    // Progress (the QR code's URL) must not wait on a slow reader, so it
                    // is queued without waiting; the queue holds EVENT_QUEUE events.
                    let mut progress = |event: Event| {
                        if events.try_send(event).is_err() {
                            tracing::warn!(
                                "dropped a progress event: the event queue is full or closed"
                            );
                        }
                    };
                    dispatch(backend, allow, command, &mut progress).await
                }),
            });
            continue;
        }
        let event = match command {
            Command::GetStartupState { request_id } => startup.progress.event(Some(request_id)),
            Command::UsePassphrase {
                request_id,
                passphrase,
            } => {
                // Only while startup waits on a key; otherwise it changes nothing.
                let waits_on_key = startup.progress.failure.is_some()
                    && startup.progress.state < StartupState::ShowCachedUi;
                let retried = waits_on_key && startup.progress.retry();
                if retried {
                    startup.passphrase = Some(passphrase);
                }
                if !send(events, cancel, startup.progress.event(Some(request_id))).await {
                    break;
                }
                if retried {
                    // Not raced against `cancel`: it watches it itself (see above).
                    startup.open_databases(backend, events, cancel).await;
                    if startup.look_for_old_key_copies().await
                        && !send(events, cancel, startup.lock_state(None)).await
                    {
                        break;
                    }
                }
                continue;
            }
            command @ (Command::GetAppLock { .. }
            | Command::EnableAppLock { .. }
            | Command::ChangeAppLock { .. }
            | Command::DisableAppLock { .. }
            | Command::LockApp { .. }
            | Command::UnlockApp { .. }) => {
                let (answer, pushed) = startup.app_lock(command).await;
                // Locked: no video plays behind the lock screen, and none stays in memory.
                if startup.is_locked()
                    && let Some(videos) = &videos
                {
                    videos.lock();
                }
                // The change goes to everyone first, then the answer.
                if let Some(pushed) = pushed
                    && !send(events, cancel, pushed).await
                {
                    break;
                }
                if !send(events, cancel, answer).await {
                    break;
                }
                continue;
            }
            Command::RetryStartup { request_id } => {
                let retried = startup.progress.retry();
                if !send(events, cancel, startup.progress.event(Some(request_id))).await {
                    break;
                }
                if retried && startup.progress.state < StartupState::ShowCachedUi {
                    // Not raced against `cancel`: it watches it itself (see above).
                    startup.open_databases(backend, events, cancel).await;
                } else if !retried && startup.progress.state >= StartupState::ShowCachedUi {
                    // Startup is past the databases: only the accounts left behind.
                    startup.retry_broken(backend, events, cancel).await;
                }
                continue;
            }
            // With a startup plan the app databases are open: search them, not the backend.
            command @ Command::Search { .. } if startup.plan.is_some() => {
                let request_id = command.request_id();
                match search_request(command) {
                    Ok(request) => {
                        match search::in_databases(&startup.databases, &request, schedule::now_ms())
                            .await
                        {
                            Ok(found) => search_results(request_id, found),
                            Err(search::SearchError::BadCursor) => invalid(
                                request_id,
                                "before is not a next from an earlier page".to_owned(),
                            ),
                            Err(search::SearchError::Db(err)) => {
                                tracing::warn!(error = %err, "search failed");
                                Event::Error {
                                    request_id: Some(request_id),
                                    code: ErrorCode::Backend,
                                    message: "could not read the app database".to_owned(),
                                }
                            }
                        }
                    }
                    Err(refused) => invalid(request_id, refused),
                }
            }
            command @ (Command::StageTelegramImport { .. }
            | Command::GetTelegramStaged { .. }
            | Command::SetTelegramMatch { .. }
            | Command::CommitTelegramImport { .. }
            | Command::SetTelegramImportMatch { .. }
            | Command::ListTelegramImports { .. }
            | Command::RemoveTelegramImport { .. }
            | Command::DiscardTelegramImport { .. }) => {
                let Some(account) = stage::account_of(&command).cloned() else {
                    continue;
                };
                let store = if startup.plan.is_some() {
                    startup
                        .databases
                        .iter()
                        .find(|(id, _)| *id == account)
                        .map(|(_, db)| StagingStore::Db(db))
                } else {
                    Some(StagingStore::Memory(&mut startup.telegram))
                };
                match store {
                    None => Event::Error {
                        request_id: Some(command.request_id()),
                        code: ErrorCode::Unavailable,
                        message: "this account's database is not open".to_owned(),
                    },
                    Some(store) => {
                        // Progress is rare (every 250 ms) and must not wait on a slow
                        // reader; chat rows must all arrive, so they go first, waiting.
                        let mut rows = Vec::new();
                        let mut progress = |event: Event| {
                            if matches!(
                                event,
                                Event::TelegramStaging { .. } | Event::TelegramCommitting { .. }
                            ) {
                                if events.try_send(event).is_err() {
                                    tracing::warn!(
                                        "dropped a progress event: the event queue is full"
                                    );
                                }
                            } else {
                                rows.push(event);
                            }
                        };
                        let answer = tokio::select! {
                            biased;
                            () = cancel.cancelled() => break,
                            answer = stage::handle(backend, store, command, &mut progress) => answer,
                        };
                        let mut open = true;
                        for row in rows {
                            if !send(events, cancel, row).await {
                                open = false;
                                break;
                            }
                        }
                        if !open {
                            break;
                        }
                        answer
                    }
                }
            }
            command @ (Command::ScheduleSend { .. }
            | Command::ListScheduled { .. }
            | Command::EditScheduled { .. }
            | Command::SendScheduledNow { .. }
            | Command::CancelScheduled { .. }) => {
                let Some(account) = schedule::account_of(&command).cloned() else {
                    continue;
                };
                let store = store_for(startup.plan.is_some(), &startup.databases, &account);
                let mut also = Vec::new();
                let answer = tokio::select! {
                    biased;
                    () = cancel.cancelled() => break,
                    answer = schedule::handle(backend, allow, &mut startup.schedules, store, command, &mut also) => answer,
                };
                for event in also {
                    if !send(events, cancel, event).await {
                        break;
                    }
                }
                answer
            }
            command => {
                // Commands send no progress: only links do, and they run above.
                let mut no_progress = |_: Event| {};
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => break,
                    event = dispatch(backend, allow, command, &mut no_progress) => event,
                }
            }
        };
        let mut event = event;
        // The backend lists every linked account; the core knows which didn't open.
        if let Event::Accounts { accounts, .. } = &mut event {
            for account in accounts {
                account.problem = startup
                    .broken
                    .iter()
                    .find(|b| b.id == account.id)
                    .and_then(|b| b.problem.clone());
            }
        }
        if !send(events, cancel, event).await {
            break;
        }
    }
}

/// A [`Command::LinkDevice`] running beside the other commands.
struct Linking<'a> {
    request_id: RequestId,
    /// The new account whose database was opened before the link (#28).
    tried_first: Option<AccountId>,
    /// The new account whose app database this link made, to remove if it fails.
    made: Option<AccountId>,
    run: std::pin::Pin<Box<dyn std::future::Future<Output = Event> + 'a>>,
}

/// A [`Command::CommitTelegramImport`] running beside the other commands.
struct Importing {
    /// Whose import.
    account: AccountId,
    /// Which one.
    batch: String,
    /// [`Command::CancelTelegramImport`] trips it; the commit stops and undoes itself.
    stop: CancellationToken,
}

/// The files opening a new account's app database makes in its slot, and nothing else:
/// what [`Startup::forget_unlinked`] may remove.
fn unlinked_files() -> [String; 6] {
    let db = crate::db::APP_DB_FILE;
    [
        db.to_owned(),
        format!("{db}-wal"),
        format!("{db}-shm"),
        format!("{db}-journal"),
        crate::storage::ACCOUNT_LOCK.to_owned(),
        crate::passphrase::WRAPPED_KEY_FILE.to_owned(),
    ]
}

/// The running link's answer; pending while there is none.
async fn poll_link(linking: &mut Option<Linking<'_>>) -> Event {
    match linking {
        Some(link) => link.run.as_mut().await,
        None => std::future::pending().await,
    }
}

/// The longest the core sleeps before looking at the wall clock again for disappearing
/// messages, so a clock change or a suspend is seen.
const EXPIRY_TICK: Duration = Duration::from_secs(60);

fn wall_clock_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

/// Deletes the disappearing messages whose time came, in every open database, and tells
/// the backend (#38). Returns when the next one goes, if any is running, and the events
/// for the UI.
async fn sweep_expired<B: Backend>(
    backend: &B,
    databases: &[(AccountId, AppDb)],
) -> (Option<u64>, Vec<Event>) {
    let mut next: Option<u64> = None;
    let mut events = Vec::new();
    for (account, db) in databases {
        let due = match db.next_expiry().await {
            Ok(due) => due,
            Err(err) => {
                tracing::warn!(%account, error = %err, "could not read disappearing timers");
                continue;
            }
        };
        let Some(due) = due else { continue };
        let now = wall_clock_ms();
        if due > now {
            next = Some(next.map_or(due, |n| n.min(due)));
            continue;
        }
        let crate::db::Expired { removed, requoted } = match db.remove_expired(now).await {
            Ok(expired) => expired,
            Err(err) => {
                tracing::warn!(%account, error = %err, "could not delete disappearing messages");
                continue;
            }
        };
        tracing::info!(%account, messages = removed.len(), "disappearing messages expired");
        backend.forget_messages(account, &removed).await;
        let mut chats: Vec<&ChatId> = Vec::new();
        for (chat, message) in &removed {
            events.push(Event::MessageRemoved {
                account: account.clone(),
                chat: chat.clone(),
                message: message.clone(),
            });
            if !chats.contains(&chat) {
                chats.push(chat);
            }
        }
        // Replies that quoted them show again, without the quoted text.
        for id in &requoted {
            if let Ok(Some(message)) = db.message(id).await {
                events.push(Event::MessageUpdated {
                    account: account.clone(),
                    message,
                });
            }
        }
        // Their rows' previews may have shown them.
        for chat in chats {
            if let Ok(Some(row)) = db.chat(chat).await {
                events.push(Event::ChatUpdated {
                    account: account.clone(),
                    chat: row,
                });
            }
        }
        if let Ok(Some(due)) = db.next_expiry().await {
            next = Some(next.map_or(due, |n| n.min(due)));
        }
    }
    (next, events)
}

/// Where `account`'s schedules are kept: its database once open; memory for backends
/// without databases (no startup plan).
fn store_for<'a>(
    has_plan: bool,
    databases: &'a [(AccountId, AppDb)],
    account: &AccountId,
) -> schedule::Store<'a> {
    if !has_plan {
        return schedule::Store::Memory;
    }
    databases
        .iter()
        .find(|(id, _)| id == account)
        .map_or(schedule::Store::NotOpen, |(_, db)| schedule::Store::Db(db))
}

/// Answers one command queued before shutdown, startup's own commands included as plain
/// answers (no retry while stopping). Returns whether the core should keep draining.
async fn answer_while_draining<B: Backend>(
    backend: &B,
    allow: &SendAllowList,
    command: Command,
    events: &mpsc::Sender<Event>,
    cancel: &CancellationToken,
) -> bool {
    tracing::debug!(kind = <&str>::from(command.kind()), request_id = %command.request_id(), "command while stopping");
    let event = match command {
        // Nothing starts while stopping: a retry or a passphrase would open databases.
        Command::RetryStartup { request_id }
        | Command::UsePassphrase { request_id, .. }
        | Command::GetAppLock { request_id }
        | Command::EnableAppLock { request_id, .. }
        | Command::ChangeAppLock { request_id, .. }
        | Command::DisableAppLock { request_id, .. }
        | Command::LockApp { request_id }
        | Command::UnlockApp { request_id, .. } => Event::Error {
            request_id: Some(request_id),
            code: ErrorCode::Unavailable,
            message: "Lunfa is stopping".to_owned(),
        },
        command => {
            let mut no_progress = |_: Event| {};
            tokio::select! {
                biased;
                () = cancel.cancelled() => return false,
                event = dispatch(backend, allow, command, &mut no_progress) => event,
            }
        }
    };
    send(events, cancel, event).await
}

/// Answers [`Command::VoiceNotePath`] and [`Command::DiscardVoiceNote`].
fn voice_command(voice: &VoiceNotes, locked: bool, command: Command) -> Event {
    let failed = |request_id, err: std::io::Error| {
        let code = if err.kind() == std::io::ErrorKind::InvalidInput {
            ErrorCode::InvalidCommand
        } else {
            ErrorCode::Backend
        };
        Event::Error {
            request_id: Some(request_id),
            code,
            message: err.to_string(),
        }
    };
    match command {
        Command::VoiceNotePath {
            request_id,
            extension,
            ..
        } => {
            if locked {
                // The lock covers what the window does too.
                return Event::Error {
                    request_id: Some(request_id),
                    code: ErrorCode::NotAllowed,
                    message: "Lunfa is locked".to_owned(),
                };
            }
            match voice.new_path(&extension) {
                Ok(path) => match path.to_str() {
                    Some(path) => Event::VoiceNotePath {
                        request_id,
                        path: path.to_owned(),
                    },
                    None => {
                        let _ = voice.discard(&path);
                        Event::Error {
                            request_id: Some(request_id),
                            code: ErrorCode::Unavailable,
                            message: "the data folder's path isn't UTF-8, so it can't \
                                      be passed to the recorder"
                                .to_owned(),
                        }
                    }
                },
                Err(err) => failed(request_id, err),
            }
        }
        Command::DiscardVoiceNote { request_id, path } => {
            match voice.discard(std::path::Path::new(&path)) {
                Ok(()) => Event::VoiceNoteDiscarded { request_id },
                Err(err) => failed(request_id, err),
            }
        }
        other => invalid(other.request_id(), "not a voice-note command".to_owned()),
    }
}

/// How many attachment loads run at once; more wait their turn, in order.
const ATTACHMENTS_AT_ONCE: usize = 4;
/// How many videos may be open at once: each is held whole in memory, up to
/// [`VIDEO_MAX_BYTES`].
const VIDEOS_AT_ONCE: usize = 3;

/// The videos being played (#237): the loopback server, and the opens still loading.
#[derive(Debug)]
struct Videos {
    server: MediaServer,
    /// Opens holding a [`VideoSlot`]: still loading, or waiting their turn.
    loading: AtomicUsize,
    /// Bumped by each lock: a video that started loading before it is not served.
    era: AtomicU64,
}

/// Room for one more open video, taken before its download starts and given back when
/// the open is answered.
#[derive(Debug)]
struct VideoSlot {
    videos: Arc<Videos>,
    /// [`Videos::era`] when the open came in.
    era: u64,
}

impl Videos {
    fn start() -> Result<Arc<Self>, String> {
        let server =
            MediaServer::start().map_err(|err| format!("the video server did not start: {err}"))?;
        Ok(Arc::new(Self {
            server,
            loading: AtomicUsize::new(0),
            era: AtomicU64::new(0),
        }))
    }

    /// A slot, unless [`VIDEOS_AT_ONCE`] are served or loading already. Only the
    /// command loop takes slots, so the check and the take don't race.
    fn reserve(self: &Arc<Self>) -> Option<VideoSlot> {
        let loading = self.loading.load(Ordering::Acquire);
        if self.server.len().saturating_add(loading) >= VIDEOS_AT_ONCE {
            return None;
        }
        self.loading.fetch_add(1, Ordering::AcqRel);
        Some(VideoSlot {
            videos: Arc::clone(self),
            era: self.era.load(Ordering::Acquire),
        })
    }

    /// The app locked: forget every video, and refuse those still loading.
    fn lock(&self) {
        self.era.fetch_add(1, Ordering::AcqRel);
        self.server.clear();
    }
}

impl VideoSlot {
    /// Serves a still-downloading video's `feed` unless the app locked since the open
    /// came in ([`Self::serve`]).
    fn serve_feed(
        self,
        feed: Arc<crate::media_server::VideoFeed>,
        content_type: &str,
    ) -> Result<String, (ErrorCode, String)> {
        self.locked_since()?;
        self.videos
            .server
            .serve_feed(feed, content_type)
            .map_err(no_randomness)
    }

    /// Refuses when the app locked since the open came in.
    fn locked_since(&self) -> Result<(), (ErrorCode, String)> {
        if self.videos.era.load(Ordering::Acquire) != self.era {
            return Err((
                ErrorCode::NotAllowed,
                "Lunfa locked while the video loaded".to_owned(),
            ));
        }
        Ok(())
    }

    /// Serves `bytes` unless the app locked since the open came in.
    fn serve(self, bytes: Arc<[u8]>, content_type: &str) -> Result<String, (ErrorCode, String)> {
        if self.videos.era.load(Ordering::Acquire) != self.era {
            return Err((
                ErrorCode::NotAllowed,
                "Lunfa locked while the video loaded".to_owned(),
            ));
        }
        // Served before the slot is given back (on drop), so the count never dips.
        self.videos
            .server
            .serve(bytes, content_type)
            .map_err(|err| {
                (
                    ErrorCode::Unavailable,
                    format!("no randomness for the video's address: {err}"),
                )
            })
    }
}

/// Pushes [`Event::VideoProgress`] for a streamed video until all of it is in, it fails
/// or it is closed: at most every [`VIDEO_PROGRESS_EVERY_MS`], and once at the end.
async fn video_progress(
    events: mpsc::Sender<Event>,
    url: String,
    feed: Arc<crate::media_server::VideoFeed>,
) {
    let size_bytes = u64::try_from(feed.total()).unwrap_or(u64::MAX);
    let mut told = None;
    loop {
        tokio::time::sleep(Duration::from_millis(crate::VIDEO_PROGRESS_EVERY_MS)).await;
        let open = feed.is_open();
        let done = feed.is_done();
        if !open && !done {
            return;
        }
        let have_bytes = u64::try_from(feed.received()).unwrap_or(u64::MAX);
        if told != Some(have_bytes) {
            told = Some(have_bytes);
            let event = Event::VideoProgress {
                url: url.clone(),
                have_bytes,
                size_bytes,
            };
            if events.send(event).await.is_err() {
                return;
            }
        }
        if done {
            return;
        }
    }
}

fn no_randomness(err: getrandom::Error) -> (ErrorCode, String) {
    (
        ErrorCode::Unavailable,
        format!("no randomness for the video's address: {err}"),
    )
}

impl Drop for VideoSlot {
    fn drop(&mut self) {
        self.videos.loading.fetch_sub(1, Ordering::AcqRel);
    }
}

/// A command that runs beside the loop: an attachment load, or a video to open with
/// its slot.
async fn beside<B: Backend>(
    backend: &B,
    allow: &SendAllowList,
    slot: Option<VideoSlot>,
    command: Command,
    events: &mpsc::Sender<Event>,
) -> Event {
    match (command, slot) {
        (
            Command::OpenVideo {
                request_id,
                account,
                chat,
                message,
                attachment,
            },
            Some(slot),
        ) => {
            let error = |code: ErrorCode, message: String| Event::Error {
                request_id: Some(request_id),
                code,
                message,
            };
            // Played while it downloads when the backend can check it piece by piece.
            match backend
                .stream_video(&account, &chat, &message, &attachment)
                .await
            {
                Ok(Some(video)) => {
                    let size_bytes = u64::try_from(video.feed.total()).unwrap_or(u64::MAX);
                    let refused = if size_bytes > VIDEO_MAX_BYTES {
                        Some(error(
                            ErrorCode::TooLarge,
                            format!("video {attachment} is over {VIDEO_MAX_BYTES} bytes"),
                        ))
                    } else if !video.content_type.starts_with("video/") {
                        Some(error(
                            ErrorCode::Unsupported,
                            format!("{attachment} is not a video"),
                        ))
                    } else {
                        None
                    };
                    if let Some(refused) = refused {
                        video.feed.cancel();
                        return refused;
                    }
                    return match slot.serve_feed(Arc::clone(&video.feed), &video.content_type) {
                        Ok(url) => {
                            tokio::task::spawn_local(video_progress(
                                events.clone(),
                                url.clone(),
                                Arc::clone(&video.feed),
                            ));
                            Event::VideoReady {
                                request_id,
                                account,
                                chat,
                                message,
                                attachment,
                                url,
                                content_type: video.content_type,
                                size_bytes,
                                streaming: true,
                            }
                        }
                        Err((code, message)) => {
                            video.feed.cancel();
                            error(code, message)
                        }
                    };
                }
                Ok(None) => {}
                Err(err) => return backend_error(request_id, err),
            }
            let bytes = match backend
                .load_video(&account, &chat, &message, &attachment)
                .await
            {
                Ok(bytes) => bytes,
                Err(err) => return backend_error(request_id, err),
            };
            let size_bytes = u64::try_from(bytes.data.len()).unwrap_or(u64::MAX);
            if size_bytes > VIDEO_MAX_BYTES {
                return error(
                    ErrorCode::TooLarge,
                    format!("video {attachment} is over {VIDEO_MAX_BYTES} bytes"),
                );
            }
            if !bytes.content_type.starts_with("video/") {
                return error(
                    ErrorCode::Unsupported,
                    format!("{attachment} is not a video"),
                );
            }
            match slot.serve(Arc::from(bytes.data), &bytes.content_type) {
                Ok(url) => Event::VideoReady {
                    request_id,
                    account,
                    chat,
                    message,
                    attachment,
                    url,
                    content_type: bytes.content_type,
                    size_bytes,
                    streaming: false,
                },
                Err((code, message)) => error(code, message),
            }
        }
        (command, _) => dispatch(backend, allow, command, &mut |_| {}).await,
    }
}

impl<S: SecretStore> Startup<S> {
    /// Whether `account`'s app database file exists. Always `false` without a plan.
    fn has_app_db(&self, account: &AccountId) -> bool {
        self.plan.as_ref().is_some_and(|plan| {
            crate::storage::account_dir(&plan.server_dir, account)
                .join(crate::db::APP_DB_FILE)
                .exists()
        })
    }

    /// Removes what [`Self::open_linked`] made for a new account before its link, once
    /// that link failed or was cancelled: the app database, its key and the slot's
    /// directory. Without this a failed link left a slot that looked like an account
    /// (#298). Only called when this link made that database (`Linking::made`): one
    /// that was there before, with whatever history it holds, is never removed. And
    /// nothing goes unless the directory holds only what opening the app database
    /// makes: a slot with a backend store, or anything else, is kept.
    async fn forget_unlinked(&mut self, account: &AccountId) {
        let Some(plan) = &self.plan else {
            return;
        };
        let dir = crate::storage::account_dir(&plan.server_dir, account);
        let ours = unlinked_files();
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
            Err(err) => {
                tracing::warn!(%account, error = %err, "could not read a failed link's slot: kept");
                return;
            }
        };
        let mut found = Vec::new();
        for entry in entries {
            let Ok(entry) = entry else {
                tracing::warn!(%account, "could not read a failed link's slot: kept");
                return;
            };
            let name = entry.file_name();
            if !ours.iter().any(|ours| name == std::ffi::OsStr::new(ours)) {
                tracing::info!(%account, "a failed link's slot holds more than its app database: kept");
                return;
            }
            found.push(entry.path());
        }
        if let Some(at) = self.databases.iter().position(|(open, _)| open == account) {
            let (_, db) = self.databases.remove(at);
            db.close().await;
        }
        // A key wrapped by the passphrase lives in the directory and goes with it.
        if !found
            .iter()
            .any(|path| path.ends_with(crate::passphrase::WRAPPED_KEY_FILE))
        {
            // This folder's own entry only (#306): never an old-style shared one, which
            // another data folder may use. No scope yet means no key was made here.
            let scope = crate::secrets::KeyringScope::read(&plan.server_dir)
                .ok()
                .flatten();
            let name =
                scope.map(|scope| crate::secrets::SecretName::app_db(plan.server, &scope, account));
            if let Some(name) = name
                && let Err(err) = plan.store.delete(&name).await
            {
                // Harmless: the next link to this slot uses the key again.
                tracing::warn!(%account, error = %err, "could not remove a failed link's key");
            }
        }
        for path in &found {
            if let Err(err) = std::fs::remove_file(path)
                && err.kind() != std::io::ErrorKind::NotFound
            {
                tracing::warn!(%account, error = %err, "could not remove a failed link's file");
            }
        }
        match std::fs::remove_dir(&dir) {
            Ok(()) => tracing::info!(%account, "removed the app database a failed link made"),
            Err(err) => {
                tracing::warn!(%account, error = %err, "could not remove a failed link's slot")
            }
        }
    }

    /// Opens a new account's app database and hands it and its store key to the backend:
    /// before the link when the backend names the slot ([`Backend::link_slot`]), so its
    /// store is encrypted from the start, and again right after (a no-op then), so
    /// history that arrives with the link (Link & Sync) has somewhere to go. A failure is
    /// pushed as an error with no request id; the account stays linked.
    async fn open_linked<B: Backend>(
        &mut self,
        backend: &B,
        account: &AccountId,
        events: &mpsc::Sender<Event>,
        cancel: &CancellationToken,
    ) {
        match self.open_later(backend, account, cancel).await {
            Ok(()) | Err(OpenError::Cancelled) => {}
            Err(err) => {
                tracing::warn!(%account, error = %err, "the new account's app database did not open");
                let event = startup_error(
                    ErrorCode::Backend,
                    format!("account {account}: the app database did not open: {err}"),
                );
                if events.try_send(event).is_err() {
                    tracing::warn!("dropped an error event: the event queue is full or closed");
                }
            }
        }
    }

    /// Tries again the accounts startup went on without ([`Startup::broken`]). Each one
    /// that still doesn't open is pushed again as an error with no request id. Its data is
    /// never made anew: [`open_app_db`] refuses a new key over an existing database.
    async fn retry_broken<B: Backend>(
        &mut self,
        backend: &B,
        events: &mpsc::Sender<Event>,
        cancel: &CancellationToken,
    ) {
        for account in std::mem::take(&mut self.broken) {
            match self.open_later(backend, &account.id, cancel).await {
                Ok(()) => {
                    tracing::info!(account = %account.id, "the account's app database opened on retry");
                    push_now(
                        events,
                        Event::AccountUpdated {
                            account: AccountSummary {
                                problem: None,
                                ..account
                            },
                        },
                    );
                }
                Err(OpenError::Cancelled) => self.broken.push(account),
                Err(err) => {
                    push_now(events, broken_account(&account.id, &err));
                    let account = AccountSummary {
                        problem: Some(problem(&err)),
                        ..account
                    };
                    push_now(
                        events,
                        Event::AccountUpdated {
                            account: account.clone(),
                        },
                    );
                    self.broken.push(account);
                }
            }
        }
    }

    /// Opens `account`'s app database outside startup's steps and hands it to the
    /// backend. `Ok` if it is open already, or there is no plan.
    async fn open_later<B: Backend>(
        &mut self,
        backend: &B,
        account: &AccountId,
        cancel: &CancellationToken,
    ) -> Result<(), OpenError> {
        let Some(plan) = &self.plan else {
            return Ok(());
        };
        if self.databases.iter().any(|(open, _)| open == account) {
            return Ok(());
        }
        // Startup steps were reported at startup; this is not a startup.
        let mut no_steps = |_| {};
        let opening = open_app_db(
            &plan.store,
            plan.server,
            &plan.server_dir,
            account,
            // Same rule as at startup: with a passphrase in use, a new account's key is
            // wrapped by it rather than stored in the keyring.
            self.passphrase.as_ref(),
            cancel,
            &mut no_steps,
        );
        let (db, store_key) = opening.await?;
        backend.attach_store_key(account, store_key);
        backend.attach_app_db(account, db.clone());
        self.databases.push((account.clone(), db));
        Ok(())
    }
}

/// Whether `err` is about one account's own data, so startup can go on without it. A
/// keyring that fails or doesn't answer, a passphrase to ask for, or a new key the
/// keyring didn't keep concern every account, and stop startup as before.
fn only_this_account(err: &OpenError) -> bool {
    match err {
        OpenError::Key(KeyError::Missing(_) | KeyError::NotAKey(_))
        | OpenError::Db(_)
        | OpenError::Storage(_)
        | OpenError::CopyKeyGone => true,
        OpenError::Passphrase(err) => !matches!(
            err,
            PassphraseError::WrongPassphrase
                | PassphraseError::BadPassphrase
                | PassphraseError::Interrupted
                | PassphraseError::Random(_)
        ),
        OpenError::Key(_)
        | OpenError::NeedsPassphrase
        | OpenError::KeyringOnly
        | OpenError::Cancelled => false,
    }
}

/// Why an account startup went on without didn't open ([`AccountSummary::problem`]):
/// short, for people, with no key or path in it.
fn problem(err: &OpenError) -> String {
    match err {
        OpenError::Key(KeyError::Missing(_)) => "its key is missing from the keyring",
        OpenError::Key(KeyError::NotAKey(_)) => "its key in the keyring is damaged",
        OpenError::Db(_) => "its database didn't open with its key",
        OpenError::Storage(_) => "its folder couldn't be read",
        OpenError::CopyKeyGone => {
            "this folder is a copy, and the original's key no longer opens it (the original \
             turned the app lock on or linked again)"
        }
        OpenError::Passphrase(_) => "its passphrase-protected key file is damaged",
        OpenError::Key(_)
        | OpenError::NeedsPassphrase
        | OpenError::KeyringOnly
        | OpenError::Cancelled => "it didn't open",
    }
    .to_owned()
}

/// The error pushed (no request id) for an account startup went on without.
fn broken_account(account: &AccountId, err: &OpenError) -> Event {
    tracing::warn!(%account, error = %err, "going on without an account whose database did not open");
    startup_error(
        ErrorCode::Backend,
        format!(
            "account {account} did not open, so Lunfa goes on without it: {err}. Its data \
             stays as it is; Retry tries it again"
        ),
    )
}

impl<S: SecretStore> Startup<S> {
    /// The open accounts, for the app lock; `None` without a plan (the fakes).
    fn lock_accounts(&self) -> Option<Accounts<'_, S>> {
        let plan = self.plan.as_ref()?;
        Some(Accounts {
            store: &plan.store,
            server: plan.server,
            server_dir: &plan.server_dir,
            ids: self.databases.iter().map(|(id, _)| id.clone()).collect(),
        })
    }

    fn lock_enabled(&self) -> bool {
        match self.lock_accounts() {
            Some(accounts) => accounts.enabled(),
            None => self.memory_lock.enabled(),
        }
    }

    /// Whether the window is locked now.
    fn is_locked(&self) -> bool {
        self.lock_enabled() && self.locked
    }

    /// Looks, with the passphrase startup was given, for older keyring entries that
    /// still hold a key while the lock is on. Returns whether that changed.
    async fn look_for_old_key_copies(&mut self) -> bool {
        let found = match (self.lock_accounts(), &self.passphrase) {
            (Some(accounts), Some(passphrase)) => accounts.has_old_key_copies(passphrase).await,
            _ => false,
        };
        let changed = found != self.old_key_copies;
        self.old_key_copies = found;
        changed
    }

    fn lock_state(&self, request_id: Option<RequestId>) -> Event {
        let enabled = self.lock_enabled();
        Event::AppLock {
            request_id,
            enabled,
            locked: enabled && self.locked,
            old_key_copies: enabled && self.old_key_copies,
        }
    }

    /// Answers an app lock command (#44). Returns the answer and, when the state
    /// changed, the same state to push to everyone.
    async fn app_lock(&mut self, command: Command) -> (Event, Option<Event>) {
        let request_id = command.request_id();
        if let Command::GetAppLock { .. } = command {
            return (self.lock_state(Some(request_id)), None);
        }
        let error = |code: ErrorCode, message: String| Event::Error {
            request_id: Some(request_id),
            code,
            message,
        };
        if self.progress.state < StartupState::ShowCachedUi {
            return (
                error(
                    ErrorCode::Unavailable,
                    "the accounts' databases are not open yet".to_owned(),
                ),
                None,
            );
        }
        let before = self.lock_state(None);
        let result = match command {
            Command::LockApp { .. } => {
                if self.lock_enabled() {
                    self.locked = true;
                    Ok(())
                } else {
                    Err(LockError::NotAllowed("the app lock is off"))
                }
            }
            Command::UnlockApp { passphrase, .. } => {
                let checked = match self.lock_accounts() {
                    Some(accounts) => accounts.check(&passphrase).await,
                    None => self.memory_lock.check(&passphrase),
                };
                checked.map(|()| self.locked = false)
            }
            Command::EnableAppLock {
                passphrase,
                remove_old_key_copies,
                ..
            } => {
                let enabled = match self.lock_accounts() {
                    Some(accounts) => accounts.enable(&passphrase, remove_old_key_copies).await,
                    None => self.memory_lock.enable(&passphrase),
                };
                self.old_key_copies = matches!(
                    enabled,
                    Err(LockError::OldKeyCopies(..) | LockError::OriginalHoldsKey(..))
                );
                if matches!(
                    enabled,
                    Ok(())
                        | Err(LockError::LeftInKeyring(..)
                            | LockError::OldKeyCopies(..)
                            | LockError::OriginalHoldsKey(..))
                ) {
                    self.passphrase = Some(passphrase);
                }
                enabled
            }
            Command::ChangeAppLock {
                old_passphrase,
                new_passphrase,
                ..
            } => {
                let changed = match self.lock_accounts() {
                    Some(accounts) => accounts.change(&old_passphrase, &new_passphrase).await,
                    None => self.memory_lock.change(&old_passphrase, &new_passphrase),
                };
                if changed.is_ok() {
                    self.passphrase = Some(new_passphrase);
                }
                changed
            }
            Command::DisableAppLock { passphrase, .. } => {
                let disabled = match self.lock_accounts() {
                    Some(accounts) => accounts.disable(&passphrase).await,
                    None => self.memory_lock.disable(&passphrase),
                };
                if disabled.is_ok() {
                    self.passphrase = None;
                    self.locked = false;
                }
                disabled
            }
            _ => Err(LockError::NotAllowed("not an app lock command")),
        };
        let after = self.lock_state(None);
        let pushed = (after != before).then(|| after.clone());
        let answer = match result {
            Ok(()) => self.lock_state(Some(request_id)),
            Err(err) => {
                tracing::warn!(error = %err, "app lock change refused or failed");
                let code = match &err {
                    LockError::NotAllowed(_) => ErrorCode::NotAllowed,
                    LockError::Passphrase(PassphraseError::WrongPassphrase) => {
                        ErrorCode::WrongPassphrase
                    }
                    LockError::Passphrase(PassphraseError::BadPassphrase) => {
                        ErrorCode::InvalidCommand
                    }
                    LockError::Keyring(_) | LockError::LeftInKeyring(..) => ErrorCode::Keyring,
                    LockError::OldKeyCopies(_) => ErrorCode::OldKeyCopies,
                    LockError::OriginalHoldsKey(_) => ErrorCode::Keyring,
                    LockError::Passphrase(_) | LockError::Partly(_) | LockError::Storage(_) => {
                        ErrorCode::Backend
                    }
                };
                error(code, err.to_string())
            }
        };
        (answer, pushed)
    }
}

fn startup_error(code: ErrorCode, message: String) -> Event {
    Event::Error {
        request_id: None,
        code,
        message,
    }
}

/// Sends an event unless the receiver is gone or shutdown was requested. Returns whether
/// the core should keep running.
async fn send(events: &mpsc::Sender<Event>, cancel: &CancellationToken, event: Event) -> bool {
    tokio::select! {
        biased;
        () = cancel.cancelled() => false,
        sent = events.send(event) => sent.is_ok(),
    }
}

/// Starts the media server the first time a video opens.
fn open_videos(videos: &mut Option<Arc<Videos>>) -> Result<Arc<Videos>, String> {
    if let Some(videos) = videos {
        return Ok(Arc::clone(videos));
    }
    let started = Videos::start()?;
    *videos = Some(Arc::clone(&started));
    Ok(started)
}

#[cfg(test)]
mod imported_tests {
    use super::*;
    use crate::fake::{DEMO_ACCOUNT, DEMO_EXAMPLE_CHAT, FakeBackend};

    /// Scheduled sends with files reach `send_read_files` without `SendFiles`'s check:
    /// a quote of an imported message must not go out from there either.
    #[test]
    fn files_quoting_an_imported_message_are_refused() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let file = OutgoingFile {
            file_name: "a.txt".to_owned(),
            content_type: "text/plain".to_owned(),
            data: b"hola".to_vec(),
            voice_note: false,
        };
        let answer = rt.block_on(send_read_files(
            &FakeBackend::demo_static(),
            &SendAllowList::default(),
            RequestId(1),
            AccountId::try_from(DEMO_ACCOUNT).unwrap(),
            ChatId::try_from(DEMO_EXAMPLE_CHAT).unwrap(),
            String::new(),
            vec![file],
            Some(MessageId::try_from("tg:_:9001:3").unwrap()),
        ));
        assert!(
            matches!(
                answer,
                Event::Error {
                    code: ErrorCode::NotAllowed,
                    ..
                }
            ),
            "{answer:?}"
        );
    }
}
