//! The receive loop: keeps a connection to Signal open, turns what arrives into
//! [`Update`]s, and reconnects with backoff when the connection drops.
//!
//! Followed from faro's `receive` (`crates/faro-presage/src/backend.rs`, rev 80662a2,
//! its D63 "Reconnects"): presage's stream ends when the connection does, so the loop
//! opens a new one after 1 s, doubling to 60 s while it keeps failing. An authorisation
//! failure means this device was unlinked: the loop pushes `unlinked` and stops (#50).
//!
//! The loop reports its connection as [`Update::ConnectionState`] (#63): `connecting`
//! before each attempt, `catching_up` once connected, `connected` when presage says the
//! queue is empty, and `offline` when the connection ends or fails.
//!
//! Read syncs from our other devices (the phone read a chat) move Lunfa's read marks
//! forward and push the chat's new row.
//!
//! Mutes set on the phone are read from the Storage Service once the queue is drained,
//! and again whenever the phone says it changed ([`mutes`](crate::mutes)).
//!
//! Logs carry counts and ids only, never text or phone numbers.

use std::time::Duration;

use crate::store_file::StoreFile;
use std::collections::BTreeMap;

use futures::StreamExt as _;
use lunfa_core::{AccountId, ChatId, ConnectionState, MessageStatus, Update};
use presage::libsignal_service::content::{Content, ContentBody};
use presage::libsignal_service::prelude::ServiceError;
use presage::libsignal_service::protocol::{Aci, ServiceId};
use presage::model::messages::Received;
use presage::proto::SyncMessage;
use presage::store::{ContentsStore as _, Thread};
use presage_store_sqlite::SqliteStore;
use tokio::sync::{mpsc, watch};

use crate::convert::{self, Chat, Text};
use crate::typing::Typists;
use crate::{Handle, history, mirror};

/// Backoff between reconnection attempts: doubles from the first to the last.
pub(crate) const BACKOFF: (Duration, Duration) = (Duration::from_secs(1), Duration::from_secs(60));

/// Receives until `updates` closes or the device is unlinked.
///
/// `drained` is `true` while connected and caught up with the messages queued while
/// Lunfa was away: presage advises sending only then, so sessions and keys are current.
/// `state` holds the connection state the loop last pushed.
pub(crate) async fn run(
    live: Handle,
    account: AccountId,
    updates: mpsc::Sender<Update>,
    drained: watch::Sender<bool>,
    state: watch::Sender<ConnectionState>,
) {
    let me = live.me;
    let mut backoff = BACKOFF.0;
    let typists = Typists::default();
    let mut group_calls = GroupCalls::default();
    let report = Reporter {
        account: &account,
        updates: &updates,
        state: &state,
    };
    loop {
        drained.send_replace(false);
        if !report.set(ConnectionState::Connecting).await {
            return;
        }
        let attempted_at = std::time::Instant::now();
        let mut connection = live.manager.clone();
        match Box::pin(connection.receive_messages()).await {
            Ok(stream) => {
                tracing::info!(%account, "connected to Signal");
                backoff = BACKOFF.0;
                if !report.set(ConnectionState::CatchingUp).await {
                    return;
                }
                let mut stream = Box::pin(stream);
                let mut texts = 0_u64;
                let mut mutes_read = false;
                let fresh_until = tokio::time::Instant::now() + crate::wake::KEEP_FRESH;
                // Asked to reconnect while the connection was younger than KEEP_FRESH:
                // done once it isn't, however many rings came. Dropped instead, a
                // network that died just after a connect went unnoticed until the
                // keepalive, about a minute.
                let mut rung = false;
                loop {
                    let received = tokio::select! {
                        received = stream.next() => received,
                        woken = crate::wake::woken(&live.bell) => {
                            // A socket from before a sleep is likely dead: keepalives
                            // would take up to a minute to say so.
                            if woken == crate::wake::Woken::Asked
                                && tokio::time::Instant::now() < fresh_until
                            {
                                rung = true;
                                continue;
                            }
                            tracing::info!(%account, ?woken, "reconnecting now");
                            break;
                        }
                        () = tokio::time::sleep_until(fresh_until), if rung => {
                            tracing::info!(%account, "reconnecting now, as asked earlier");
                            break;
                        }
                    };
                    let Some(received) = received else { break };
                    match received {
                        Received::QueueEmpty => {
                            tracing::info!(%account, texts, "caught up with queued messages");
                            if !mutes_read {
                                mutes_read = true;
                                read_mutes(&live, &account, &updates);
                                crate::groups::refresh_all(&live, &account, &updates);
                            }
                            drained.send_replace(true);
                            if !report.set(ConnectionState::Connected).await {
                                return;
                            }
                        }
                        // presage takes the queue again from that message, after a wait
                        // that grows while the store keeps failing. Shown to the person
                        // later (a "can't save messages" state).
                        Received::StoreFailed => {
                            tracing::warn!(%account, "a message could not be saved; it will come again");
                        }
                        Received::DecryptionError(sender) => {
                            tracing::warn!(%account, "a message could not be decrypted");
                            crate::delivery_issue::note(&live, &account, sender).await;
                        }
                        Received::Content(content) => {
                            if content.metadata.sender != ServiceId::from(me)
                                && crate::requests::blocked(&live, content.metadata.sender).await
                            {
                                drop_blocked(&live, &content, me).await;
                                continue;
                            }
                            // presage saved the sender's key as it decrypted: a changed
                            // one gets its notice before the message.
                            crate::identity::received(&live, &account, &content).await;
                            if let Some(key) = crate::media_key::from_sync(&content, me) {
                                crate::media_key::save(&live, &key).await;
                            }
                            if crate::mutes::storage_changed(&content, me) {
                                read_mutes(&live, &account, &updates);
                            }
                            // Before the offer's row is handed over is fine: the mirror
                            // only remembers a ringing call, and its end comes later.
                            if let Some(signal) = convert::call_signal(&content, me) {
                                hand_over(&live, mirror::Side::Call(signal));
                            }
                            if let Some(synced) = convert::group_call_synced(&content, me) {
                                hand_over(&live, mirror::Side::GroupCallSynced(synced));
                            }
                            if let Some(typing) = convert::typing(&content, me) {
                                typing_changed(&live, &account, &updates, &typists, typing).await;
                                continue;
                            }
                            // A group changed: who may send there, or its timer, may have too.
                            if let Some(key) = convert::changed_group(&content, me) {
                                crate::groups::refresh_one(&live, &account, &updates, key);
                            }
                            let delivered = match convert::text(&content, me) {
                                // Someone else joining a call that has its row already.
                                Some(text) if !group_calls.first(&live, &text).await => true,
                                Some(text) => {
                                    texts += 1;
                                    // A message ends its sender's typing.
                                    if let (Some(chat), Some(person)) =
                                        (text.chat.id(), Chat::Direct(text.author).id())
                                    {
                                        typists.stopped(
                                            &account,
                                            &updates,
                                            chat,
                                            person.as_str().to_owned(),
                                        );
                                    }
                                    let text = crate::view_once::opened_before_arrival(
                                        &live, &account, text,
                                    )
                                    .await;
                                    hand_over(&live, mirror::Side::Text(text.clone()));
                                    push_text(&live, &account, &updates, text).await
                                }
                                None => match convert::change(&content, me) {
                                    Some(change) => {
                                        hand_over(&live, mirror::Side::Change(change));
                                        true
                                    }
                                    None => apply_other(&live, &account, &updates, &content).await,
                                },
                            };
                            if !delivered {
                                return;
                            }
                        }
                    }
                }
                typists.all_stopped(&account, &updates);
                tracing::info!(%account, "disconnected from Signal; reconnecting");
            }
            Err(presage::Error::ServiceError(ServiceError::Unauthorized)) => {
                tracing::error!(
                    %account,
                    "Signal refused this device: it was unlinked. Link again to receive."
                );
                drained.send_replace(false);
                report.set(ConnectionState::Unlinked).await;
                return;
            }
            Err(error) => {
                // presage's websocket error doesn't chain to what it wraps: start there.
                let cause = match &error {
                    presage::Error::ServiceError(ServiceError::WsError(ws)) => {
                        root_cause(ws.as_ref())
                    }
                    other => root_cause(other),
                };
                tracing::warn!(%account, %error, %cause, retry_in_s = backoff.as_secs(), "connecting to Signal failed");
            }
        }
        drained.send_replace(false);
        if !report.set(ConnectionState::Offline).await {
            return;
        }
        if updates.is_closed() {
            return;
        }
        let mut retry_at = tokio::time::Instant::now() + backoff;
        let mut rung = false;
        loop {
            tokio::select! {
                () = tokio::time::sleep_until(retry_at) => {
                    // Brought forward by a ring, the attempt keeps the backoff.
                    if !rung {
                        backoff = next_backoff(backoff);
                    }
                    break;
                }
                woken = crate::wake::woken(&live.bell) => {
                    // Too soon after the last attempt (None): tried once KEEP_FRESH
                    // has passed. A ring that doesn't bring the try forward (the
                    // backoff ends first) changes nothing, and the backoff doubles.
                    let Some(reset) = retry_on_wake(woken, attempted_at.elapsed()) else {
                        let now = tokio::time::Instant::now();
                        if let Some(wait) =
                            ring_retry_in(attempted_at.elapsed(), retry_at.saturating_duration_since(now))
                        {
                            retry_at = now + wait;
                            rung = true;
                        }
                        continue;
                    };
                    tracing::info!(%account, ?woken, "reconnecting now");
                    if reset {
                        backoff = BACKOFF.0;
                    }
                    break;
                }
            }
        }
    }
}

/// Whether a receive loop waiting out its backoff tries again now when woken, and if so
/// whether the backoff starts over: `Some(reset)`, or `None` to keep waiting.
///
/// A resume is a new situation (the network may be back): try now and start over. A
/// ring ([`lunfa_core::Command::Reconnect`], wired to network changes) tries now only
/// if the last attempt was at least [`crate::wake::KEEP_FRESH`] ago (otherwise once it
/// is: the loop holds the ring, it doesn't drop it), and keeps the backoff: a flapping Wi-Fi or a VPN toggling every few seconds must not become a
/// connect attempt every second (Signal's rate limits).
pub(crate) fn retry_on_wake(woken: crate::wake::Woken, since_attempt: Duration) -> Option<bool> {
    match woken {
        crate::wake::Woken::Resumed => Some(true),
        crate::wake::Woken::Asked => (since_attempt >= crate::wake::KEEP_FRESH).then_some(false),
    }
}

/// When a ring that came too soon after the last attempt (`since_attempt` ago) has the
/// loop try again: once that attempt is [`crate::wake::KEEP_FRESH`] old, if that's sooner
/// than the backoff's `retry_in`, or `None` to leave the backoff alone. Like
/// [`retry_on_wake`], so rings make at most one attempt per KEEP_FRESH, held or not.
pub(crate) fn ring_retry_in(since_attempt: Duration, retry_in: Duration) -> Option<Duration> {
    let wait = crate::wake::KEEP_FRESH.saturating_sub(since_attempt);
    (wait < retry_in).then_some(wait)
}

/// Pushes connection changes to the core and keeps the latest for
/// [`lunfa_core::Backend::connection_state`].
struct Reporter<'a> {
    account: &'a AccountId,
    updates: &'a mpsc::Sender<Update>,
    state: &'a watch::Sender<ConnectionState>,
}

impl Reporter<'_> {
    /// Records `next` and pushes it if it changed. `false` once nobody listens.
    async fn set(&self, next: ConnectionState) -> bool {
        if !self.state.send_if_modified(|current| {
            let changed = *current != next;
            *current = next;
            changed
        }) {
            return !self.updates.is_closed();
        }
        tracing::debug!(account = %self.account, state = next.as_str(), "connection");
        self.updates
            .send(Update::ConnectionState {
                account: self.account.clone(),
                state: next,
            })
            .await
            .is_ok()
    }
}

/// Reads the Storage Service's mutes beside the loop: it takes a few requests, and
/// messages keep arriving meanwhile.
fn read_mutes(live: &Handle, account: &AccountId, updates: &mpsc::Sender<Update>) {
    tokio::task::spawn_local(crate::mutes::sync(
        live.clone(),
        account.clone(),
        updates.clone(),
    ));
}

/// Drops a message from someone blocked, as Signal does: never shown, and its copy in
/// presage's store goes too, or the next start's backfill would bring it in.
async fn drop_blocked(live: &Handle, content: &Content, me: Aci) {
    tracing::debug!("dropped a message from someone blocked");
    let (Some(text), Some(time)) = (convert::text(content, me), convert::store_time(content))
    else {
        return;
    };
    let thread = text.chat.thread(me);
    if live
        .store()
        .clone()
        .delete_message(&thread, time)
        .await
        .is_err()
    {
        tracing::warn!("could not delete a blocked person's message from the store");
    }
}

/// Gives the mirror what an update can't carry. Never waits: when the mirror is behind
/// (or not running, with no app database), the item is dropped and logged.
fn hand_over(live: &Handle, item: mirror::Side) {
    match live.side.try_send(item) {
        Ok(()) => {}
        // No app database for this account (it didn't open): nothing to keep in step.
        Err(_) if live.app_db.borrow().is_none() => {
            tracing::debug!("no app database mirror; a change was not kept");
        }
        Err(_) => {
            tracing::warn!(
                "the app database mirror is behind; a change was dropped (texts come back \
                 with the next start's copy, reactions, edits and deletes don't)"
            );
        }
    }
}

/// Why a connection failed, from the bottom of `error`'s chain: "Connection refused",
/// a DNS failure, a timeout. presage's own text often stops at "reqwest error". A
/// cause that names a URL, a password, a login or an authorization header is skipped,
/// since a URL can carry the login.
pub(crate) fn root_cause(error: &(dyn std::error::Error + 'static)) -> String {
    let mut cause = None;
    let mut next = error.source();
    while let Some(err) = next {
        let text = err.to_string();
        let lower = text.to_ascii_lowercase();
        let secret = ["://", "password", "login=", "authorization"]
            .iter()
            .any(|word| lower.contains(word));
        if !secret && !text.is_empty() {
            cause = Some(text);
        }
        next = err.source();
    }
    cause.unwrap_or_else(|| "not given".to_owned())
}

pub(crate) fn next_backoff(current: Duration) -> Duration {
    current.saturating_mul(2).min(BACKOFF.1)
}

/// Someone started or stopped typing: tracked in `typists`, pushed with their name. Only
/// shown when the account's typing indicators are on, as in Signal.
async fn typing_changed(
    live: &Handle,
    account: &AccountId,
    updates: &mpsc::Sender<Update>,
    typists: &Typists,
    typing: convert::Typing,
) {
    if !live.manager.settings().typing_indicators {
        return;
    }
    let Some(person) = Chat::Direct(typing.person).id() else {
        return;
    };
    let person_id = person.as_str().to_owned();
    if typing.started {
        let name = history::Names::default()
            .of(live.store(), &typing.person)
            .await;
        typists.started(account, updates, typing.chat, person_id, Some(name));
    } else {
        typists.stopped(account, updates, typing.chat, person_id);
    }
}

/// What is neither a text nor a change: receipts for our messages (read ones only if
/// the account's read receipts are on, or the sender is on its list, #85), deletes for
/// us from
/// our other devices, and read syncs. Returns false only if the core is gone.
async fn apply_other(
    live: &Handle,
    account: &AccountId,
    updates: &mpsc::Sender<Update>,
    content: &Content,
) -> bool {
    if let Some((status, from, ids)) = convert::receipt(content, live.me) {
        // As in Signal: with read receipts off, we don't see anyone else's either, but
        // for the people we send them to (#85). Unlike sending, this doesn't wait for
        // the phone's settings (presage's default is on): it never did, and showing a
        // tick early tells no one anything.
        if status != MessageStatus::Read
            || live.manager.settings().read_receipts
            || crate::receipts::listed(live, content.metadata.sender).await
        {
            hand_over(live, mirror::Side::Receipt(status, from, ids));
        }
        return true;
    }
    if let Some(opened) = crate::view_once::opened_elsewhere(content, live.me) {
        hand_over(live, mirror::Side::ViewedElsewhere(opened));
        return true;
    }
    let removed = convert::deleted_for_me(content, live.me);
    let chats = convert::chats_deleted_for_me(content, live.me);
    if !removed.is_empty() || !chats.is_empty() {
        if !removed.is_empty() {
            hand_over(live, mirror::Side::RemovedForMe(removed));
        }
        if !chats.is_empty() {
            hand_over(live, mirror::Side::ChatsRemovedForMe(chats));
        }
        return true;
    }
    if let Some(news) = crate::requests::news(content, live.me) {
        return crate::requests::apply(live, account, updates, news).await;
    }
    apply_read_sync(live, account, updates, content).await
}

/// If `content` is a read sync from one of our devices, moves the read marks of the
/// chats it covers and pushes their rows. `false` once nobody listens.
///
/// A read sync names a message by sender and time, not by chat: the message is looked
/// up in the direct chat with its sender, then in the groups. A message not stored yet
/// is skipped (Signal Desktop keeps such syncs until the message comes; not yet here).
async fn apply_read_sync(
    live: &Handle,
    account: &AccountId,
    updates: &mpsc::Sender<Update>,
    content: &Content,
) -> bool {
    let read = read_entries(content, live.me);
    if read.is_empty() {
        return true;
    }
    let mut groups = None;
    // The newest message read in each chat.
    let mut newest: BTreeMap<ChatId, (Chat, u64)> = BTreeMap::new();
    for &(sender, time) in &read {
        let found = chat_of_message(
            live.store(),
            &live.store_path,
            live.me,
            &mut groups,
            sender,
            time,
        )
        .await;
        let Some(chat) = found else {
            continue;
        };
        let Some(id) = chat.id() else { continue };
        let slot = newest.entry(id).or_insert((chat, time));
        slot.1 = slot.1.max(time);
    }
    tracing::debug!(%account, entries = read.len(), chats = newest.len(), "read sync");
    for (id, (chat, time)) in newest {
        let row = match live.marks.raise(&id, time).await {
            Ok(_) => live.row(&chat).await,
            Err(error) => Err(error),
        };
        match row {
            Ok(Some(row)) => {
                let update = Update::ChatUpdated {
                    account: account.clone(),
                    chat: row,
                };
                if updates.send(update).await.is_err() {
                    return false;
                }
            }
            Ok(None) => {}
            Err(error) => tracing::warn!(%account, %error, "could not apply a read sync"),
        }
    }
    true
}

/// The (sender, time) of each message a read sync from one of our devices covers;
/// empty for anything else.
fn read_entries(content: &Content, me: Aci) -> Vec<(Aci, u64)> {
    let ContentBody::SynchronizeMessage(SyncMessage { read, .. }) = &content.body else {
        return Vec::new();
    };
    if content.metadata.sender != ServiceId::Aci(me) {
        return Vec::new();
    }
    read.iter()
        .filter_map(|entry| Some((entry.parse_sender_aci()?, entry.timestamp?)))
        .collect()
}

/// The chat holding the text `sender` sent at `time`, if it is stored. `groups` caches
/// the group threads for one read sync.
async fn chat_of_message(
    store: &SqliteStore,
    store_path: &StoreFile,
    me: Aci,
    groups: &mut Option<Vec<Thread>>,
    sender: Aci,
    time: u64,
) -> Option<Chat> {
    let from = |content: Option<Content>| {
        content
            .and_then(|content| convert::text(&content, me))
            .is_some_and(|text| text.author == ServiceId::Aci(sender))
    };
    let direct = Thread::Contact(sender.into());
    if from(store.message(&direct, time).await.ok().flatten()) {
        return Some(convert::chat_of_thread(&direct, me));
    }
    if groups.is_none() {
        let threads = history::threads(store_path).await.unwrap_or_default();
        *groups = Some(
            threads
                .into_iter()
                .filter(|thread| matches!(thread, Thread::Group(_)))
                .collect(),
        );
    }
    for thread in groups.iter().flatten() {
        if from(store.message(thread, time).await.ok().flatten()) {
            return Some(convert::chat_of_thread(thread, me));
        }
    }
    None
}

/// Pushes the message and its chat row. `false` once nobody listens.
/// The group calls this run has shown, so each makes one row however many people join
/// it (#32). The app database keeps the rest ([`AppDb::claim_group_call`]): the mirror
/// claims a call's row after this hands it over, so an update arriving meanwhile is
/// caught here.
///
/// [`AppDb::claim_group_call`]: lunfa_core::db::AppDb::claim_group_call
#[derive(Debug, Default)]
struct GroupCalls(std::collections::HashSet<(ChatId, String)>);

impl GroupCalls {
    /// Calls remembered before the oldest are forgotten (the database has them).
    const CAP: usize = 256;

    /// Whether `text` should be shown: true for anything but a group call that already
    /// has its row (another message).
    async fn first(&mut self, live: &Handle, text: &Text) -> bool {
        let (Some(era), Some(chat), Some(id)) = (&text.group_call, text.chat.id(), text.id())
        else {
            return true;
        };
        let key = (chat, era.clone());
        if self.0.contains(&key) {
            return false;
        }
        let db = live.app_db.borrow().clone();
        if let Some(db) = db {
            match db.group_call(&key.0, era).await {
                Ok(Some(row)) if row != id => return false,
                Ok(_) => {}
                Err(error) => tracing::warn!(%error, "could not read a group call's row"),
            }
        }
        if self.0.len() >= Self::CAP {
            self.0.clear();
        }
        self.0.insert(key);
        true
    }
}

async fn push_text(
    live: &Handle,
    account: &AccountId,
    updates: &mpsc::Sender<Update>,
    text: Text,
) -> bool {
    let store = live.store();
    let unread = match live.unread(&text.chat).await {
        Ok(count) => count,
        Err(error) => {
            tracing::warn!(%account, %error, "could not count unread messages");
            0
        }
    };
    let mut chat = history::chat_row(store, &text.chat, &text, unread).await;
    if let Some(row) = &mut chat {
        live.fill_local(row).await;
        // presage's store has the timer this message set; the mirror may not yet (#38).
        if let (Chat::Direct(person), Some(db)) = (text.chat, live.app_db.borrow().clone()) {
            row.expire_timer_s = crate::timers::reconcile(store, &db, person).await;
        }
    }
    let message = history::message(store, &mut history::Names::default(), live.me, text).await;
    let (Some(message), Some(chat)) = (message, chat) else {
        return true;
    };
    tracing::debug!(%account, chat = %chat.id, id = %message.id, "message received");
    let account = account.clone();
    updates
        .send(Update::MessageAdded {
            account: account.clone(),
            message,
        })
        .await
        .is_ok()
        && updates
            .send(Update::ChatUpdated { account, chat })
            .await
            .is_ok()
}

#[cfg(test)]
mod tests {
    #[derive(Debug, thiserror::Error)]
    #[error("{0}")]
    struct Wrapped(
        String,
        #[source] Option<Box<dyn std::error::Error + 'static>>,
    );

    #[test]
    fn the_root_cause_is_named_and_urls_are_left_out() {
        let refused =
            std::io::Error::new(std::io::ErrorKind::ConnectionRefused, "Connection refused");
        let url = Wrapped(
            "error sending request for url (https://example.invalid/?login=x)".into(),
            Some(Box::new(refused)),
        );
        let top = Wrapped("Websocket error: reqwest error".into(), Some(Box::new(url)));
        assert_eq!(super::root_cause(&top), "Connection refused");
        let header = Wrapped("bad header Authorization: Basic eA==".into(), None);
        let hidden = Wrapped("reqwest error".into(), Some(Box::new(header)));
        assert_eq!(super::root_cause(&hidden), "not given");
        let bare = Wrapped("Websocket error: reqwest error".into(), None);
        assert_eq!(super::root_cause(&bare), "not given");
    }

    use super::*;

    use presage::proto::{DataMessage, GroupContextV2, SyncMessage, sync_message};

    use crate::PresageBackend;
    use crate::convert::tests::{ME, THEM, aci, content, data};

    fn read_sync(from: Aci, read: &[(Aci, u64)]) -> Content {
        let read = read
            .iter()
            .map(|(sender, time)| sync_message::Read {
                sender_aci: Some(sender.service_id_string()),
                sender_aci_binary: None,
                timestamp: Some(*time),
            })
            .collect();
        content(
            from,
            ContentBody::SynchronizeMessage(SyncMessage {
                read,
                ..Default::default()
            }),
        )
    }

    #[test]
    fn read_syncs_count_only_from_our_own_devices() {
        let (me, them) = (aci(ME), aci(THEM));
        let entries = [(them, 10), (them, 20)];
        assert_eq!(read_entries(&read_sync(me, &entries), me), entries);
        assert!(read_entries(&read_sync(them, &entries), me).is_empty());
        let text = content(them, ContentBody::DataMessage(data("hola", 5)));
        assert!(read_entries(&text, me).is_empty());
    }

    #[test]
    fn a_read_message_is_found_in_its_direct_chat_or_its_group() {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("presage.sqlite");
                let store = PresageBackend::open_store(&path).await.unwrap();
                let (me, them) = (aci(ME), aci(THEM));
                let key = [7_u8; 32];
                let in_group = DataMessage {
                    group_v2: Some(GroupContextV2 {
                        master_key: Some(key.to_vec()),
                        revision: Some(1),
                        ..Default::default()
                    }),
                    ..data("grupo", 20)
                };
                let direct = Thread::Contact(them.into());
                store
                    .save_message(
                        &direct,
                        content(them, ContentBody::DataMessage(data("hola", 10))),
                    )
                    .await
                    .unwrap();
                store
                    .save_message(
                        &Thread::Group(key),
                        content(them, ContentBody::DataMessage(in_group)),
                    )
                    .await
                    .unwrap();

                let mut groups = None;
                let mut find = async |sender, time| {
                    chat_of_message(
                        &store,
                        &StoreFile::plain(path.clone()),
                        me,
                        &mut groups,
                        sender,
                        time,
                    )
                    .await
                };
                assert_eq!(find(them, 10).await, Some(Chat::Direct(them.into())));
                assert_eq!(find(them, 20).await, Some(Chat::Group(key)));
                assert_eq!(find(them, 30).await, None, "not stored");
                assert_eq!(find(me, 10).await, None, "someone else's message");
                presage::store::Store::close(&store).await.unwrap();
            });
    }

    #[test]
    fn connection_changes_are_pushed_once_and_stop_when_nobody_listens() {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(async {
                let account = AccountId::try_from("1").unwrap();
                let (updates, mut rx) = mpsc::channel(8);
                let (state, seen) = watch::channel(ConnectionState::Offline);
                let report = Reporter {
                    account: &account,
                    updates: &updates,
                    state: &state,
                };
                for next in [
                    ConnectionState::Connecting,
                    ConnectionState::Connecting,
                    ConnectionState::CatchingUp,
                    ConnectionState::Connected,
                    ConnectionState::Connected,
                    ConnectionState::Offline,
                ] {
                    assert!(report.set(next).await);
                    assert_eq!(*seen.borrow(), next, "the command answers the latest");
                }
                let mut pushed = Vec::new();
                while let Ok(update) = rx.try_recv() {
                    let Update::ConnectionState { state, .. } = update else {
                        panic!("only connection updates: {update:?}");
                    };
                    pushed.push(state);
                }
                assert_eq!(
                    pushed,
                    [
                        ConnectionState::Connecting,
                        ConnectionState::CatchingUp,
                        ConnectionState::Connected,
                        ConnectionState::Offline
                    ],
                    "repeats push nothing"
                );
                drop(rx);
                assert!(
                    !report.set(ConnectionState::Offline).await,
                    "unchanged, but gone"
                );
                assert!(!report.set(ConnectionState::Connecting).await);
            });
    }

    #[test]
    fn ten_quick_rings_make_at_most_two_attempts() {
        use crate::wake::{KEEP_FRESH, Woken};
        // Offline since a failed attempt 30 s ago; a flapping network rings every second.
        let mut last_attempt = Duration::ZERO;
        let mut now = Duration::from_secs(30);
        let mut attempts = 0_u32;
        for _ in 0..10 {
            if let Some(reset) = retry_on_wake(Woken::Asked, now - last_attempt) {
                assert!(!reset, "a ring keeps the backoff");
                attempts += 1;
                // It failed again at once: offline, waiting.
                last_attempt = now;
            }
            now += Duration::from_secs(1);
        }
        assert!(attempts <= 2, "{attempts} attempts");
        assert_eq!(attempts, 1, "ten rings within {KEEP_FRESH:?}: one try");
        // A resume always tries, and starts the backoff over.
        assert_eq!(retry_on_wake(Woken::Resumed, Duration::ZERO), Some(true));
    }

    #[test]
    fn rings_while_offline_make_one_attempt_per_ten_seconds() {
        use crate::wake::{KEEP_FRESH, Woken};
        // The network is down, so each attempt fails at once; a flapping Wi-Fi rings
        // every 3 s for 10 minutes. Simulated in steps of 1 s.
        let end = Duration::from_secs(600);
        let mut now = Duration::ZERO;
        let mut attempted = now;
        let mut backoff = BACKOFF.0;
        let mut retry_at = now + backoff;
        let mut rung = false;
        let mut attempts = 1_u32;
        while now < end {
            now += Duration::from_secs(1);
            let mut attempt = false;
            let mut by_ring = false;
            if now >= retry_at {
                if !rung {
                    backoff = next_backoff(backoff);
                }
                attempt = true;
                by_ring = rung;
            } else if now.as_secs().is_multiple_of(3) {
                match retry_on_wake(Woken::Asked, now - attempted) {
                    Some(_) => (attempt, by_ring) = (true, true),
                    None => {
                        if let Some(wait) = ring_retry_in(now - attempted, retry_at - now) {
                            retry_at = now + wait;
                            rung = true;
                        }
                    }
                }
            }
            if attempt {
                // The backoff's own early tries (1, 2, 4, 8 s) may be closer together.
                assert!(
                    !by_ring || now - attempted >= KEEP_FRESH,
                    "a ring tried {:?} after the last attempt",
                    now - attempted
                );
                attempts += 1;
                attempted = now;
                retry_at = now + backoff;
                rung = false;
            }
        }
        // At most one a KEEP_FRESH (60 in 10 minutes), plus the backoff's first few.
        assert!(attempts <= 65, "{attempts} attempts");
        // A ring that comes when the backoff ends sooner leaves it alone.
        assert_eq!(
            ring_retry_in(Duration::from_secs(2), Duration::from_secs(4)),
            None
        );
        assert_eq!(
            ring_retry_in(Duration::from_secs(2), Duration::from_secs(30)),
            Some(Duration::from_secs(8))
        );
    }

    #[test]
    fn backoff_doubles_up_to_a_minute() {
        let mut wait = BACKOFF.0;
        let mut seen = vec![wait.as_secs()];
        for _ in 0..8 {
            wait = next_backoff(wait);
            seen.push(wait.as_secs());
        }
        assert_eq!(seen, [1, 2, 4, 8, 16, 32, 60, 60, 60]);
    }
}
