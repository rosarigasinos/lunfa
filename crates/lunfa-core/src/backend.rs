//! The seam between Lunfa and Signal.
//!
//! `lunfa-presage` implements [`Backend`] on presage; [`FakeBackend`](crate::FakeBackend)
//! implements it with no network, for tests and for building the UI on demo data. Only
//! `lunfa-presage` knows presage, so the core builds and tests without libsignal.

use crate::api::{AccountSummary, ConnectionState, HistoryImport};
use crate::chat::{AttachmentId, AttachmentVariant, ChatId, ChatSummary, Message, MessageId};
use crate::db::{AppDb, DbKey, RemovedImport};
use crate::ids::AccountId;
use crate::search::{SearchRequest, SearchResults};
use crate::server::Server;

/// A chat's imported history (#81), for [`Backend::add_imported`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedChat {
    /// Its row: a Signal chat's as it is, or a new Lunfa-only chat's.
    pub chat: ChatSummary,
    /// Its imported messages, oldest first.
    pub messages: Vec<Message>,
}

/// How we answer a chat ([`Backend::respond_to_chat`]), as Signal's message request
/// responses do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatResponse {
    /// Accept a message request.
    Accept,
    /// Block the person.
    Block,
    /// Unblock them.
    Unblock,
    /// Delete the chat from this device.
    Delete,
}

/// What kind of failure a [`BackendError`] is, so the core can pick the right
/// [`ErrorCode`](crate::ErrorCode).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendErrorKind {
    /// Something went wrong.
    Failed,
    /// The account, chat or message does not exist.
    NotFound,
    /// This backend cannot do that yet.
    Unsupported,
    /// The attachment is larger than
    /// [`ATTACHMENT_DATA_MAX_BYTES`](crate::chat::ATTACHMENT_DATA_MAX_BYTES).
    TooLarge,
    /// A rule refuses it, such as editing a message that is not ours or too old.
    NotAllowed,
    /// Held: the safety number with someone it would go to changed
    /// ([`crate::safety`]).
    UntrustedIdentity,
    /// A send that failed after it may have gone out: the network or the server stopped
    /// answering once the message was encrypted, so it may have reached them. The
    /// message is kept as failed; sending it again uses the same time, which their apps
    /// read as the same message, never twice.
    MaybeSent,
}

/// A failure inside the Signal backend.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct BackendError {
    /// What kind of failure.
    pub kind: BackendErrorKind,
    /// For people. Never contains secrets, phone numbers or message content.
    pub message: String,
}

impl BackendError {
    /// A plain failure with this message.
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            kind: BackendErrorKind::Failed,
            message: message.into(),
        }
    }

    /// Something that does not exist.
    #[must_use]
    pub fn not_found(message: impl Into<String>) -> Self {
        Self {
            kind: BackendErrorKind::NotFound,
            message: message.into(),
        }
    }

    /// Something this backend cannot do yet. Say what, so nobody mistakes it for a bug.
    #[must_use]
    pub fn unsupported(message: impl Into<String>) -> Self {
        Self {
            kind: BackendErrorKind::Unsupported,
            message: message.into(),
        }
    }
}

impl BackendError {
    /// Something a rule refuses. Say which rule.
    #[must_use]
    pub fn not_allowed(message: impl Into<String>) -> Self {
        Self {
            kind: BackendErrorKind::NotAllowed,
            message: message.into(),
        }
    }

    /// A send held because the safety number with someone in it changed.
    #[must_use]
    pub fn untrusted_identity(message: impl Into<String>) -> Self {
        Self {
            kind: BackendErrorKind::UntrustedIdentity,
            message: message.into(),
        }
    }

    /// A send that may have gone out ([`BackendErrorKind::MaybeSent`]).
    #[must_use]
    pub fn maybe_sent(message: impl Into<String>) -> Self {
        Self {
            kind: BackendErrorKind::MaybeSent,
            message: message.into(),
        }
    }

    /// An attachment too large to load in memory.
    #[must_use]
    pub fn too_large(message: impl Into<String>) -> Self {
        Self {
            kind: BackendErrorKind::TooLarge,
            message: message.into(),
        }
    }
}

/// An attachment's bytes, decrypted, in memory only. Never written to disk.
#[derive(Clone, PartialEq, Eq)]
pub struct AttachmentBytes {
    /// The MIME type of `data`.
    pub content_type: String,
    /// The bytes.
    pub data: Vec<u8>,
}

impl std::fmt::Debug for AttachmentBytes {
    /// The size and type, never the bytes: they are someone's photo.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AttachmentBytes")
            .field("content_type", &self.content_type)
            .field("len", &self.data.len())
            .finish()
    }
}

/// A file to send ([`Backend::send_files`]): read by the core from a path the person
/// picked, held in memory until it is uploaded.
#[derive(Clone, PartialEq, Eq)]
pub struct OutgoingFile {
    /// The file's name, without its folder.
    pub file_name: String,
    /// Its MIME type, from its name ([`crate::content_type_for`]).
    pub content_type: String,
    /// The bytes.
    pub data: Vec<u8>,
    /// A voice note: sent with Signal's voice-message flag, so it shows as a
    /// player. Only ever one file, alone, with no caption.
    pub voice_note: bool,
}

impl std::fmt::Debug for OutgoingFile {
    /// The type and size, never the name or the bytes: they are someone's file.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutgoingFile")
            .field("content_type", &self.content_type)
            .field("len", &self.data.len())
            .field("voice_note", &self.voice_note)
            .finish_non_exhaustive()
    }
}

/// A file a send waits to upload ([`Backend::hold_files`]): what is known of it before
/// it is read.
#[derive(Clone, PartialEq, Eq)]
pub struct HeldFile {
    /// The file's name, without its folder.
    pub file_name: String,
    /// Its MIME type, from its name ([`crate::content_type_for`]).
    pub content_type: String,
    /// Its size on disk.
    pub size_bytes: u64,
    /// Sent as a voice note.
    pub voice_note: bool,
}

impl std::fmt::Debug for HeldFile {
    /// The type and size, never the name: it is someone's file.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HeldFile")
            .field("content_type", &self.content_type)
            .field("size_bytes", &self.size_bytes)
            .field("voice_note", &self.voice_note)
            .finish_non_exhaustive()
    }
}

/// One page of a chat's messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessagePage {
    /// Oldest first.
    pub messages: Vec<Message>,
    /// Whether older messages exist before the first one here.
    pub has_more: bool,
}

/// A chat's messages from one message on, for [`Backend::messages_from`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewerPage {
    /// Oldest first; the first is the message asked for.
    pub messages: Vec<Message>,
    /// Whether newer messages exist after the last one here.
    pub has_newer: bool,
}

/// Something that happened without a command asking: the core pushes it as an event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Update {
    /// A message arrived or was sent from another of our devices.
    MessageAdded {
        /// Whose.
        account: AccountId,
        /// The message.
        message: Message,
    },
    /// A message changed, for example its delivery status.
    MessageUpdated {
        /// Whose.
        account: AccountId,
        /// The message as it is now.
        message: Message,
    },
    /// A message was deleted for us only, here or on another of our devices.
    MessageRemoved {
        /// Whose.
        account: AccountId,
        /// Which chat.
        chat: ChatId,
        /// Which message.
        message: MessageId,
    },
    /// Someone started or stopped typing; see [`Event::Typing`](crate::Event::Typing).
    Typing {
        /// Whose.
        account: AccountId,
        /// Which chat.
        chat: ChatId,
        /// Who, as a stable opaque id.
        person: String,
        /// Their name, if known.
        name: Option<String>,
        /// Typing now, or stopped.
        typing: bool,
    },
    /// A message's files are uploading; see
    /// [`Event::UploadProgress`](crate::Event::UploadProgress).
    UploadProgress {
        /// Whose.
        account: AccountId,
        /// Which chat.
        chat: ChatId,
        /// Which message.
        message: MessageId,
        /// Bytes handed to the network so far.
        sent_bytes: u64,
        /// Bytes to send in all.
        total_bytes: u64,
    },
    /// A chat-list row changed.
    ChatUpdated {
        /// Whose.
        account: AccountId,
        /// The row as it is now.
        chat: ChatSummary,
    },
    /// A chat left this device: deleted here or on another of our devices (#208).
    ChatRemoved {
        /// Whose.
        account: AccountId,
        /// Which chat.
        chat: ChatId,
    },
    /// A history import moved on; see [`Event::HistoryImport`](crate::Event::HistoryImport).
    HistoryImport {
        /// Whose.
        account: AccountId,
        /// Where it is now.
        progress: HistoryImport,
    },
    /// A backup import moved on; see [`Event::BackupImport`](crate::Event::BackupImport).
    BackupImport {
        /// Whose.
        account: AccountId,
        /// Where it is now.
        progress: HistoryImport,
    },
    /// Making a backup moved on; see [`Event::BackupCreate`](crate::Event::BackupCreate).
    BackupCreate {
        /// Whose.
        account: AccountId,
        /// Where it is now.
        progress: crate::backup::BackupCreation,
    },
    /// An account's summary changed, for example its owner's profile name became known.
    AccountUpdated {
        /// The account as it is now.
        account: AccountSummary,
    },
    /// An account's connection changed (dropped, reconnecting, caught up).
    ConnectionState {
        /// Whose.
        account: AccountId,
        /// The state now.
        state: ConnectionState,
    },
}

/// How far a backend has caught up with Signal since it started: the startup steps
/// `connect` and `drain_queue` (`SPEC.md`, Startup; #62).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CatchUp {
    /// Opening the connection.
    Connecting,
    /// Connected, receiving what was queued while Lunfa was closed.
    Draining,
    /// The queue is empty: what arrives now is new.
    Drained,
}

/// What [`Backend::safety_number`] answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafetyNumber {
    /// 60 digits.
    pub digits: String,
    /// The QR code's bytes, in standard base64.
    pub scannable: String,
    /// Whether it was verified on the phone.
    pub verified: crate::safety::Verified,
    /// It changed since the first key we saw.
    pub changed: bool,
}

/// What [`Backend::read_receipts`] answers (#85).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReadReceipts {
    /// The account's Signal read-receipt setting, as the phone last said; `None` until
    /// it has been heard.
    pub signal: Option<bool>,
    /// The people on the list, by their direct chat.
    pub people: Vec<ChatId>,
}

/// Why linking a production account was refused while its switch is off
/// ([`Command::SetProductionLink`](crate::Command::SetProductionLink)): the UI can match
/// it to point at the switch.
pub const PRODUCTION_LINK_OFF: &str = "linking a real Signal account is off: turn it on in Settings, after the staging test has passed";

/// Everything the core needs from a Signal implementation.
///
/// Implementations may be `!Send`: presage's store is. The core owns its backend on one
/// thread, inside a tokio `LocalSet`, and never moves it.
#[expect(
    async_fn_in_trait,
    reason = "backends are !Send on purpose (presage); the core drives them on one LocalSet thread"
)]
pub trait Backend {
    /// A short name for people, shown in the UI and in `lunfa-cli info`.
    fn name(&self) -> &'static str;

    /// The Signal servers this backend talks to, or `None` if it talks to none.
    fn server(&self) -> Option<Server>;

    /// Whether a production account may link ([`Command::SetProductionLink`]); `None`
    /// where there is no such switch. The default has none.
    ///
    /// [`Command::SetProductionLink`]: crate::Command::SetProductionLink
    fn production_link(&self) -> Option<bool> {
        None
    }

    /// Turns the production-link switch on or off, kept across runs.
    ///
    /// # Errors
    ///
    /// `not_allowed` where there is no switch (the default).
    async fn set_production_link(&self, on: bool) -> Result<(), BackendError> {
        let _ = on;
        Err(BackendError::not_allowed(
            "only release builds on Signal's production servers link real accounts",
        ))
    }

    /// Every linked account, in a stable order.
    ///
    /// # Errors
    ///
    /// Returns [`BackendError`] if the accounts cannot be read.
    async fn accounts(&self) -> Result<Vec<AccountSummary>, BackendError>;

    /// Links a new account as a secondary device. Calls `on_url` once with the
    /// `sgnl://linkdevice` URL to show as a QR code, then waits for the phone. With
    /// `history`, the URL asks the phone for its message history (Link & Sync), whose
    /// progress the backend pushes as [`Update::HistoryImport`]. The core applies the
    /// timeout and may drop the future to cancel it (then calls
    /// [`Backend::link_abandoned`]); implementations just wait.
    ///
    /// # Errors
    ///
    /// Returns [`BackendError`] if linking is refused (`not_allowed`) or fails.
    async fn link_device(
        &self,
        device_name: &str,
        history: bool,
        on_url: &mut dyn FnMut(String),
    ) -> Result<AccountSummary, BackendError>;

    /// Links `account` again after its phone unlinked it (#50), as [`Backend::link_device`]
    /// does a new one: the URL through `on_url`, then the account once the phone accepted.
    /// Only the Signal keys and registration are replaced; the account's app database
    /// stays. Cancelled or timed out, it is dropped and [`Backend::link_abandoned`] is
    /// called: the account stays unlinked, unless the phone had already linked it. The
    /// core checks first that the account is unlinked. The default answers `unsupported`.
    ///
    /// # Errors
    ///
    /// `not_allowed` when the phone is a different Signal account, or linking is refused;
    /// others when it fails.
    async fn relink_device(
        &self,
        account: &AccountId,
        device_name: &str,
        history: bool,
        on_url: &mut dyn FnMut(String),
    ) -> Result<AccountSummary, BackendError> {
        let _ = (account, device_name, history, on_url);
        Err(BackendError::unsupported(
            "linking an account again is not built for this backend",
        ))
    }

    /// A [`Backend::link_device`] was cancelled or timed out and its future dropped:
    /// remove whatever it began (a half-made store), so no account is left behind.
    /// If the phone had already linked the account, it is kept and returned instead,
    /// and the core reports it as linked. The default does nothing and returns `None`.
    async fn link_abandoned(&self) -> Option<AccountSummary> {
        None
    }

    /// An account's chats, most recent activity first.
    ///
    /// # Errors
    ///
    /// [`BackendErrorKind::NotFound`] for an unknown account; others on failure.
    async fn chats(&self, account: &AccountId) -> Result<Vec<ChatSummary>, BackendError>;

    /// Up to `limit` messages of a chat, oldest first: the newest ones, or those just
    /// before `before`. The core has already checked `limit` (1 to
    /// [`LOAD_MESSAGES_MAX`](crate::LOAD_MESSAGES_MAX)).
    ///
    /// # Errors
    ///
    /// [`BackendErrorKind::NotFound`] for an unknown account, chat or `before` message.
    async fn messages(
        &self,
        account: &AccountId,
        chat: &ChatId,
        before: Option<&MessageId>,
        limit: u32,
    ) -> Result<MessagePage, BackendError>;

    /// Up to `limit` messages of a chat, oldest first, starting with `from` itself and
    /// going newer. The core builds `LoadMessages`' `after` and `around` windows from this
    /// and [`Backend::messages`]. The core has already checked `limit`. The default
    /// answers `unsupported`.
    ///
    /// # Errors
    ///
    /// [`BackendErrorKind::NotFound`] for an unknown account, chat or `from` message.
    async fn messages_from(
        &self,
        account: &AccountId,
        chat: &ChatId,
        from: &MessageId,
        limit: u32,
    ) -> Result<NewerPage, BackendError> {
        let _ = (account, chat, from, limit);
        Err(BackendError::unsupported(
            "this backend can't load messages newer than a given one yet",
        ))
    }

    /// Sends a text message and returns it as stored. Later progress (delivered, read,
    /// failed) comes through [`Backend::next_update`]. The core has already checked the
    /// text.
    ///
    /// # Errors
    ///
    /// [`BackendErrorKind::NotFound`] for an unknown account or chat; others on failure.
    async fn send_text(
        &self,
        account: &AccountId,
        chat: &ChatId,
        text: &str,
    ) -> Result<Message, BackendError>;

    /// Sends a text message that replies to `quote`, a message in the same chat, and
    /// returns it as stored, with [`MessageExtras::quote`](crate::MessageExtras::quote)
    /// filled. Otherwise as [`Backend::send_text`]. The default answers `unsupported`.
    ///
    /// # Errors
    ///
    /// [`BackendErrorKind::NotFound`] for an unknown account, chat or quoted message;
    /// others on failure.
    async fn send_reply(
        &self,
        account: &AccountId,
        chat: &ChatId,
        text: &str,
        quote: &MessageId,
    ) -> Result<Message, BackendError> {
        let _ = (account, chat, text, quote);
        Err(BackendError::unsupported(
            "this backend can't send replies yet",
        ))
    }

    /// Scheduled sends to start with, for a backend without app databases, where the core
    /// would otherwise read them (#39): the demo's. The default has none.
    fn demo_scheduled(&self) -> Vec<(AccountId, crate::schedule::ScheduledSend)> {
        Vec::new()
    }

    /// Sends `files` as one message with `text` as its caption (maybe empty), replying to
    /// `quote` if given. Answers at once with the message as stored, status `sending`;
    /// the upload runs after, and [`Update::MessageUpdated`] brings `sent` or `failed`.
    /// The core has already read and checked the files, the caption and the send
    /// allow-list. The default answers `unsupported`.
    ///
    /// # Errors
    ///
    /// [`BackendErrorKind::NotFound`] for an unknown account, chat or quoted message;
    /// others on failure.
    async fn send_files(
        &self,
        account: &AccountId,
        chat: &ChatId,
        text: &str,
        files: Vec<OutgoingFile>,
        quote: Option<&MessageId>,
    ) -> Result<Message, BackendError> {
        let _ = (account, chat, text, files, quote);
        Err(BackendError::unsupported(
            "Sending files isn't available here yet.",
        ))
    }

    /// Sends one photo or video as view-once media (#38), as [`Backend::send_files`] sends
    /// files: the returned message reads `view_once` and `viewed` (we can't open our own)
    /// and has no attachments. The core has already checked that it is one photo or
    /// video. The default answers `unsupported`.
    ///
    /// # Errors
    ///
    /// As [`Backend::send_files`].
    async fn send_view_once(
        &self,
        account: &AccountId,
        chat: &ChatId,
        file: OutgoingFile,
        quote: Option<&MessageId>,
    ) -> Result<Message, BackendError> {
        let _ = (account, chat, file, quote);
        Err(BackendError::unsupported(
            "this backend can't send view-once media yet",
        ))
    }

    /// Sets our reaction to a message to `emoji`, replacing any we had, or with `remove`
    /// takes it off, and returns the message as it is now. The backend also pushes the
    /// message as [`Update::MessageUpdated`]. The core has already checked the emoji and
    /// the send allow-list. The default answers `unsupported`.
    ///
    /// # Errors
    ///
    /// [`BackendErrorKind::NotFound`] for an unknown account, chat or message;
    /// [`BackendErrorKind::NotAllowed`] for a message that can't take reactions (a
    /// deleted one, a group change); others on failure.
    async fn react(
        &self,
        account: &AccountId,
        chat: &ChatId,
        message: &MessageId,
        emoji: &str,
        remove: bool,
    ) -> Result<Message, BackendError> {
        let _ = (account, chat, message, emoji, remove);
        Err(BackendError::unsupported(
            "this backend can't send reactions yet",
        ))
    }

    /// Deletes a message: for everyone (one of ours, within
    /// [`DELETE_WINDOW_MS`](crate::DELETE_WINDOW_MS), then pushed as
    /// [`Update::MessageUpdated`] with `deleted`), or only for us (pushed as
    /// [`Update::MessageRemoved`]). A chat whose newest message changed also gets
    /// [`Update::ChatUpdated`]. The core has already checked the send allow-list for a
    /// delete for everyone. The default answers `unsupported`.
    ///
    /// # Errors
    ///
    /// [`BackendErrorKind::NotFound`] for an unknown account, chat or message;
    /// [`BackendErrorKind::NotAllowed`] for a delete for everyone that Signal doesn't
    /// allow; others on failure.
    async fn delete_message(
        &self,
        account: &AccountId,
        chat: &ChatId,
        message: &MessageId,
        for_everyone: bool,
    ) -> Result<(), BackendError> {
        let _ = (account, chat, message, for_everyone);
        Err(BackendError::unsupported(
            "this backend can't delete messages yet",
        ))
    }

    /// Searches messages without app databases (#42). A running core with databases
    /// searches them itself and never calls this; the demo backend answers from memory.
    ///
    /// # Errors
    ///
    /// [`BackendErrorKind::Unsupported`] by default.
    async fn search(&self, request: &SearchRequest) -> Result<SearchResults, BackendError> {
        let _ = request;
        Err(BackendError::unsupported(
            "search needs the app databases, which this run hasn't opened",
        ))
    }

    /// Adds a Telegram import's chats and messages (#81), for a backend without app
    /// databases (the demo). A running core with databases saves imports itself and
    /// never calls this.
    ///
    /// # Errors
    ///
    /// [`BackendErrorKind::Unsupported`] by default.
    async fn add_imported(
        &self,
        account: &AccountId,
        batch: &str,
        chats: Vec<ImportedChat>,
    ) -> Result<(), BackendError> {
        let _ = (account, batch, chats);
        Err(BackendError::unsupported(
            "saving an import needs the app databases, which this run hasn't opened",
        ))
    }

    /// Removes what [`Backend::add_imported`] added for `batch`.
    ///
    /// # Errors
    ///
    /// [`BackendErrorKind::Unsupported`] by default.
    async fn remove_imported(
        &self,
        account: &AccountId,
        batch: &str,
    ) -> Result<RemovedImport, BackendError> {
        let _ = (account, batch);
        Err(BackendError::unsupported(
            "removing an import needs the app databases, which this run hasn't opened",
        ))
    }

    /// The phone numbers of the account's contacts, by their direct chat, to match a
    /// Telegram import's chats (#81). Never logged or sent anywhere. The default has
    /// none, so matching falls back to names.
    ///
    /// # Errors
    ///
    /// [`BackendErrorKind::NotFound`] for an unknown account; others on failure.
    async fn contact_phones(
        &self,
        account: &AccountId,
    ) -> Result<Vec<(ChatId, String)>, BackendError> {
        let _ = account;
        Ok(Vec::new())
    }

    /// Says whether we are typing in `chat`; the backend throttles repeats
    /// ([`TYPING_REFRESH_MS`](crate::TYPING_REFRESH_MS)) and honours the account's typing
    /// indicator setting. The core has already checked the send allow-list. The default
    /// sends nothing.
    ///
    /// # Errors
    ///
    /// [`BackendErrorKind::NotFound`] for an unknown account or chat; others on failure.
    async fn set_typing(
        &self,
        account: &AccountId,
        chat: &ChatId,
        typing: bool,
    ) -> Result<(), BackendError> {
        let _ = (account, chat, typing);
        Ok(())
    }

    /// A group's members but us, by name (#255). The default answers `unsupported`.
    ///
    /// # Errors
    ///
    /// [`BackendErrorKind::NotFound`] for an unknown account or chat;
    /// [`BackendErrorKind::NotAllowed`] for a chat that isn't a group.
    async fn group_members(
        &self,
        account: &AccountId,
        chat: &ChatId,
    ) -> Result<Vec<crate::chat::GroupMember>, BackendError> {
        let _ = (account, chat);
        Err(BackendError::unsupported(
            "this backend can't list group members yet",
        ))
    }

    /// The account's contacts, by name, for starting a chat ([`Command::ListContacts`](crate::Command::ListContacts)
    /// without its filter, which the core applies). No phone numbers, no network. The
    /// default answers `unsupported`.
    ///
    /// # Errors
    ///
    /// [`BackendErrorKind::NotFound`] for an unknown account; others on failure.
    async fn contacts(
        &self,
        account: &AccountId,
    ) -> Result<Vec<crate::chat::Contact>, BackendError> {
        let _ = account;
        Err(BackendError::unsupported(
            "this backend can't list contacts yet",
        ))
    }

    /// Opens the one-to-one chat with `recipient` ([`Command::OpenDirectChat`](crate::Command::OpenDirectChat)): its row,
    /// made (accepted, with nothing in it) if missing, an existing one left as it is
    /// (a message request too), then pushed as
    /// [`Update::ChatUpdated`]. Sends nothing. The default answers `unsupported`.
    ///
    /// # Errors
    ///
    /// [`BackendErrorKind::NotFound`] for an unknown account or someone who isn't a
    /// contact; [`BackendErrorKind::NotAllowed`] for a chat that isn't a one-to-one one.
    async fn open_direct_chat(
        &self,
        account: &AccountId,
        recipient: &ChatId,
    ) -> Result<ChatSummary, BackendError> {
        let _ = (account, recipient);
        Err(BackendError::unsupported(
            "this backend can't start chats yet",
        ))
    }

    /// A text was asked for and waits its turn behind the account's other sends: keep it
    /// now, `sending`, so it shows in its chat if the chat is opened again and survives a
    /// quit or a crash before its turn; its send then goes at the time kept. The core has
    /// checked it as for sending. The default keeps nothing: the send keeps it when it
    /// goes.
    async fn hold_text(
        &self,
        account: &AccountId,
        chat: &ChatId,
        text: &str,
        quote: Option<&MessageId>,
        mentions: &[crate::OutgoingMention],
    ) {
        let _ = (account, chat, text, quote, mentions);
    }

    /// As [`Backend::hold_text`], for files with `text` as their caption: kept now,
    /// `sending`, with what is known of `files` before they are read, so the message shows
    /// if its chat is opened again; after a quit or crash before its turn it shows failed
    /// with its caption, and the person picks the files again. Never for view-once media.
    /// The default keeps nothing.
    async fn hold_files(
        &self,
        account: &AccountId,
        chat: &ChatId,
        text: &str,
        files: &[HeldFile],
        quote: Option<&MessageId>,
    ) {
        let _ = (account, chat, text, files, quote);
    }

    /// A files send kept by [`Backend::hold_files`] was refused before it reached
    /// [`Backend::send_files`] (a file can't be read any more, say): show it failed. The
    /// default does nothing.
    async fn unhold_files(
        &self,
        account: &AccountId,
        chat: &ChatId,
        text: &str,
        quote: Option<&MessageId>,
    ) {
        let _ = (account, chat, text, quote);
    }

    /// Sends a text with @mentions (#255), replying to `quote` if given. The core has
    /// checked the ranges ([`check_mentions`](crate::chat::check_mentions)) and the send
    /// allow-list. The default answers `unsupported`.
    ///
    /// # Errors
    ///
    /// As [`Backend::send_text`]; [`BackendErrorKind::NotFound`] for a mentioned person
    /// the backend doesn't know.
    async fn send_with_mentions(
        &self,
        account: &AccountId,
        chat: &ChatId,
        text: &str,
        quote: Option<&MessageId>,
        mentions: &[crate::chat::OutgoingMention],
    ) -> Result<Message, BackendError> {
        let _ = (account, chat, text, quote, mentions);
        Err(BackendError::unsupported(
            "this backend can't send mentions yet",
        ))
    }

    /// Sends our group message `message` again to the members it missed (#255), and
    /// returns it with its [`group_delivery`](crate::MessageExtras::group_delivery) as it
    /// is now (also pushed as [`Update::MessageUpdated`]). Same message and time, so it
    /// shows once for everyone. Also one of our texts whose send failed, whole, at its
    /// own time ([`BackendErrorKind::MaybeSent`]). The core has checked the send
    /// allow-list. The default answers `unsupported`.
    ///
    /// # Errors
    ///
    /// [`BackendErrorKind::NotFound`] for an unknown account, chat or message;
    /// [`BackendErrorKind::NotAllowed`] when nobody is missing (someone else's message,
    /// one sent from the phone, or one that reached everyone), and for a message deleted
    /// for everyone; others on failure.
    async fn retry_send(
        &self,
        account: &AccountId,
        chat: &ChatId,
        message: &MessageId,
    ) -> Result<Message, BackendError> {
        let _ = (account, chat, message);
        Err(BackendError::unsupported(
            "this backend can't retry group sends yet",
        ))
    }

    /// Replaces the text of one of our sent messages and returns the message as it is
    /// now. The core has already checked the text and the send allow-list; the backend
    /// checks the rest ([`EDIT_WINDOW_MS`](crate::EDIT_WINDOW_MS), ours, sent). The
    /// default answers `unsupported`.
    ///
    /// # Errors
    ///
    /// [`BackendErrorKind::NotFound`] for an unknown account, chat or message;
    /// [`BackendErrorKind::NotAllowed`] for a message that can't be edited; others on
    /// failure.
    async fn edit_text(
        &self,
        account: &AccountId,
        chat: &ChatId,
        message: &MessageId,
        text: &str,
    ) -> Result<Message, BackendError> {
        let _ = (account, chat, message, text);
        Err(BackendError::unsupported(
            "this backend can't edit messages yet",
        ))
    }

    /// Edits one of our texts with @mentions in it (#255), as
    /// [`Backend::edit_text`]. The core has checked the ranges. The default answers
    /// `unsupported`.
    ///
    /// # Errors
    ///
    /// As [`Backend::edit_text`]; [`BackendErrorKind::NotAllowed`] for a mention of
    /// someone not in the group.
    async fn edit_with_mentions(
        &self,
        account: &AccountId,
        chat: &ChatId,
        message: &MessageId,
        text: &str,
        mentions: &[crate::chat::OutgoingMention],
    ) -> Result<Message, BackendError> {
        let _ = (account, chat, message, text, mentions);
        Err(BackendError::unsupported(
            "this backend can't edit messages with mentions yet",
        ))
    }

    /// Keeps `text` as the chat's unsent draft on this device, or clears it with `None`.
    /// Rows of the chat carry it from then on ([`ChatSummary::draft`]). The core has
    /// already checked the length. The default answers `unsupported`.
    ///
    /// # Errors
    ///
    /// [`BackendErrorKind::NotFound`] for an unknown account or chat; others on failure.
    async fn set_draft(
        &self,
        account: &AccountId,
        chat: &ChatId,
        text: Option<&str>,
    ) -> Result<(), BackendError> {
        let _ = (account, chat, text);
        Err(BackendError::unsupported(
            "this backend can't keep drafts yet",
        ))
    }

    /// Keeps where the chat's timeline was left on this device (a message and an offset
    /// the UI owns, kept as given), or clears it with `None`. Rows of the chat carry it from then on
    /// ([`ChatSummary::scroll_anchor`]). The message is not checked: one deleted since
    /// is the UI's to skip. The default answers `unsupported`.
    ///
    /// # Errors
    ///
    /// [`BackendErrorKind::NotFound`] for an unknown account or chat; others on failure.
    async fn set_scroll_anchor(
        &self,
        account: &AccountId,
        chat: &ChatId,
        anchor: Option<(&MessageId, i32)>,
    ) -> Result<(), BackendError> {
        let _ = (account, chat, anchor);
        Err(BackendError::unsupported(
            "this backend can't keep scroll positions yet",
        ))
    }

    /// Marks a chat's messages as read up to and including `up_to`, then pushes the
    /// chat's new row (its unread count) through [`Backend::next_update`]. A Signal
    /// backend also tells our other devices, and sends read receipts if the account's
    /// Signal setting allows them.
    ///
    /// # Errors
    ///
    /// [`BackendErrorKind::NotFound`] for an unknown account, chat or message.
    async fn mark_read(
        &self,
        account: &AccountId,
        chat: &ChatId,
        up_to: &MessageId,
    ) -> Result<(), BackendError>;

    /// An attachment's bytes, in memory: a thumbnail (images only, at most
    /// [`THUMBNAIL_MAX_PX`](crate::chat::THUMBNAIL_MAX_PX) on its longest side) or the
    /// whole file. Fetches them first if they are not on this device, pushing the
    /// attachment's state changes as [`Update::MessageUpdated`]. Must never write the
    /// decrypted bytes to disk. The default answers `unsupported`.
    ///
    /// # Errors
    ///
    /// [`BackendErrorKind::NotFound`] for an unknown account, chat, message or attachment;
    /// [`BackendErrorKind::Unsupported`] for a thumbnail of a non-image;
    /// [`BackendErrorKind::TooLarge`] above
    /// [`ATTACHMENT_DATA_MAX_BYTES`](crate::chat::ATTACHMENT_DATA_MAX_BYTES), preferably
    /// before fetching; others when the fetch fails.
    async fn load_attachment(
        &self,
        account: &AccountId,
        chat: &ChatId,
        message: &MessageId,
        attachment: &AttachmentId,
        variant: AttachmentVariant,
    ) -> Result<AttachmentBytes, BackendError> {
        let _ = (account, chat, message, attachment, variant);
        Err(BackendError::unsupported(format!(
            "the {} backend cannot load attachments yet",
            self.name()
        )))
    }

    /// A video that plays while it downloads (#238), for
    /// [`Command::OpenVideo`](crate::Command::OpenVideo): its type and a
    /// [`VideoFeed`](crate::media_server::VideoFeed) the backend fills, in order, with
    /// bytes it has already checked. `None` when it can't stream this one (no piece-by-piece
    /// check, already kept, …): the core then asks [`Backend::load_video`]. The same
    /// rules as that: never write the decrypted bytes to disk, and refuse what it refuses.
    /// A piece that fails its check fails the feed: no unchecked byte may reach it. The
    /// default streams nothing.
    ///
    /// # Errors
    ///
    /// As [`Backend::load_video`].
    async fn stream_video(
        &self,
        account: &AccountId,
        chat: &ChatId,
        message: &MessageId,
        attachment: &AttachmentId,
    ) -> Result<Option<StreamedVideo>, BackendError> {
        let _ = (account, chat, message, attachment);
        Ok(None)
    }

    /// A video attachment's whole bytes, for [`Command::OpenVideo`](crate::Command::OpenVideo):
    /// as [`Backend::load_attachment`] with [`AttachmentVariant::Full`], but up to
    /// [`VIDEO_MAX_BYTES`](crate::chat::VIDEO_MAX_BYTES), and only for a `video/*`
    /// attachment. Must never write the decrypted bytes to disk. The default answers
    /// `unsupported`.
    ///
    /// # Errors
    ///
    /// As [`Backend::load_attachment`]; [`BackendErrorKind::Unsupported`] for a
    /// non-video.
    async fn load_video(
        &self,
        account: &AccountId,
        chat: &ChatId,
        message: &MessageId,
        attachment: &AttachmentId,
    ) -> Result<AttachmentBytes, BackendError> {
        let _ = (account, chat, message, attachment);
        Err(BackendError::unsupported(format!(
            "the {} backend cannot play videos yet",
            self.name()
        )))
    }

    /// Opens someone's view-once media once (#38): its bytes, fetched first if need be.
    /// On success the backend forgets them and the attachment's pointer, marks the
    /// message viewed (pushed as [`Update::MessageUpdated`] with no attachments) and tells
    /// our other devices. A failed fetch, or media over
    /// [`ATTACHMENT_DATA_MAX_BYTES`](crate::chat::ATTACHMENT_DATA_MAX_BYTES)
    /// (`too_large`), leaves it unopened: refuse it before marking anything, as the
    /// core can't give the bytes back. The default answers `unsupported`.
    ///
    /// # Errors
    ///
    /// `not_found` for no such message, one already viewed or one of ours;
    /// `not_allowed` for one that isn't view-once; otherwise as
    /// [`Backend::load_attachment`].
    async fn open_view_once(
        &self,
        account: &AccountId,
        chat: &ChatId,
        message: &MessageId,
    ) -> Result<AttachmentBytes, BackendError> {
        let _ = (account, chat, message);
        Err(BackendError::unsupported(format!(
            "the {} backend cannot open view-once media yet",
            self.name()
        )))
    }

    /// Starts importing the newest Signal on-device backup in `folder` into `account`'s
    /// history (#45), once it is found and `key` opens it, and returns which backup.
    /// The import runs on in the background and pushes [`Update::BackupImport`]:
    /// `importing`, then one end state. One import per account at a time.
    ///
    /// # Errors
    ///
    /// `not_found` for an unknown account or a folder with no backup in it;
    /// `not_allowed` when `key` doesn't open it (the wrong key, or another account's
    /// backup) or an import is already running; others when the folder can't be read.
    /// The default is unsupported.
    async fn import_backup(
        &self,
        account: &AccountId,
        folder: &std::path::Path,
        key: &crate::backup::RecoveryKey,
        media: crate::backup::BackupMedia,
    ) -> Result<crate::backup::BackupFound, BackendError> {
        let _ = (account, folder, key, media);
        Err(BackendError::unsupported(format!(
            "the {} backend cannot import backups yet",
            self.name()
        )))
    }

    /// Counts the photos and files of the newest backup in `folder`, and their size
    /// ([`crate::Command::InspectBackup`]), without opening it.
    ///
    /// # Errors
    ///
    /// `not_found` when there is no backup in `folder`; others when it can't be read.
    /// The default is unsupported.
    async fn inspect_backup(
        &self,
        folder: &std::path::Path,
    ) -> Result<crate::backup::BackupInspected, BackendError> {
        let _ = folder;
        Err(BackendError::unsupported(format!(
            "the {} backend cannot read backups yet",
            self.name()
        )))
    }

    /// Stops the account's backup import ([`Backend::import_backup`]), keeping what it
    /// saved; pushes nothing more for it. Answers whether one was running. The default
    /// has none to stop.
    ///
    /// # Errors
    ///
    /// `not_found` for an unknown account.
    async fn cancel_backup_import(&self, account: &AccountId) -> Result<bool, BackendError> {
        let _ = account;
        Ok(false)
    }

    /// Starts making a Signal on-device backup of `account`'s history in `folder`
    /// ([`crate::Command::CreateBackup`]), in the background, pushing
    /// [`Update::BackupCreate`] until one end state. One per account at a time.
    ///
    /// # Errors
    ///
    /// `not_found` for an unknown account; `not_allowed` when one is already being made.
    /// The default is unsupported.
    async fn create_backup(
        &self,
        account: &AccountId,
        folder: &std::path::Path,
    ) -> Result<(), BackendError> {
        let _ = (account, folder);
        Err(BackendError::unsupported(format!(
            "the {} backend cannot make backups yet",
            self.name()
        )))
    }

    /// Where the backend is in catching up: at once when it differs from `seen` (always
    /// for `None`), otherwise when it next changes. A backend with no account to connect
    /// answers [`CatchUp::Drained`]. The core asks until it gets `Drained`, then never
    /// again, so a reconnect later need not be reported here.
    ///
    /// **Must be cancellation safe,** like [`Backend::next_update`]. The default is a
    /// backend with no network: drained from the start.
    ///
    /// # Errors
    ///
    /// [`BackendError`] when it cannot catch up without help (the device was unlinked,
    /// the account does not load). Startup stops at its current step with this reason,
    /// until the user retries.
    async fn catch_up(&self, seen: Option<CatchUp>) -> Result<CatchUp, BackendError> {
        let _ = seen;
        Ok(CatchUp::Drained)
    }

    /// An account's connection to Signal right now. Every change must also come out of
    /// [`Backend::next_update`] as [`Update::ConnectionState`], so the UI never has to
    /// poll.
    ///
    /// # Errors
    ///
    /// [`BackendErrorKind::NotFound`] for an unknown account. The default answers
    /// [`BackendErrorKind::Unsupported`], for test backends that have no connection.
    async fn connection_state(&self, account: &AccountId) -> Result<ConnectionState, BackendError> {
        let _ = account;
        Err(BackendError::unsupported(format!(
            "the {} backend does not report its connection",
            self.name()
        )))
    }

    /// Tells the receive loops of `account` (or all) to reconnect now
    /// ([`Command::Reconnect`](crate::Command::Reconnect)). Never waits for the
    /// connection. The default does nothing, for backends with no connection.
    ///
    /// # Errors
    ///
    /// [`BackendErrorKind::NotFound`] for an unknown account.
    async fn reconnect(&self, account: Option<&AccountId>) -> Result<(), BackendError> {
        let _ = account;
        Ok(())
    }

    /// Waits for the next thing that happened on its own (a message arrived, a status
    /// changed). The core pushes each one to the UI as an event.
    ///
    /// **Must be cancellation safe:** the core drops this future whenever a command
    /// arrives and calls it again afterwards, so no update may be lost by dropping it.
    /// The default never returns: a backend with nothing to push.
    async fn next_update(&self) -> Update {
        std::future::pending().await
    }

    /// Why nothing may be sent to `chat` now, if so: it is a message request not yet
    /// accepted, or blocked (#208). The core asks before every send, reply, edit,
    /// reaction, delete for everyone and schedule, and answers `not_allowed` with this.
    /// The default is `None`: a backend with no requests.
    async fn closed_to_sends(&self, account: &AccountId, chat: &ChatId) -> Option<&'static str> {
        let _ = (account, chat);
        None
    }

    /// Sets `chat`'s disappearing-message timer (#38), `None` for off, and tells the
    /// chat. Pushes [`crate::Event::MessageAdded`] with the
    /// [`crate::MessageKind::TimerChange`] notice and [`crate::Event::ChatUpdated`]
    /// before returning. The core has checked the value and that the chat takes sends.
    ///
    /// # Errors
    ///
    /// [`BackendError`] `not_found` for an unknown chat; `not_allowed` when a group
    /// refuses the change; `unsupported` by default.
    async fn set_chat_timer(
        &self,
        account: &AccountId,
        chat: &ChatId,
        seconds: Option<u32>,
    ) -> Result<(), BackendError> {
        let _ = (account, chat, seconds);
        Err(BackendError::unsupported(
            "chat timers are not built for this backend",
        ))
    }

    /// An account's read-receipt list (#85) and its Signal read-receipt setting. The
    /// default answers `unsupported`.
    ///
    /// # Errors
    ///
    /// [`BackendError`] `not_found` for an unknown account; others on failure.
    async fn read_receipts(&self, account: &AccountId) -> Result<ReadReceipts, BackendError> {
        let _ = account;
        Err(BackendError::unsupported(
            "read-receipt lists are not built for this backend",
        ))
    }

    /// Puts `chat`'s person on the account's read-receipt list (#85), or takes them
    /// off. From then on, with Signal's setting off, what we read of theirs in Lunfa
    /// gets a read receipt, and their read receipts become ticks. The default answers
    /// `unsupported`.
    ///
    /// # Errors
    ///
    /// [`BackendError`] `not_found` for an unknown account or chat; `not_allowed` for a
    /// group or Note to Self.
    async fn set_read_receipts(
        &self,
        account: &AccountId,
        chat: &ChatId,
        on: bool,
    ) -> Result<(), BackendError> {
        let _ = (account, chat, on);
        Err(BackendError::unsupported(
            "read-receipt lists are not built for this backend",
        ))
    }

    /// Answers a chat (#208): accept a message request, block or unblock its person, or
    /// delete it from this device. Pushes what changed ([`crate::Event::ChatUpdated`],
    /// or [`crate::Event::ChatRemoved`] for a delete) before returning.
    ///
    /// # Errors
    ///
    /// [`BackendError`] `not_found` for an unknown chat; `not_allowed` when a group
    /// refuses the change; `unsupported` by default.
    async fn respond_to_chat(
        &self,
        account: &AccountId,
        chat: &ChatId,
        response: ChatResponse,
    ) -> Result<(), BackendError> {
        let _ = (account, chat, response);
        Err(BackendError::unsupported(
            "message requests are not built for this backend",
        ))
    }

    /// The safety number with the person in direct chat `chat`.
    ///
    /// # Errors
    ///
    /// [`BackendError`] `not_found` while no key is known for them; `not_allowed` for a
    /// group or Note to Self; `unsupported` by default.
    async fn safety_number(
        &self,
        account: &AccountId,
        chat: &ChatId,
    ) -> Result<SafetyNumber, BackendError> {
        let _ = (account, chat);
        Err(BackendError::unsupported(
            "safety numbers are not built for this backend",
        ))
    }

    /// Accepts the change to the safety number with the person in direct chat `chat`
    /// ([`crate::safety::IdentityRecord::accept`]).
    ///
    /// # Errors
    ///
    /// As [`Backend::safety_number`].
    async fn accept_safety_number(
        &self,
        account: &AccountId,
        chat: &ChatId,
    ) -> Result<(), BackendError> {
        let _ = (account, chat);
        Err(BackendError::unsupported(
            "safety numbers are not built for this backend",
        ))
    }

    /// Who in `chat` has a changed safety number that holds sends there now.
    ///
    /// # Errors
    ///
    /// [`BackendError`] `not_found` for an unknown chat; `unsupported` by default.
    async fn held_people(
        &self,
        account: &AccountId,
        chat: &ChatId,
    ) -> Result<Vec<crate::safety::HeldPerson>, BackendError> {
        let _ = (account, chat);
        Err(BackendError::unsupported(
            "safety numbers are not built for this backend",
        ))
    }

    /// The account id the next [`Backend::link_device`] will use, if the backend knows
    /// it ahead. The core then opens that account's app database first and hands over
    /// its store key ([`Backend::attach_store_key`]), so whatever the backend keeps for
    /// the account is encrypted from the moment of linking. A link that fails or is
    /// cancelled has that database, its key and the slot's directory removed again. The default is `None`: the database
    /// is opened after the link only.
    async fn link_slot(&self) -> Option<AccountId> {
        None
    }

    /// Hands the backend `account`'s open app database, once the core has opened it: at
    /// startup, and right after linking. The core still owns it and closes it at
    /// shutdown; a clone shares the same connection. The default ignores it: a backend
    /// that keeps nothing on disk.
    fn attach_app_db(&self, account: &AccountId, db: AppDb) {
        let _ = (account, db);
    }

    /// Hands the backend the key for `account`'s own encrypted store (presage's, derived
    /// from the app database key: [`crate::db::DbKey::presage_store_key`]), just before
    /// [`Backend::attach_app_db`]. Until then the backend can't open that store. The
    /// default ignores it: a backend that keeps nothing on disk.
    fn attach_store_key(&self, account: &AccountId, key: DbKey) {
        let _ = (account, key);
    }

    /// The backend's own `lunfa-cli --diagnose` checks, about what it keeps on disk for
    /// each account. Like every check, they change nothing: no database is opened and no
    /// key is needed. The default has none: a backend that keeps nothing on disk.
    fn diagnose(&self) -> Vec<crate::diagnose::Check> {
        Vec::new()
    }

    /// Forgets messages whose disappearing timer ran out (#38): the core has deleted them
    /// from the app database already, and the backend drops any copy of its own (its
    /// store, cached attachment bytes). Best effort; failures are logged. The default
    /// does nothing: a backend that keeps no copies.
    async fn forget_messages(&self, account: &AccountId, messages: &[(ChatId, MessageId)]) {
        let _ = (account, messages);
    }

    /// Stops the backend's own tasks and closes its databases, waiting for them. The
    /// core calls it once, when it stops, before it closes the app databases; nothing is
    /// called after it. A pool left to close by itself is closed on sqlx's worker
    /// threads, and if the process exits meanwhile, SQLCipher's close races the exit
    /// cleanup and the app crashes on quit. The default does nothing: a backend that
    /// keeps nothing open.
    async fn close(&self) {}
}

/// A video that is still downloading ([`Backend::stream_video`]).
#[derive(Debug, Clone)]
pub struct StreamedVideo {
    /// Its MIME type.
    pub content_type: String,
    /// Its checked bytes, as they arrive; its size is known up front.
    pub feed: std::sync::Arc<crate::media_server::VideoFeed>,
}
