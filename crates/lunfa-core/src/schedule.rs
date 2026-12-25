//! Scheduled sends (#39; `SPEC.md`, "Scheduled and quiet sends").
//!
//! Signal's servers can't hold a message for later, so Lunfa sends it itself, while it
//! runs. The core keeps each account's schedules in memory, written through to the
//! account's app database (encrypted, like everything there) so they survive restarts.
//! Backends without an app database (the demo) keep them in memory only.
//!
//! A send due while Lunfa was closed, or that comes due more than
//! [`SCHEDULE_MISSED_AFTER_MS`] late (the laptop slept), is not sent on its own: it turns
//! [`ScheduleState::Missed`] and the UI asks: send now, edit or drop.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::api::{Command, ErrorCode, Event, SEND_FILES_MAX, TEXT_MAX_CHARS};
use crate::backend::{Backend, OutgoingFile};
use crate::chat::{ChatId, MessageId, ScheduleId};
use crate::db::{AppDb, DbError};
use crate::engine::dispatch;
use crate::guard::SendAllowList;
use crate::ids::{AccountId, RequestId};

/// The most sends one account may have scheduled at once.
pub const SCHEDULED_MAX: usize = 100;
/// How far ahead a send must be scheduled: a minute, so "now" is a plain send.
pub const SCHEDULE_MIN_AHEAD_MS: u64 = 60_000;
/// A send that comes due later than this (Lunfa was closed, or the computer slept) is
/// not sent on its own: it turns [`ScheduleState::Missed`].
pub const SCHEDULE_MISSED_AFTER_MS: u64 = 2 * 60_000;

/// Where a scheduled send stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ScheduleState {
    /// Waiting for its time.
    Waiting,
    /// Its time passed while Lunfa couldn't send it. The UI asks: send now, edit or drop.
    Missed,
    /// Sending failed. The UI offers send now, edit or drop.
    Failed {
        /// Why, for people. Never contains the text.
        error: String,
    },
}

/// One file of a scheduled send, as lists show it. Its bytes are kept apart (in the
/// account's app database) and never travel in events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduledFile {
    /// Its name, without its folder.
    pub name: String,
    /// Its MIME type.
    pub content_type: String,
    /// Its size.
    pub size_bytes: u64,
}

impl ScheduledFile {
    pub(crate) fn of(file: &OutgoingFile) -> Self {
        Self {
            name: file.file_name.clone(),
            content_type: file.content_type.clone(),
            size_bytes: u64::try_from(file.data.len()).unwrap_or(u64::MAX),
        }
    }
}

/// All of one account's scheduled files together may take at most this much.
pub const SCHEDULED_FILES_MAX_BYTES: u64 = 500 * 1024 * 1024;

/// A message waiting to be sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduledSend {
    /// Its id, for [`Command::EditScheduled`] and the others.
    pub id: ScheduleId,
    /// Where it goes.
    pub chat: ChatId,
    /// The text; with files, their caption (may be empty).
    pub text: String,
    /// Its files, if any: sent as [`Command::SendFiles`] sends them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<ScheduledFile>,
    /// The message it replies to, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote: Option<MessageId>,
    /// When to send it, in Unix milliseconds.
    pub send_at_ms: u64,
    /// Where it stands.
    #[serde(flatten)]
    pub state: ScheduleState,
}

/// Each account's schedules, as the core keeps them.
#[derive(Debug, Default)]
pub(crate) struct Scheduler {
    by_account: BTreeMap<AccountId, Vec<ScheduledSend>>,
    /// Accounts whose app database was read already.
    loaded: BTreeSet<AccountId>,
    /// For new ids within a millisecond.
    counter: u64,
    /// Files of schedules kept in memory only ([`Store::Memory`]).
    memory_files: BTreeMap<ScheduleId, Vec<OutgoingFile>>,
}

impl Scheduler {
    /// Reads `account`'s schedules from its app database, the first time only.
    pub(crate) async fn load(&mut self, account: &AccountId, db: &AppDb) -> Result<(), DbError> {
        if self.loaded.contains(account) {
            return Ok(());
        }
        let saved = db.scheduled_sends().await?;
        let list = self.by_account.entry(account.clone()).or_default();
        for send in saved {
            if !list.iter().any(|s| s.id == send.id) {
                list.push(send);
            }
        }
        list.sort_by_key(|s| s.send_at_ms);
        self.loaded.insert(account.clone());
        Ok(())
    }

    /// `account`'s schedules, soonest first.
    pub(crate) fn list(&self, account: &AccountId) -> &[ScheduledSend] {
        self.by_account.get(account).map_or(&[], Vec::as_slice)
    }

    pub(crate) fn get(&self, account: &AccountId, id: &ScheduleId) -> Option<&ScheduledSend> {
        self.list(account).iter().find(|s| &s.id == id)
    }

    /// A fresh id.
    pub(crate) fn new_id(&mut self, now_ms: u64) -> ScheduleId {
        self.counter = self.counter.wrapping_add(1);
        ScheduleId::new_unchecked(&format!("sch-{now_ms}-{}", self.counter))
    }

    /// Adds or replaces `send`, keeping the list soonest first.
    pub(crate) fn put(&mut self, account: &AccountId, send: ScheduledSend) {
        let list = self.by_account.entry(account.clone()).or_default();
        list.retain(|s| s.id != send.id);
        list.push(send);
        list.sort_by_key(|s| s.send_at_ms);
    }

    pub(crate) fn remove(&mut self, account: &AccountId, id: &ScheduleId) -> Option<ScheduledSend> {
        self.memory_files.remove(id);
        let list = self.by_account.get_mut(account)?;
        let at = list.iter().position(|s| &s.id == id)?;
        Some(list.remove(at))
    }

    /// Takes out `account`'s schedules for `chat`, returning them.
    pub(crate) fn take_chat(&mut self, account: &AccountId, chat: &ChatId) -> Vec<ScheduledSend> {
        let Some(list) = self.by_account.get_mut(account) else {
            return Vec::new();
        };
        let (gone, kept) = std::mem::take(list)
            .into_iter()
            .partition(|s| &s.chat == chat);
        *list = kept;
        gone
    }

    /// The soonest waiting send of any account.
    pub(crate) fn next_due(&self) -> Option<(AccountId, ScheduledSend)> {
        self.by_account
            .iter()
            .flat_map(|(account, list)| list.iter().map(move |s| (account, s)))
            .filter(|(_, s)| s.state == ScheduleState::Waiting)
            .min_by_key(|(_, s)| s.send_at_ms)
            .map(|(account, s)| (account.clone(), s.clone()))
    }
}

/// The longest the core sleeps before looking at the wall clock again, so a clock change
/// or a long suspend is noticed.
pub(crate) const SCHEDULE_TICK: Duration = Duration::from_secs(60);

/// Where an account's schedules are written: its app database, or nowhere (memory only,
/// for backends without databases), or nowhere yet (its database isn't open: refuse).
pub(crate) enum Store<'a> {
    Db(&'a AppDb),
    Memory,
    NotOpen,
}

impl Store<'_> {
    /// Saves a new schedule with its files, all or nothing.
    async fn add(
        &self,
        scheduler: &mut Scheduler,
        send: &ScheduledSend,
        files: Vec<OutgoingFile>,
    ) -> Result<(), String> {
        match self {
            Self::Db(db) => db
                .add_scheduled_send(send, &files)
                .await
                .map_err(|err| format!("could not save the schedule: {err}")),
            Self::Memory => {
                if !files.is_empty() {
                    scheduler.memory_files.insert(send.id.clone(), files);
                }
                Ok(())
            }
            Self::NotOpen => Err(NOT_OPEN.to_owned()),
        }
    }

    /// The files of `send`, read back to send them.
    async fn files(
        &self,
        scheduler: &Scheduler,
        send: &ScheduledSend,
    ) -> Result<Vec<OutgoingFile>, String> {
        if send.files.is_empty() {
            return Ok(Vec::new());
        }
        let files = match self {
            Self::Db(db) => db
                .scheduled_files(&send.id)
                .await
                .map_err(|err| format!("could not read the scheduled files: {err}"))?,
            Self::Memory => scheduler
                .memory_files
                .get(&send.id)
                .cloned()
                .unwrap_or_default(),
            Self::NotOpen => return Err(NOT_OPEN.to_owned()),
        };
        if files.len() == send.files.len() {
            Ok(files)
        } else {
            Err("the scheduled files are missing".to_owned())
        }
    }

    async fn save(&self, send: &ScheduledSend) -> Result<(), String> {
        match self {
            Self::Db(db) => db
                .save_scheduled_send(send)
                .await
                .map_err(|err| format!("could not save the schedule: {err}")),
            Self::Memory => Ok(()),
            Self::NotOpen => Err(NOT_OPEN.to_owned()),
        }
    }

    async fn mark_sending(&self, id: &ScheduleId) -> Result<(), String> {
        match self {
            Self::Db(db) => db
                .mark_scheduled_sending(id)
                .await
                .map_err(|err| format!("could not save the schedule before sending it: {err}")),
            Self::Memory => Ok(()),
            Self::NotOpen => Err(NOT_OPEN.to_owned()),
        }
    }

    async fn remove(&self, id: &ScheduleId) -> Result<(), String> {
        match self {
            Self::Db(db) => db
                .remove_scheduled_send(id)
                .await
                .map(|_| ())
                .map_err(|err| format!("could not remove the schedule: {err}")),
            Self::Memory => Ok(()),
            Self::NotOpen => Err(NOT_OPEN.to_owned()),
        }
    }
}

const NOT_OPEN: &str = "the account's database is not open, so schedules can't be kept";

/// The account a schedule command is about; `None` for any other command.
pub(crate) fn account_of(command: &Command) -> Option<&AccountId> {
    match command {
        Command::ScheduleSend { account, .. }
        | Command::ListScheduled { account, .. }
        | Command::EditScheduled { account, .. }
        | Command::SendScheduledNow { account, .. }
        | Command::CancelScheduled { account, .. } => Some(account),
        _ => None,
    }
}

/// Answers one of the schedule commands. `pushed` gets what goes to everyone besides
/// the answer (a send that failed now).
pub(crate) async fn handle<B: Backend>(
    backend: &B,
    allow: &SendAllowList,
    scheduler: &mut Scheduler,
    store: Store<'_>,
    command: Command,
    pushed: &mut Vec<Event>,
) -> Event {
    let request_id = command.request_id();
    let error = |code, message: String| Event::Error {
        request_id: Some(request_id),
        code,
        message,
    };
    if let Store::NotOpen = store {
        return error(ErrorCode::Unavailable, NOT_OPEN.to_owned());
    }
    match command {
        Command::ScheduleSend {
            account,
            chat,
            text,
            quote,
            send_at_ms,
            files,
            ..
        } => {
            // Refused now, not as a failed send hours later.
            if let Some(refused) = quote
                .as_ref()
                .and_then(|q| crate::engine::imported_stays(request_id, q))
            {
                return refused;
            }
            if files.len() > SEND_FILES_MAX {
                return error(
                    ErrorCode::InvalidCommand,
                    format!("schedule at most {SEND_FILES_MAX} files at once"),
                );
            }
            // With files, the text is their caption, and a caption of only spaces is none.
            let text = if !files.is_empty() && text.trim().is_empty() {
                String::new()
            } else {
                text
            };
            if let Some(refused) = check(
                backend,
                allow,
                request_id,
                &account,
                &chat,
                &text,
                !files.is_empty(),
                send_at_ms,
            )
            .await
            {
                return refused;
            }
            if scheduler.list(&account).len() >= SCHEDULED_MAX {
                return error(
                    ErrorCode::InvalidCommand,
                    format!("at most {SCHEDULED_MAX} sends can wait at once"),
                );
            }
            // Read now, not when due: the bytes are kept encrypted, and an original moved
            // or changed later changes nothing.
            let read = if files.is_empty() {
                Vec::new()
            } else {
                match tokio::task::spawn_blocking(move || crate::engine::read_files(&files)).await {
                    Ok(Ok(read)) => read,
                    Ok(Err((code, message))) => return error(code, message),
                    Err(err) => {
                        return error(
                            ErrorCode::Backend,
                            format!("reading the files stopped: {err}"),
                        );
                    }
                }
            };
            let listed: Vec<ScheduledFile> = read.iter().map(ScheduledFile::of).collect();
            let kept: u64 = scheduler
                .list(&account)
                .iter()
                .flat_map(|s| &s.files)
                .chain(&listed)
                .map(|f| f.size_bytes)
                .fold(0, u64::saturating_add);
            if kept > SCHEDULED_FILES_MAX_BYTES {
                return error(
                    ErrorCode::TooLarge,
                    format!(
                        "an account's scheduled files may take at most {} MiB together",
                        SCHEDULED_FILES_MAX_BYTES / (1024 * 1024)
                    ),
                );
            }
            let send = ScheduledSend {
                id: scheduler.new_id(now_ms()),
                chat,
                text,
                files: listed,
                quote,
                send_at_ms,
                state: ScheduleState::Waiting,
            };
            if let Err(message) = store.add(scheduler, &send, read).await {
                return error(ErrorCode::Backend, message);
            }
            tracing::info!(%account, "scheduled a send");
            scheduler.put(&account, send.clone());
            Event::Scheduled {
                request_id,
                account,
                scheduled: send,
            }
        }
        Command::ListScheduled { account, .. } => {
            if let Some(refused) = check_account(backend, request_id, &account).await {
                return refused;
            }
            Event::ScheduledSends {
                request_id,
                scheduled: scheduler.list(&account).to_vec(),
                account,
            }
        }
        Command::EditScheduled {
            account,
            id,
            text,
            send_at_ms,
            ..
        } => {
            let Some(old) = scheduler.get(&account, &id).cloned() else {
                return error(ErrorCode::NotFound, format!("no scheduled send {id}"));
            };
            let text = if !old.files.is_empty() && text.trim().is_empty() {
                String::new()
            } else {
                text
            };
            if let Some(refused) = check(
                backend,
                allow,
                request_id,
                &account,
                &old.chat,
                &text,
                !old.files.is_empty(),
                send_at_ms,
            )
            .await
            {
                return refused;
            }
            let send = ScheduledSend {
                text,
                send_at_ms,
                state: ScheduleState::Waiting,
                ..old
            };
            if let Err(message) = store.save(&send).await {
                return error(ErrorCode::Backend, message);
            }
            scheduler.put(&account, send.clone());
            Event::Scheduled {
                request_id,
                account,
                scheduled: send,
            }
        }
        Command::SendScheduledNow { account, id, .. } => {
            let Some(send) = scheduler.get(&account, &id).cloned() else {
                return error(ErrorCode::NotFound, format!("no scheduled send {id}"));
            };
            let answer = send_one(
                backend, allow, scheduler, &store, request_id, &account, &send,
            )
            .await;
            settle(scheduler, &store, &account, send, &answer, pushed).await;
            answer
        }
        Command::CancelScheduled { account, id, .. } => {
            if scheduler.get(&account, &id).is_none() {
                return error(ErrorCode::NotFound, format!("no scheduled send {id}"));
            }
            if let Err(message) = store.remove(&id).await {
                return error(ErrorCode::Backend, message);
            }
            scheduler.remove(&account, &id);
            Event::ScheduleCancelled {
                request_id,
                account,
                id,
            }
        }
        other => error(
            ErrorCode::InvalidCommand,
            format!(
                "{} is not a schedule command (a bug)",
                <&str>::from(other.kind())
            ),
        ),
    }
}

/// Sends a scheduled send that came due, or marks it missed if it is too late: the
/// events to push.
/// Drops `chat`'s schedules once the chat is gone from this device (#208): they would
/// bring it back when sent. Failures are logged; the schedule is dropped from memory
/// either way, so it never fires this run.
pub(crate) async fn drop_chat(
    scheduler: &mut Scheduler,
    store: &Store<'_>,
    account: &AccountId,
    chat: &ChatId,
) {
    let gone = scheduler.take_chat(account, chat);
    for send in &gone {
        if let Err(error) = store.remove(&send.id).await {
            tracing::warn!(%account, %error, "could not delete a removed chat's scheduled send");
        }
    }
    if !gone.is_empty() {
        tracing::info!(%account, dropped = gone.len(), "dropped a removed chat's scheduled sends");
    }
}

pub(crate) async fn fire<B: Backend>(
    backend: &B,
    allow: &SendAllowList,
    scheduler: &mut Scheduler,
    store: Store<'_>,
    account: &AccountId,
    send: ScheduledSend,
) -> Vec<Event> {
    let mut pushed = Vec::new();
    let late_by = now_ms().saturating_sub(send.send_at_ms);
    if late_by > SCHEDULE_MISSED_AFTER_MS {
        tracing::info!(%account, late_by_s = late_by / 1000, "a scheduled send was missed");
        let send = ScheduledSend {
            state: ScheduleState::Missed,
            ..send
        };
        keep(scheduler, &store, account, send, &mut pushed).await;
        return pushed;
    }
    let answer = send_one(
        backend,
        allow,
        scheduler,
        &store,
        RequestId(0),
        account,
        &send,
    )
    .await;
    let id = send.id.clone();
    settle(scheduler, &store, account, send, &answer, &mut pushed).await;
    if let Event::MessageSent { message, .. } = answer {
        tracing::info!(%account, "sent a scheduled message");
        pushed.push(Event::ScheduledSent {
            account: account.clone(),
            id,
            message,
        });
    }
    pushed
}

/// Sends `send` through the core's usual path: the same checks, the allow-list
/// included, as [`Command::SendText`], or as [`Command::SendFiles`] with its files.
async fn send_one<B: Backend>(
    backend: &B,
    allow: &SendAllowList,
    scheduler: &Scheduler,
    store: &Store<'_>,
    request_id: RequestId,
    account: &AccountId,
    send: &ScheduledSend,
) -> Event {
    // Read before anything is marked: a send whose files can't be read is not cut off.
    let files = match store.files(scheduler, send).await {
        Ok(files) => files,
        Err(message) => {
            return Event::Error {
                request_id: Some(request_id),
                code: ErrorCode::Unavailable,
                message: format!("{message}; nothing was sent"),
            };
        }
    };
    // Written first, so a send cut off by a quit or a crash is never sent twice.
    // Not `Backend`: nothing went out, so the failure must not say it may have.
    if let Err(message) = store.mark_sending(&send.id).await {
        return Event::Error {
            request_id: Some(request_id),
            code: ErrorCode::Unavailable,
            message: format!("{message}; nothing was sent"),
        };
    }
    if !files.is_empty() {
        return crate::engine::send_read_files(
            backend,
            allow,
            request_id,
            account.clone(),
            send.chat.clone(),
            send.text.clone(),
            files,
            send.quote.clone(),
        )
        .await;
    }
    let command = Command::SendText {
        request_id,
        account: account.clone(),
        chat: send.chat.clone(),
        text: send.text.clone(),
        quote: send.quote.clone(),
        mentions: Vec::new(),
    };
    dispatch(backend, allow, command, &mut |_| {}).await
}

/// After a send: gone if it went out, `failed` (and pushed) if not.
async fn settle(
    scheduler: &mut Scheduler,
    store: &Store<'_>,
    account: &AccountId,
    send: ScheduledSend,
    answer: &Event,
    pushed: &mut Vec<Event>,
) {
    match answer {
        Event::MessageSent { message, .. } => {
            if let Err(message) = store.remove(&send.id).await {
                tracing::warn!(%account, error = %message, "a sent schedule stays saved");
            }
            scheduler.remove(account, &send.id);
            // The timeline shows it as any new message: nobody asked for it right now.
            pushed.push(Event::MessageAdded {
                account: account.clone(),
                message: message.clone(),
            });
        }
        other => {
            let error = match other {
                // The backend may fail after the message reached them (the copy to our
                // own devices goes second), so a retry could send it twice.
                Event::Error {
                    code: ErrorCode::Backend,
                    message,
                    ..
                } => format!(
                    "{message} (it may have gone out: check the chat before sending it again)"
                ),
                Event::Error { message, .. } => message.clone(),
                other => format!("the send answered {}", <&str>::from(other.kind())),
            };
            tracing::warn!(%account, %error, "a scheduled send failed");
            let send = ScheduledSend {
                state: ScheduleState::Failed { error },
                ..send
            };
            keep(scheduler, store, account, send, pushed).await;
        }
    }
}

/// Keeps `send` in its new state and pushes it.
async fn keep(
    scheduler: &mut Scheduler,
    store: &Store<'_>,
    account: &AccountId,
    send: ScheduledSend,
    pushed: &mut Vec<Event>,
) {
    if let Err(message) = store.save(&send).await {
        tracing::warn!(%account, error = %message, "a schedule's new state was not saved");
    }
    scheduler.put(account, send.clone());
    pushed.push(Event::ScheduledUpdated {
        account: account.clone(),
        scheduled: send,
    });
}

async fn check_account<B: Backend>(
    backend: &B,
    request_id: RequestId,
    account: &AccountId,
) -> Option<Event> {
    match backend.accounts().await {
        Ok(accounts) if accounts.iter().any(|a| &a.id == account) => None,
        Ok(_) => Some(Event::Error {
            request_id: Some(request_id),
            code: ErrorCode::NotFound,
            message: format!("no account {account}"),
        }),
        Err(err) => Some(Event::Error {
            request_id: Some(request_id),
            code: ErrorCode::Backend,
            message: format!("could not list the accounts: {err}"),
        }),
    }
}

/// The checks a new or changed schedule passes: the account, the text (a caption,
/// which may be empty, if it has files) and the allow-list as for [`Command::SendText`],
/// and a time far enough ahead.
#[expect(
    clippy::too_many_arguments,
    reason = "one call per command; a struct would only rename them"
)]
async fn check<B: Backend>(
    backend: &B,
    allow: &SendAllowList,
    request_id: RequestId,
    account: &AccountId,
    chat: &ChatId,
    text: &str,
    has_files: bool,
    send_at_ms: u64,
) -> Option<Event> {
    let invalid = |message: String| {
        Some(Event::Error {
            request_id: Some(request_id),
            code: ErrorCode::InvalidCommand,
            message,
        })
    };
    if has_files {
        if text.chars().count() > TEXT_MAX_CHARS {
            return invalid(format!("a caption has at most {TEXT_MAX_CHARS} characters"));
        }
    } else if text.trim().is_empty() || text.chars().count() > TEXT_MAX_CHARS {
        return invalid(format!(
            "text must be 1 to {TEXT_MAX_CHARS} characters, not only spaces"
        ));
    }
    if send_at_ms < now_ms().saturating_add(SCHEDULE_MIN_AHEAD_MS) {
        return invalid(format!(
            "schedule at least {} seconds ahead; send now instead",
            SCHEDULE_MIN_AHEAD_MS / 1000
        ));
    }
    if let Some(refused) =
        crate::engine::check_allowed(backend, allow, request_id, account, chat).await
    {
        return Some(refused);
    }
    check_account(backend, request_id, account).await
}

/// Unix time now, in milliseconds.
pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn send(id: &str, at: u64, state: ScheduleState) -> ScheduledSend {
        ScheduledSend {
            id: ScheduleId::try_from(id).unwrap(),
            chat: ChatId::try_from("chat-ana").unwrap(),
            text: "feliz cumple".into(),
            files: Vec::new(),
            quote: None,
            send_at_ms: at,
            state,
        }
    }

    #[test]
    fn the_next_due_is_the_soonest_waiting_one_of_any_account() {
        let mut s = Scheduler::default();
        let a = AccountId::try_from("acc-1").unwrap();
        let b = AccountId::try_from("acc-2").unwrap();
        s.put(&a, send("x", 300, ScheduleState::Waiting));
        s.put(&b, send("y", 200, ScheduleState::Waiting));
        s.put(&a, send("z", 100, ScheduleState::Missed));
        let (account, due) = s.next_due().unwrap();
        assert_eq!((account, due.id.as_str()), (b.clone(), "y"));
        assert_eq!(s.list(&a)[0].id.as_str(), "z", "soonest first");
        s.remove(&b, &due.id).unwrap();
        assert_eq!(s.next_due().unwrap().1.id.as_str(), "x");
        assert!(s.remove(&b, &due.id).is_none());
    }

    #[test]
    fn states_go_over_the_wire_flat() {
        let failed = send(
            "x",
            1,
            ScheduleState::Failed {
                error: "offline".into(),
            },
        );
        let json = serde_json::to_value(&failed).unwrap();
        assert_eq!(json["state"], "failed");
        assert_eq!(json["error"], "offline");
        assert_eq!(
            serde_json::from_value::<ScheduledSend>(json).unwrap(),
            failed
        );
    }
}
