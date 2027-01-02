//! Keeps the app database in step with what the presage backend sees (M1, #30): texts
//! already in presage's store, texts as they arrive, our sends and read marks. Once the
//! database holds everything, the chat list and timeline read from it alone.
//!
//! - **Backfill** ([`backfill`]) copies presage's store into the database, newest first,
//!   The first run copies everything (a marker file records that it finished); later
//!   runs stop in each chat at the first page that was all there already.
//! - **Live** ([`message`], [`chat`], [`read_mark`]) saves each update as the backend
//!   produces it.
//!
//! Every write merges ([`AppDb::save_message`]), so running any of these twice is
//! harmless, and a failure is logged, never shown: presage's store still has the data,
//! and the next backfill copies what was missed.

use lunfa_core::db::{
    AppDb, Change, NewAttachment, NewChat, NewExtras, NewMention, NewMessage, NewQuote,
    RecipientId, Saved,
};
use lunfa_core::{
    AccountId, AttachmentState, BackendError, ChatSummary, Message, MessageStatus, Update,
};
use presage::libsignal_service::protocol::{Aci, ServiceId};
use presage::store::{ContentsStore as _, Thread};
use presage_store_sqlite::SqliteStore;
use std::path::PathBuf;

use crate::store_file::StoreFile;
use tokio::sync::mpsc;

use crate::Handle;
use crate::convert::{self, CallNews, CallSignal, Changed, Chat, Text};
use crate::history;
use crate::marks::Marks;

/// Work for the mirror task, queued by the backend without waiting.
#[derive(Debug)]
pub(crate) enum Job {
    /// An update the backend pushed to the core.
    Update(Update),
    /// A message we just sent (it reaches the core as a command's answer, not an update).
    Sent(Message),
}

/// What the receive loop hands the mirror directly, beside the updates (#32): what an
/// [`Update`] can't carry.
#[derive(Debug)]
pub(crate) enum Side {
    /// A text as received, with its quote and mentions by person, not by name.
    Text(Text),
    /// Files we are about to upload: saved as `sending`, with no pointers yet, so a
    /// quit or crash mid-upload leaves a message that turns `failed` at the next start
    /// rather than vanishing.
    SendingFiles(Text),
    /// Files whose send failed: marked `failed`.
    FilesFailed(lunfa_core::MessageId),
    /// Files we just sent, uploaded: saved with their pointers, then pushed as `sent`.
    /// Their bytes are in memory already, so they are saved as here.
    SentFiles(Text, Option<Vec<(RecipientId, bool)>>),
    /// A reaction, edit or delete for another message.
    Change(Changed),
    /// A call to us rang or ended.
    Call(CallSignal),
    /// Our phone declined a group call's ring.
    GroupCallSynced(convert::GroupCallSynced),
    /// Another of our devices deleted these messages for us only.
    RemovedForMe(Vec<lunfa_core::MessageId>),
    /// Another of our devices deleted these whole chats for us.
    ChatsRemovedForMe(Vec<convert::ChatDeletedForMe>),
    /// Another of our devices opened this view-once media (#38).
    ViewedElsewhere(lunfa_core::MessageId),
    /// Which members our group message reached (#255), after its [`Side::Text`]. A
    /// retry's members only.
    GroupDelivery(lunfa_core::MessageId, Vec<(RecipientId, bool)>),
    /// Someone got or read these messages of ours: the status, the sender's direct
    /// chat, and the messages.
    Receipt(
        MessageStatus,
        lunfa_core::ChatId,
        Vec<lunfa_core::MessageId>,
    ),
}

/// Calls to us that rang and haven't ended, newest last, so the caller's hangup or our
/// phone's call event can find the call's row. Kept in memory: a call that ends while
/// Lunfa is closed keeps its "Incoming" row. Capped, so a lost ending can't pile up.
#[derive(Debug, Default)]
pub(crate) struct Ringing(std::collections::VecDeque<Rang>);

#[derive(Debug)]
struct Rang {
    caller: ServiceId,
    call_id: u64,
    row: lunfa_core::MessageId,
    video: bool,
}

impl Ringing {
    /// How many calls are remembered at once.
    const MAX: usize = 64;

    fn rang(&mut self, rang: Rang) {
        if self.0.len() == Self::MAX {
            self.0.pop_front();
        }
        self.0.push_back(rang);
    }

    /// The call's row and whether it was a video call; the call is forgotten, so only its
    /// first ending counts.
    fn ended(&mut self, caller: ServiceId, call_id: u64) -> Option<(lunfa_core::MessageId, bool)> {
        let at = self
            .0
            .iter()
            .position(|r| r.caller == caller && r.call_id == call_id)?;
        let rang = self.0.remove(at)?;
        Some((rang.row, rang.video))
    }
}

/// How many side items wait for the mirror before the receive loop drops them (the next
/// backfill still copies texts; a dropped change is lost, and logged). The mirror keeps
/// taking them while its startup copy runs ([`buffering`]), so only a mirror that has
/// stalled drops any.
pub(crate) const SIDE_QUEUE: usize = 1024;

/// The mirror task: copies presage's store (all of it until `marker` exists, then only
/// what's new), then saves each queued job in order. Failures are logged: presage's
/// store keeps the data, and the next startup's backfill copies what was missed.
pub(crate) async fn run(
    live: Handle,
    db: AppDb,
    marker: PathBuf,
    mut jobs: mpsc::UnboundedReceiver<Job>,
    mut side: mpsc::Receiver<Side>,
    updates: mpsc::Sender<Update>,
    account: AccountId,
) {
    if let Some(me) = recipient_id(ServiceId::from(live.me))
        && let Err(err) = db.set_me(&me).await
    {
        tracing::warn!(error = %err, "could not record whose account the database is");
    }
    // Texts cut off by a quit or a crash, before this run: sent if presage's store has
    // them (crate::outbox). Then the rest, and files: failed, as the UI would have shown
    // them, to send again.
    crate::outbox::settle(&db, live.store(), live.me).await;
    match db.fail_unfinished_sends(crate::started_ms()).await {
        Ok(0) => {}
        Ok(failed) => tracing::info!(failed, "marked sends cut off last time as failed"),
        Err(err) => tracing::warn!(error = %err, "could not mark sends cut off last time"),
    }
    let full = !marker.exists();
    // The receive loop keeps handing over while the copy runs (a first full copy of a
    // big store takes a while, and the messages queued while Lunfa was closed arrive
    // meanwhile): held here, in order, rather than left to fill the queue, where the
    // receive loop would drop them and a dropped change is lost.
    let mut early = std::collections::VecDeque::new();
    let backfilled = buffering(
        backfill(
            live.store(),
            &live.store_path,
            live.me,
            &live.marks,
            &db,
            full,
        ),
        &mut side,
        &mut early,
    )
    .await;
    match backfilled {
        Ok(done) => {
            tracing::info!(
                chats = done.chats,
                inserted = done.inserted,
                full,
                "app database caught up with presage's store"
            );
            if full && let Err(err) = std::fs::write(&marker, b"") {
                tracing::warn!(error = %err, "could not record the finished backfill");
            }
        }
        Err(err) => tracing::warn!(error = %err, "could not copy history into the app database"),
    }
    // Disappearing messages saved before their timers were kept (#38): once per account.
    // A full backfill just gave every message it saw its timer.
    let timers = marker.with_file_name(crate::tasks::TIMERS_MARKER);
    if marker.exists() && !timers.exists() {
        let repaired = if full {
            Ok(0)
        } else {
            crate::expire::repair_timers(live.store(), &live.store_path, live.me, &live.marks, &db)
                .await
        };
        match repaired {
            Ok(timed) => {
                if timed > 0 {
                    tracing::info!(timed, "gave older disappearing messages their timers");
                }
                if let Err(err) = std::fs::write(&timers, b"") {
                    tracing::warn!(error = %err, "could not record the timer repair");
                }
            }
            Err(err) => {
                tracing::warn!(error = %err, "could not give older disappearing messages their timers")
            }
        }
    }
    // Reactions, edits and deletes that waited too long for their message: once per run.
    match crate::now_ms() {
        Ok(now) => match db.drop_stale_changes(now).await {
            Ok(0) => {}
            Ok(dropped) => tracing::info!(dropped, "dropped changes whose message never came"),
            Err(err) => tracing::warn!(error = %err, "could not drop stale waiting changes"),
        },
        Err(err) => tracing::warn!(error = %err, "could not drop stale waiting changes"),
    }
    // Group messages that came before their group's chat row (the receive path pushes
    // the message first), saved once the row arrives.
    let mut waiting: Vec<Message> = Vec::new();
    let mut names = history::Names::default();
    let mut ringing = Ringing::default();
    if !early.is_empty() {
        tracing::debug!(items = early.len(), "saving what arrived during the copy");
    }
    for item in early {
        if let Err(err) = self::side(
            &db,
            &live,
            &mut names,
            &mut ringing,
            &updates,
            &account,
            item,
        )
        .await
        {
            tracing::warn!(error = %err, "could not save a change to the app database");
        }
    }
    loop {
        let job = tokio::select! {
            job = jobs.recv() => match job {
                Some(job) => job,
                None => break,
            },
            Some(item) = side.recv() => {
                if let Err(err) = self::side(&db, &live, &mut names, &mut ringing, &updates, &account, item).await {
                    tracing::warn!(error = %err, "could not save a change to the app database");
                }
                continue;
            }
        };
        let saved = match job {
            // A send that failed is not kept, as a text whose send failed is not: it
            // shows until the next start.
            Job::Update(Update::MessageUpdated { message, .. })
                if message.from_me && message.status == Some(MessageStatus::Failed) =>
            {
                Ok(())
            }
            Job::Update(
                Update::MessageAdded { message, .. } | Update::MessageUpdated { message, .. },
            )
            | Job::Sent(message) => {
                match self::message(&db, live.store(), live.me, &message).await {
                    Ok(false) => {
                        waiting.push(message);
                        Ok(())
                    }
                    other => other.map(|_| ()),
                }
            }
            Job::Update(Update::ChatUpdated { chat, .. }) => {
                let saved = self::chat(&db, &live.marks, &chat).await;
                let (ready, still): (Vec<_>, Vec<_>) =
                    waiting.drain(..).partition(|m| m.chat == chat.id);
                waiting = still;
                for message in ready {
                    if let Err(err) = save_message(&db, live.me, &message).await {
                        tracing::warn!(error = %err, "could not save a message to the app database");
                    }
                }
                saved
            }
            // Connection state and account names live in the backend, an import writes
            // the app database itself, a removed message is gone from it before the
            // update is pushed, and upload progress is only shown: nothing to keep.
            Job::Update(
                Update::ConnectionState { .. }
                | Update::HistoryImport { .. }
                | Update::BackupImport { .. }
                | Update::BackupCreate { .. }
                | Update::AccountUpdated { .. }
                | Update::MessageRemoved { .. }
                | Update::ChatRemoved { .. }
                | Update::Typing { .. }
                | Update::UploadProgress { .. },
            ) => Ok(()),
        };
        if let Err(err) = saved {
            tracing::warn!(error = %err, "could not save an update to the app database");
        }
    }
}

/// Runs `work` while moving everything `side` receives meanwhile into `early`, so the
/// queue never fills while `work` runs.
async fn buffering<T, I>(
    work: impl std::future::Future<Output = T>,
    side: &mut mpsc::Receiver<I>,
    early: &mut std::collections::VecDeque<I>,
) -> T {
    let mut work = std::pin::pin!(work);
    loop {
        tokio::select! {
            biased;
            done = &mut work => return done,
            Some(item) = side.recv() => early.push_back(item),
        }
    }
}

/// Saves what the receive loop handed over: a text with its quote and mentions, or a
/// change to another message, whose new state is then pushed to the UI.
async fn side(
    db: &AppDb,
    live: &Handle,
    names: &mut history::Names,
    ringing: &mut Ringing,
    updates: &mpsc::Sender<Update>,
    account: &AccountId,
    item: Side,
) -> Result<(), BackendError> {
    match item {
        Side::Text(text) => {
            save_chat(db, live.store(), &text.chat).await?;
            save_text(db, live.store(), names, &text).await.map(|_| ())
        }
        Side::SendingFiles(text) => sending_files(db, live.store(), &text).await,
        Side::FilesFailed(id) => db
            .set_status(&id, MessageStatus::Failed)
            .await
            .map(|_| ())
            .map_err(db_failed),
        Side::SentFiles(text, delivery) => {
            sent_files(
                db,
                live.store(),
                names,
                updates,
                account,
                &text,
                delivery.as_deref(),
            )
            .await
        }
        Side::Change(change) => {
            let Some(target) = change.target() else {
                return Ok(());
            };
            if !apply_change(db, &target, &change).await? {
                return Ok(());
            }
            push_updated(db, updates, account, &target).await
        }
        Side::Call(signal) => match call_news(db, ringing, signal).await? {
            Some(row) => push_updated(db, updates, account, &row).await,
            None => Ok(()),
        },
        Side::GroupCallSynced(synced) => group_call_synced(db, updates, account, &synced).await,
        Side::Receipt(status, from, ids) => receipt(db, updates, account, status, &from, ids).await,
        Side::RemovedForMe(ids) => {
            for id in ids {
                remove_for_me(db, updates, account, &id).await?;
            }
            Ok(())
        }
        Side::ChatsRemovedForMe(chats) => {
            for chat in chats {
                remove_chat_for_me(db, live, updates, account, chat).await?;
            }
            Ok(())
        }
        Side::ViewedElsewhere(id) => {
            crate::view_once::viewed_elsewhere(db, live, updates, account, &id).await
        }
        Side::GroupDelivery(id, rows) => db.set_group_delivery(&id, &rows).await.map_err(db_failed),
    }
}

/// What a whole-chat delete from another of our devices takes here ([`chat_delete_plan`]).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ChatDeletePlan {
    /// We have none of the messages it names: we can't tell where it stopped.
    Nothing,
    /// The whole chat goes, as when we delete it here.
    WholeChat,
    /// These messages go; newer ones (sent since) stay, with the chat.
    Messages(Vec<lunfa_core::MessageId>),
}

/// Plans a whole-chat delete as Signal Desktop applies it: everything up to the newest
/// named message we have goes; if that is everything and it was a full delete, the
/// chat goes too.
pub(crate) async fn chat_delete_plan(
    db: &AppDb,
    delete: &convert::ChatDeletedForMe,
) -> Result<ChatDeletePlan, BackendError> {
    let mut newest = None;
    for id in &delete.newest {
        if let Some(m) = db.message(id).await.map_err(db_failed)?
            && m.chat == delete.chat
        {
            newest = newest.max(Some(m.sent_at_ms));
        }
    }
    let Some(up_to) = newest else {
        return Ok(ChatDeletePlan::Nothing);
    };
    let (ids, later) = db
        .messages_through(&delete.chat, up_to)
        .await
        .map_err(db_failed)?;
    Ok(if delete.full && !later {
        ChatDeletePlan::WholeChat
    } else {
        ChatDeletePlan::Messages(ids)
    })
}

/// Applies a whole-chat delete from another of our devices ([`chat_delete_plan`]).
async fn remove_chat_for_me(
    db: &AppDb,
    live: &Handle,
    updates: &mpsc::Sender<Update>,
    account: &AccountId,
    delete: convert::ChatDeletedForMe,
) -> Result<(), BackendError> {
    match chat_delete_plan(db, &delete).await? {
        ChatDeletePlan::Nothing => {
            tracing::info!(%account, "a chat deleted on another device names nothing we have");
        }
        ChatDeletePlan::WholeChat => {
            if crate::requests::forget_chat(live, db, &delete.chat).await? {
                let update = Update::ChatRemoved {
                    account: account.clone(),
                    chat: delete.chat,
                };
                if updates.try_send(update).is_err() {
                    tracing::warn!("dropped an update: the update queue is full");
                }
            }
            tracing::info!(%account, "removed a chat deleted on another device");
        }
        ChatDeletePlan::Messages(ids) => {
            // One transaction, then every update waits for room in the queue: past
            // ~1000 a dropped tail would lose the chat row with its new preview (QA).
            let removed = db.remove_messages(&ids).await.map_err(db_failed)?;
            tracing::info!(%account, messages = removed.len(), "removed messages of a chat deleted on another device");
            // presage's store keeps them (it doesn't apply whole-chat deletes): there
            // too, or the next start's copy into the app database brings them back.
            match live.resolve(&delete.chat).await {
                Ok((_, thread)) => {
                    forget_in_thread(live.store(), &thread, &removed).await;
                }
                Err(err) => {
                    tracing::warn!(%account, error = %err, "could not find the deleted chat's messages in presage's store");
                }
            }
            for message in removed {
                let update = Update::MessageRemoved {
                    account: account.clone(),
                    chat: delete.chat.clone(),
                    message,
                };
                if updates.send(update).await.is_err() {
                    return Ok(());
                }
            }
            if let Some(chat) = db.chat(&delete.chat).await.map_err(db_failed)? {
                let update = Update::ChatUpdated {
                    account: account.clone(),
                    chat,
                };
                let _ = updates.send(update).await;
            }
        }
    }
    Ok(())
}

/// Deletes `messages` of `thread` from presage's store. presage finds a message by its
/// time in the thread alone: in a group, another member's message sent in the same
/// millisecond goes too, as for disappearing messages (crate::expire).
async fn forget_in_thread(
    store: &SqliteStore,
    thread: &Thread,
    messages: &[lunfa_core::MessageId],
) {
    let mut store = store.clone();
    let mut failed = 0_usize;
    for time in messages.iter().filter_map(convert::message_time) {
        if store.delete_message(thread, time).await.is_err() {
            failed += 1;
        }
    }
    if failed > 0 {
        tracing::warn!(
            failed,
            "could not delete some messages from presage's store"
        );
    }
}

/// Applies what our phone did with a group call: a declined ring changes its row's
/// text, a deletion from the call history removes the row.
async fn group_call_synced(
    db: &AppDb,
    updates: &mpsc::Sender<Update>,
    account: &AccountId,
    synced: &convert::GroupCallSynced,
) -> Result<(), BackendError> {
    let Some(row) = db
        .group_call_by_id(&synced.chat, synced.call_id)
        .await
        .map_err(db_failed)?
    else {
        return Ok(());
    };
    // The call stays known by its era, so later updates for it make no new row.
    if synced.deleted {
        return remove_for_me(db, updates, account, &row).await;
    }
    if db
        .set_call_text(&row, convert::DECLINED_GROUP_CALL)
        .await
        .map_err(db_failed)?
    {
        push_updated(db, updates, account, &row).await?;
    }
    Ok(())
}

/// Removes a message another of our devices deleted for us, and tells the UI: the
/// message is gone, and its chat's row may have changed. One not saved here is ignored.
async fn remove_for_me(
    db: &AppDb,
    updates: &mpsc::Sender<Update>,
    account: &AccountId,
    id: &lunfa_core::MessageId,
) -> Result<(), BackendError> {
    let Some(message) = db.message(id).await.map_err(db_failed)? else {
        return Ok(());
    };
    if !db.remove_message(id).await.map_err(db_failed)? {
        return Ok(());
    }
    let row = db.chat(&message.chat).await.map_err(db_failed)?;
    let removed = Update::MessageRemoved {
        account: account.clone(),
        chat: message.chat,
        message: id.clone(),
    };
    let row = row.map(|chat| Update::ChatUpdated {
        account: account.clone(),
        chat,
    });
    // Best effort, as for other changes: the timeline reads the database again when it
    // reopens.
    for update in std::iter::once(removed).chain(row) {
        if updates.try_send(update).is_err() {
            tracing::warn!("dropped an update: the update queue is full");
        }
    }
    Ok(())
}

/// Reads `target` back and pushes its new state to the UI.
pub(crate) async fn push_updated(
    db: &AppDb,
    updates: &mpsc::Sender<Update>,
    account: &AccountId,
    target: &lunfa_core::MessageId,
) -> Result<(), BackendError> {
    let Some(message) = db.message(target).await.map_err(db_failed)? else {
        return Ok(());
    };
    let account = account.clone();
    // Best effort: the timeline reads the database again when it reopens.
    if updates
        .try_send(Update::MessageUpdated { account, message })
        .is_err()
    {
        tracing::warn!("dropped a message update: the update queue is full");
    }
    Ok(())
}

/// Saves files we are sending ([`Side::SendingFiles`]): `sending`, no pointers yet.
pub(crate) async fn sending_files(
    db: &AppDb,
    store: &SqliteStore,
    text: &Text,
) -> Result<(), BackendError> {
    let (Some(id), Some(chat), Some(author)) =
        (text.id(), text.chat.id(), recipient_id(text.author))
    else {
        return Ok(());
    };
    save_chat(db, store, &text.chat).await?;
    // Kept as it was asked for (crate::outbox::Held), with what was known of its files
    // then: they are known now.
    if !text.attachments.is_empty() {
        db.clear_held_attachments(&id).await.map_err(db_failed)?;
    }
    db.save_message(&NewMessage {
        id,
        chat,
        author,
        from_me: true,
        sent_at_ms: text.sent_at_ms,
        received_at_ms: text.sent_at_ms,
        body: Some(text.body.clone()).filter(|b| !b.is_empty()),
        status: Some(MessageStatus::Sending),
        attachments: text
            .attachments
            .iter()
            .map(|a| NewAttachment {
                pointer: None,
                ..new_attachment(a)
            })
            .collect(),
        extras: new_extras(text),
    })
    .await
    .map_err(db_failed)?;
    Ok(())
}

/// Saves files we sent ([`Side::SentFiles`]) and pushes their message, now `sent`.
async fn sent_files(
    db: &AppDb,
    store: &SqliteStore,
    names: &mut history::Names,
    updates: &mpsc::Sender<Update>,
    account: &AccountId,
    text: &Text,
    delivery: Option<&[(RecipientId, bool)]>,
) -> Result<(), BackendError> {
    save_chat(db, store, &text.chat).await?;
    save_text(db, store, names, text).await?;
    let Some(id) = text.id() else { return Ok(()) };
    // In a group, who it reached (#255), so the pushed row says "sent to 4 of 5".
    if let Some(rows) = delivery {
        db.set_group_delivery(&id, rows).await.map_err(db_failed)?;
    }
    for position in 0..text.attachments.len() {
        let position = u32::try_from(position).unwrap_or(u32::MAX);
        db.set_attachment_state(&id, position, AttachmentState::Ready)
            .await
            .map_err(db_failed)?;
    }
    push_updated(db, updates, account, &id).await
}

/// Moves our messages' status forward for a receipt from `from`'s person. Only messages
/// in their chat: a receipt names messages by sent time alone, so one from someone else
/// must not tick ours to another person. (Groups: once we send to them.)
async fn receipt(
    db: &AppDb,
    updates: &mpsc::Sender<Update>,
    account: &AccountId,
    status: MessageStatus,
    from: &lunfa_core::ChatId,
    ids: Vec<lunfa_core::MessageId>,
) -> Result<(), BackendError> {
    for id in ids {
        let theirs = db
            .message(&id)
            .await
            .map_err(db_failed)?
            .is_some_and(|m| &m.chat == from);
        // Only forward: a late delivery receipt never undoes a read one.
        if theirs && db.set_status(&id, status).await.map_err(db_failed)? {
            push_updated(db, updates, account, &id).await?;
        }
    }
    Ok(())
}

/// Remembers a call that rings, or writes how it ended into its row. Returns the row if
/// its text changed.
async fn call_news(
    db: &AppDb,
    ringing: &mut Ringing,
    signal: CallSignal,
) -> Result<Option<lunfa_core::MessageId>, BackendError> {
    if let CallNews::Ringing { video, sent_at_ms } = signal.what {
        if let Some(row) = convert::message_id(sent_at_ms, &signal.caller) {
            ringing.rang(Rang {
                caller: signal.caller,
                call_id: signal.call_id,
                row,
                video,
            });
        }
        return Ok(None);
    }
    let Some((row, video)) = ringing.ended(signal.caller, signal.call_id) else {
        return Ok(None);
    };
    let Some(text) = signal.what.text(video) else {
        return Ok(None);
    };
    let changed = db.set_call_text(&row, text).await.map_err(db_failed)?;
    Ok(changed.then_some(row))
}

/// Applies a reaction, edit or delete to `target`. Returns whether it changed now (not
/// when it waits for its message).
pub(crate) async fn apply_change(
    db: &AppDb,
    target: &lunfa_core::MessageId,
    change: &Changed,
) -> Result<bool, BackendError> {
    let now = now_or(0);
    let changed = match change {
        Changed::Reaction {
            author,
            emoji,
            sent_at_ms,
            ..
        } => {
            let Some(author) = recipient_id(*author) else {
                return Ok(false);
            };
            match emoji {
                Some(emoji) => db.save_reaction(target, &author, emoji, *sent_at_ms).await,
                None => db.remove_reaction(target, &author, *sent_at_ms).await,
            }
            .map_err(db_failed)?
        }
        Changed::Edit { text, .. } => {
            let Some(author) = recipient_id(text.author) else {
                return Ok(false);
            };
            let mentions = new_mentions(&text.mentions);
            db.edit_message(target, &author, &text.body, &mentions, text.sent_at_ms, now)
                .await
                .map_err(db_failed)?
                == Change::Applied
        }
        Changed::Delete {
            author, sent_at_ms, ..
        } => {
            let Some(author) = recipient_id(*author) else {
                return Ok(false);
            };
            db.delete_message(target, &author, *sent_at_ms, now)
                .await
                .map_err(db_failed)?
                == Change::Applied
        }
    };
    Ok(changed)
}

/// An attachment as the database keeps it, with its pointer so it can be fetched.
fn new_attachment(a: &convert::RawAttachment) -> NewAttachment {
    NewAttachment {
        content_type: a.content_type.clone(),
        size_bytes: a.size_bytes,
        width: a.width,
        height: a.height,
        blurhash: a.blurhash.clone(),
        file_name: a.file_name.clone(),
        voice_note: a.voice_note,
        gif: a.gif,
        state: AttachmentState::NotDownloaded,
        pointer: Some(a.pointer.clone()),
    }
}

/// A text's kind, quote and mentions, for the database.
fn new_extras(text: &Text) -> NewExtras {
    NewExtras {
        kind: text.kind,
        quote: text.quote.as_ref().map(|quote| NewQuote {
            author: quote.author.and_then(|a| recipient_id(ServiceId::from(a))),
            sent_at_ms: quote.sent_at_ms,
            text: quote.text.clone(),
            has_attachments: quote.has_attachments,
        }),
        mentions: new_mentions(&text.mentions),
        expire_timer_s: text.expire_timer_s,
        view_once: text.view_once,
        // Ours can't be opened, nor one opened on another device before it came
        // (`view_once::opened_before_arrival`): viewed from the start, no attachments.
        viewed: text.view_once && (text.from_me || text.attachments.is_empty()),
    }
}

fn new_mentions(mentions: &[convert::RawMention]) -> Vec<NewMention> {
    mentions
        .iter()
        .filter_map(|m| {
            Some(NewMention {
                start: m.start,
                length: m.length,
                recipient: recipient_id(ServiceId::from(m.who))?,
            })
        })
        .collect()
}

/// Texts read from presage's store per step of the backfill.
const BACKFILL_PAGE: usize = 200;

/// What a backfill copied. Counts only.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Backfilled {
    pub(crate) chats: u64,
    pub(crate) inserted: u64,
}

/// Copies presage's store into `db`, newest first. With `full`, every message; without,
/// each chat stops at the first page the database already had. Read marks come from
/// `marks`.
///
/// # Errors
///
/// [`BackendError`] if presage's store or the database cannot be read or written. What
/// was copied before stays.
pub(crate) async fn backfill(
    store: &SqliteStore,
    store_path: &StoreFile,
    me: Aci,
    marks: &Marks,
    db: &AppDb,
    full: bool,
) -> Result<Backfilled, BackendError> {
    let mut done = Backfilled::default();
    let mut names = history::Names::default();
    for thread in history::threads(store_path).await? {
        let chat = convert::chat_of_thread(&thread, me);
        let Some(chat_id) = chat.id() else { continue };
        save_chat(db, store, &chat).await?;
        done.chats = done.chats.saturating_add(1);
        let mut before = None;
        loop {
            let (texts, has_more) =
                history::texts_before(store, &thread, me, before, BACKFILL_PAGE).await?;
            let mut inserted = 0_u64;
            for text in texts.iter().rev() {
                if save_text(db, store, &mut names, text).await? == Some(Saved::Inserted) {
                    inserted = inserted.saturating_add(1);
                }
            }
            done.inserted = done.inserted.saturating_add(inserted);
            // A page that was all there already: older ones are too.
            if !has_more || (inserted == 0 && !full) {
                break;
            }
            before = texts.first().map(|t| t.sent_at_ms);
        }
        let mark = marks.get(&chat_id).await?;
        if mark > 0 {
            db.mark_read(&chat_id, mark).await.map_err(db_failed)?;
        }
    }
    Ok(done)
}

/// Saves a message the backend just produced (received, or sent from here). Its author
/// is read from its id ([`convert::message_id`]). Its chat is saved first, so the
/// database never holds a message without one. Returns false, saving nothing, for a
/// group message whose group isn't saved yet: the caller keeps it for the chat row.
///
/// # Errors
///
/// [`BackendError`] if the database refuses the write.
pub(crate) async fn message(
    db: &AppDb,
    store: &SqliteStore,
    me: Aci,
    message: &Message,
) -> Result<bool, BackendError> {
    let Some(target) = convert::parse_chat(&message.chat) else {
        return Ok(true);
    };
    let chat = match target {
        convert::Target::NoteToSelf => Chat::NoteToSelf,
        convert::Target::Direct(person) => Chat::Direct(person),
        // Group chats need the master key, which the id doesn't carry; the chat-list
        // update that follows every received message saves the group first.
        convert::Target::Group(_) => {
            if !chat_saved(db, message).await {
                return Ok(false);
            }
            save_message(db, me, message).await?;
            return Ok(true);
        }
    };
    save_chat(db, store, &chat).await?;
    save_message(db, me, message).await?;
    Ok(true)
}

/// Saves a chat-list row the backend just produced: its title, and its read mark.
///
/// # Errors
///
/// [`BackendError`] if the database or the marks cannot be read or written.
pub(crate) async fn chat(db: &AppDb, marks: &Marks, row: &ChatSummary) -> Result<(), BackendError> {
    db.save_chat(&NewChat {
        id: row.id.clone(),
        kind: row.kind,
        title: row.title.clone(),
    })
    .await
    .map_err(db_failed)?;
    read_mark(db, marks, row).await
}

/// Moves a chat's read mark in the database up to the backend's.
async fn read_mark(db: &AppDb, marks: &Marks, row: &ChatSummary) -> Result<(), BackendError> {
    let mark = marks.get(&row.id).await?;
    if mark > 0 {
        db.mark_read(&row.id, mark).await.map_err(db_failed)?;
    }
    Ok(())
}

async fn save_chat(db: &AppDb, store: &SqliteStore, chat: &Chat) -> Result<(), BackendError> {
    let Some(id) = chat.id() else { return Ok(()) };
    db.save_chat(&NewChat {
        id: id.clone(),
        kind: chat.kind(),
        title: history::chat_title(store, chat).await,
    })
    .await
    .map_err(db_failed)?;
    // The chat's timer (#38), the newer of presage's and ours (Link & Sync's).
    // Only 1:1 chats' timers are kept yet.
    if let Chat::Direct(person) = chat {
        crate::timers::reconcile(store, db, *person).await;
    }
    Ok(())
}

/// Whether a message's chat is in the database already.
async fn chat_saved(db: &AppDb, message: &Message) -> bool {
    db.messages(&message.chat, None, 1).await.is_ok()
}

async fn save_message(db: &AppDb, me: Aci, message: &Message) -> Result<(), BackendError> {
    let author = if message.from_me {
        Some(ServiceId::from(me))
    } else {
        convert::message_author(&message.id)
    };
    let Some(author) = author else {
        tracing::warn!("skipped saving a message whose author is not in its id (a bug)");
        return Ok(());
    };
    let Some(author_id) = recipient_id(author) else {
        return Ok(());
    };
    if let Some(name) = &message.sender_name {
        db.save_recipient(&author_id, name)
            .await
            .map_err(db_failed)?;
    }
    let saved = db
        .save_message(&NewMessage {
            id: message.id.clone(),
            chat: message.chat.clone(),
            author: author_id,
            from_me: message.from_me,
            sent_at_ms: message.sent_at_ms,
            received_at_ms: now_or(message.sent_at_ms),
            body: Some(message.text.clone()).filter(|t| !t.is_empty()),
            status: message.status.filter(|_| message.from_me),
            attachments: Vec::new(),
            // The quote and mentions come with the text itself ([`Side::Text`]): the UI's
            // message names people, not their ids.
            extras: NewExtras {
                kind: message.extras.kind,
                expire_timer_s: message.extras.expire_timer_s,
                view_once: message.extras.view_once,
                viewed: message.extras.viewed,
                ..NewExtras::default()
            },
        })
        .await
        .map_err(db_failed)?;
    // A newer status for a message already there (a receipt).
    if saved == Saved::Merged
        && let Some(status) = message.status.filter(|_| message.from_me)
    {
        db.set_status(&message.id, status)
            .await
            .map_err(db_failed)?;
    }
    Ok(())
}

/// Saves a text read from presage's store. `None` if its ids can't be built (a bug).
async fn save_text(
    db: &AppDb,
    store: &SqliteStore,
    names: &mut history::Names,
    text: &Text,
) -> Result<Option<Saved>, BackendError> {
    let (Some(id), Some(chat), Some(author)) =
        (text.id(), text.chat.id(), recipient_id(text.author))
    else {
        return Ok(None);
    };
    if !text.from_me {
        let name = names.of(store, &text.author).await;
        db.save_recipient(&author, &name).await.map_err(db_failed)?;
    }
    // Only the first update seen for a group call makes its row.
    if let Some(era) = &text.group_call
        && !db
            .claim_group_call(&chat, era, convert::group_call_id(era), &id)
            .await
            .map_err(db_failed)?
    {
        return Ok(None);
    }
    let body = history::line_text(store, text).await;
    let saved = db
        .save_message(&NewMessage {
            id,
            chat,
            author,
            from_me: text.from_me,
            sent_at_ms: text.sent_at_ms,
            // presage's store doesn't keep when it arrived.
            received_at_ms: text.sent_at_ms,
            body: Some(body).filter(|b| !b.is_empty()),
            // No receipts in presage's store yet: ours stay "sent", as the UI shows them.
            status: text.from_me.then_some(MessageStatus::Sent),
            attachments: text.attachments.iter().map(new_attachment).collect(),
            extras: new_extras(text),
        })
        .await
        .map_err(db_failed)?;
    Ok(Some(saved))
}

/// The app database's id for a person: the same text as their chat id.
pub(crate) fn recipient_id(id: ServiceId) -> Option<RecipientId> {
    let chat = Chat::Direct(id).id()?;
    RecipientId::try_from(chat.as_str()).ok()
}

fn now_or(fallback: u64) -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(fallback)
}

pub(crate) fn db_failed(err: lunfa_core::db::DbError) -> BackendError {
    BackendError::new(format!("could not save to the app database: {err}"))
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn what_arrives_during_the_startup_copy_is_kept_in_order() {
        let (tx, mut rx) = mpsc::channel(2);
        let mut early = std::collections::VecDeque::new();
        // Ten items while the "copy" runs, through a queue that holds two: none dropped.
        let work = async {
            for n in 0..10 {
                tx.send(n).await.unwrap();
            }
            "copied"
        };
        assert_eq!(buffering(work, &mut rx, &mut early).await, "copied");
        // The last ones may still wait in the queue: the loop after the copy takes them,
        // after the held ones.
        drop(tx);
        while let Some(n) = rx.recv().await {
            early.push_back(n);
        }
        assert_eq!(early, (0..10).collect::<Vec<_>>());
    }

    use lunfa_core::db::{APP_DB_FILE, DbKey};
    use lunfa_core::{ChatId, MessageExtras, MessageId};
    use presage::libsignal_service::content::ContentBody;
    use presage::store::Store as _;

    use super::*;
    use crate::PresageBackend;
    use crate::convert::tests::{ME, THEM, aci, content, content_to, data};

    #[test]
    fn view_once_media_with_nothing_to_open_is_saved_opened() {
        // Opened on another device before it came: the receive loop drops its
        // attachment (`view_once::opened_before_arrival`), so nothing openable is saved.
        let mut d = data("x", 5);
        d.is_view_once = Some(true);
        let text =
            convert::text(&content(aci(THEM), ContentBody::DataMessage(d)), aci(ME)).unwrap();
        assert!(text.view_once && text.attachments.is_empty());
        let extras = new_extras(&text);
        assert!(extras.view_once && extras.viewed);
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        path: std::path::PathBuf,
        store: SqliteStore,
        marks: Marks,
        db: AppDb,
    }

    async fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("presage.sqlite");
        let store = PresageBackend::open_store(&path).await.unwrap();
        let marks = Marks::open(&dir.path().join("marks.sqlite")).await.unwrap();
        let db = AppDb::open(&dir.path().join(APP_DB_FILE), &DbKey::from_bytes([5; 32]))
            .await
            .unwrap();
        Fixture {
            _dir: dir,
            path,
            store,
            marks,
            db,
        }
    }

    impl Fixture {
        /// Closes every pool and waits for its connections. A test must end with this: a
        /// connection dropped unclosed is closed on sqlx's worker thread, and if the test
        /// process exits meanwhile, SQLCipher's close races the exit cleanup and the run
        /// dies with SIGSEGV after the test passed (seen on CI, 14/12/2026).
        async fn close(self) {
            self.db.close().await;
            self.store.close().await.unwrap();
            self.marks.close().await;
        }
    }

    fn them_chat() -> ChatId {
        Chat::Direct(aci(THEM).into()).id().unwrap()
    }

    async fn save_texts(store: &SqliteStore, times: std::ops::RangeInclusive<u64>) {
        let them = Thread::Contact(aci(THEM).into());
        for i in times {
            let c = if i % 3 == 0 {
                content_to(aci(ME), aci(THEM), ContentBody::DataMessage(data("out", i)))
            } else {
                content(aci(THEM), ContentBody::DataMessage(data("in", i)))
            };
            store.save_message(&them, c).await.unwrap();
        }
    }

    async fn all(db: &AppDb) -> Vec<Message> {
        db.messages(&them_chat(), None, 1000)
            .await
            .unwrap()
            .messages
    }

    #[tokio::test]
    async fn a_receipt_ticks_only_messages_to_its_sender() {
        let f = fixture().await;
        save_texts(&f.store, 1..=3).await;
        backfill(
            &f.store,
            &StoreFile::plain(f.path.clone()),
            aci(ME),
            &f.marks,
            &f.db,
            true,
        )
        .await
        .unwrap();
        let account = AccountId::try_from("acc-1").unwrap();
        let (tx, mut rx) = mpsc::channel(8);
        // Message 3 is ours, to THEM.
        let ours = convert::message_id(3, &aci(ME).into()).unwrap();
        let stranger = Chat::Direct(aci("0e4a3a7c-5b1d-4f2e-8c9a-1d2e3f4a5b6c").into())
            .id()
            .unwrap();

        receipt(
            &f.db,
            &tx,
            &account,
            MessageStatus::Read,
            &stranger,
            vec![ours.clone()],
        )
        .await
        .unwrap();
        assert_eq!(
            f.db.message(&ours).await.unwrap().unwrap().status,
            Some(MessageStatus::Sent),
            "someone else's receipt changes nothing"
        );
        assert!(rx.try_recv().is_err());

        receipt(
            &f.db,
            &tx,
            &account,
            MessageStatus::Read,
            &them_chat(),
            vec![ours.clone()],
        )
        .await
        .unwrap();
        assert_eq!(
            f.db.message(&ours).await.unwrap().unwrap().status,
            Some(MessageStatus::Read)
        );
        assert!(matches!(rx.try_recv(), Ok(Update::MessageUpdated { .. })));
        f.close().await;
    }

    #[tokio::test]
    async fn a_delete_for_us_from_our_phone_removes_the_message_and_says_so() {
        let f = fixture().await;
        save_texts(&f.store, 1..=3).await;
        backfill(
            &f.store,
            &StoreFile::plain(f.path.clone()),
            aci(ME),
            &f.marks,
            &f.db,
            true,
        )
        .await
        .unwrap();
        let account = AccountId::try_from("acc-1").unwrap();
        let (tx, mut rx) = mpsc::channel(8);
        let theirs = convert::message_id(2, &aci(THEM).into()).unwrap();

        remove_for_me(&f.db, &tx, &account, &theirs).await.unwrap();
        assert!(f.db.message(&theirs).await.unwrap().is_none());
        assert_eq!(all(&f.db).await.len(), 2);
        assert_eq!(
            rx.try_recv().unwrap(),
            Update::MessageRemoved {
                account: account.clone(),
                chat: them_chat(),
                message: theirs.clone(),
            }
        );
        assert!(matches!(rx.try_recv(), Ok(Update::ChatUpdated { .. })));

        // Again, or for a message never saved here: nothing to say.
        remove_for_me(&f.db, &tx, &account, &theirs).await.unwrap();
        assert!(rx.try_recv().is_err());
        f.close().await;
    }

    #[tokio::test]
    async fn messages_of_a_chat_deleted_on_our_phone_stay_gone_after_the_next_start() {
        let f = fixture().await;
        save_texts(&f.store, 1..=5).await;
        let file = StoreFile::plain(f.path.clone());
        let copy = |full| backfill(&f.store, &file, aci(ME), &f.marks, &f.db, full);
        copy(true).await.unwrap();
        // The phone deleted the chat up to message 3; 4 and 5 came after, so they stay.
        let delete = convert::ChatDeletedForMe {
            chat: them_chat(),
            newest: vec![convert::message_id(3, &aci(ME).into()).unwrap()],
            full: true,
        };
        let ChatDeletePlan::Messages(ids) = chat_delete_plan(&f.db, &delete).await.unwrap() else {
            panic!("newer messages stay, so only some go");
        };
        let removed = f.db.remove_messages(&ids).await.unwrap();
        assert_eq!(removed.len(), 3);
        forget_in_thread(&f.store, &Thread::Contact(aci(THEM).into()), &removed).await;

        // The next start copies presage's store into the app database again.
        copy(false).await.unwrap();
        let left: Vec<u64> = all(&f.db).await.iter().map(|m| m.sent_at_ms).collect();
        f.close().await;
        assert_eq!(left, [4, 5], "deleted messages came back");
    }

    #[tokio::test]
    async fn backfill_copies_everything_then_only_what_is_new() {
        let f = fixture().await;
        save_texts(&f.store, 1..=450).await;
        f.marks.raise(&them_chat(), 400).await.unwrap();

        let done = backfill(
            &f.store,
            &StoreFile::plain(f.path.clone()),
            aci(ME),
            &f.marks,
            &f.db,
            true,
        )
        .await
        .unwrap();
        assert_eq!((done.chats, done.inserted), (1, 450));
        let messages = all(&f.db).await;
        assert_eq!(messages.len(), 450);
        assert!(
            messages
                .windows(2)
                .all(|w| w[0].sent_at_ms < w[1].sent_at_ms)
        );
        let ours = messages.iter().find(|m| m.from_me).unwrap();
        assert_eq!(ours.status, Some(MessageStatus::Sent));
        let theirs = messages.iter().find(|m| !m.from_me).unwrap();
        assert!(theirs.sender_name.is_some());
        let chats = f.db.chats().await.unwrap();
        // 401..=450 from them: 50 minus the 17 of ours (every third).
        assert_eq!(chats.first().unwrap().unread_count, 33);

        // Nothing new: an incremental run reads one page and stops.
        let again = backfill(
            &f.store,
            &StoreFile::plain(f.path.clone()),
            aci(ME),
            &f.marks,
            &f.db,
            false,
        )
        .await
        .unwrap();
        assert_eq!(again.inserted, 0);

        save_texts(&f.store, 451..=453).await;
        let newer = backfill(
            &f.store,
            &StoreFile::plain(f.path.clone()),
            aci(ME),
            &f.marks,
            &f.db,
            false,
        )
        .await
        .unwrap();
        assert_eq!(newer.inserted, 3);
        assert_eq!(all(&f.db).await.len(), 453);
        f.close().await;
    }

    #[tokio::test]
    async fn messages_saved_before_timers_get_them_from_presages_store() {
        let f = fixture().await;
        let them = Thread::Contact(aci(THEM).into());
        // 1..=9 were saved before Lunfa kept timers: plain in the app database.
        save_texts(&f.store, 1..=9).await;
        f.marks.raise(&them_chat(), 4).await.unwrap();
        let path = StoreFile::plain(f.path.clone());
        backfill(&f.store, &path, aci(ME), &f.marks, &f.db, true)
            .await
            .unwrap();
        // presage's store has their timers: 3 is ours, 4 theirs and read, 5 unread.
        let timed = |c: presage::libsignal_service::content::Content| {
            let mut c = c;
            if let ContentBody::DataMessage(d) = &mut c.body {
                d.expire_timer = Some(60);
            }
            c
        };
        let mut out = data("out", 3);
        out.expire_timer = Some(60);
        f.store
            .save_message(
                &them,
                content_to(aci(ME), aci(THEM), ContentBody::DataMessage(out)),
            )
            .await
            .unwrap();
        for i in [4, 5] {
            let c = timed(content(aci(THEM), ContentBody::DataMessage(data("in", i))));
            f.store.save_message(&them, c).await.unwrap();
        }
        // Deleted here (or never copied): the repair doesn't bring it back.
        let c = timed(content(aci(THEM), ContentBody::DataMessage(data("in", 10))));
        f.store.save_message(&them, c).await.unwrap();

        let timed = crate::expire::repair_timers(&f.store, &path, aci(ME), &f.marks, &f.db)
            .await
            .unwrap();
        assert_eq!(timed, 3);
        let messages = all(&f.db).await;
        assert_eq!(messages.len(), 9, "nothing new copied");
        let at = |t: u64| messages.iter().find(|m| m.sent_at_ms == t).unwrap();
        assert_eq!(
            at(3).extras.expires_at_ms,
            Some(60_003),
            "ours: from when sent"
        );
        assert!(at(4).extras.expires_at_ms.is_some(), "read: started");
        assert_eq!(at(5).extras.expire_timer_s, Some(60));
        assert_eq!(at(5).extras.expires_at_ms, None, "unread: waits");
        assert_eq!(at(6).extras.expire_timer_s, None);
        f.close().await;
    }

    #[tokio::test]
    async fn an_interrupted_first_copy_is_finished_by_a_full_run() {
        let f = fixture().await;
        save_texts(&f.store, 1..=450).await;
        // Only the newest page made it before the process stopped.
        let (newest, _) = history::texts_before(
            &f.store,
            &Thread::Contact(aci(THEM).into()),
            aci(ME),
            None,
            200,
        )
        .await
        .unwrap();
        let mut names = history::Names::default();
        save_chat(&f.db, &f.store, &Chat::Direct(aci(THEM).into()))
            .await
            .unwrap();
        for text in &newest {
            save_text(&f.db, &f.store, &mut names, text).await.unwrap();
        }
        // No marker yet, so the next run is full and copies the rest.
        let done = backfill(
            &f.store,
            &StoreFile::plain(f.path.clone()),
            aci(ME),
            &f.marks,
            &f.db,
            true,
        )
        .await
        .unwrap();
        assert_eq!(done.inserted, 250);
        assert_eq!(all(&f.db).await.len(), 450);
        f.close().await;
    }

    #[tokio::test]
    async fn a_live_photo_is_saved_with_its_pointer_after_its_message() {
        let f = fixture().await;
        let mut names = history::Names::default();
        let mut d = data("", 1000);
        d.body = None;
        d.attachments = vec![crate::convert::tests::photo_pointer()];
        let photo =
            convert::text(&content(aci(THEM), ContentBody::DataMessage(d)), aci(ME)).unwrap();
        // The UI's message lands first, without pointers; the text fills them in.
        let shown = history::message(&f.store, &mut names, aci(ME), photo.clone())
            .await
            .unwrap();
        assert_eq!(shown.attachments.len(), 1);
        message(&f.db, &f.store, aci(ME), &shown).await.unwrap();
        save_text(&f.db, &f.store, &mut names, &photo)
            .await
            .unwrap();

        let id = lunfa_core::AttachmentId::try_from("0").unwrap();
        let stored =
            f.db.attachment(&them_chat(), &shown.id, &id)
                .await
                .unwrap()
                .unwrap();
        assert_eq!(stored.summary.content_type, "image/jpeg");
        assert_eq!(stored.pointer, Some(photo.attachments[0].pointer.clone()));
        let row = f.db.chat(&them_chat()).await.unwrap().unwrap();
        assert_eq!(row.last_message_preview.as_deref(), Some("Photo"));
        f.close().await;
    }

    #[tokio::test]
    async fn sent_files_are_saved_ready_with_their_pointers_and_pushed_as_sent() {
        let f = fixture().await;
        let mut names = history::Names::default();
        let mut d = data("asado", 2000);
        d.attachments = vec![crate::convert::tests::photo_pointer()];
        let sent = convert::text(
            &content_to(aci(ME), aci(THEM), ContentBody::DataMessage(d)),
            aci(ME),
        )
        .unwrap();
        assert!(sent.from_me);
        let (tx, mut rx) = mpsc::channel(4);
        let account = AccountId::try_from("acc-1").unwrap();
        sent_files(&f.db, &f.store, &mut names, &tx, &account, &sent, None)
            .await
            .unwrap();

        let Some(Update::MessageUpdated { message, .. }) = rx.recv().await else {
            panic!("pushed");
        };
        assert_eq!(message.status, Some(MessageStatus::Sent));
        assert_eq!(message.text, "asado");
        assert_eq!(message.attachments.len(), 1);
        assert_eq!(message.attachments[0].state, AttachmentState::Ready);
        let stored =
            f.db.attachment(&them_chat(), &message.id, &message.attachments[0].id)
                .await
                .unwrap()
                .unwrap();
        assert_eq!(stored.pointer, Some(sent.attachments[0].pointer.clone()));
        f.close().await;
    }

    #[tokio::test]
    async fn sent_files_say_whom_in_the_group_they_reached() {
        let f = fixture().await;
        let mut names = history::Names::default();
        let mut d = data("asado", 2000);
        d.attachments = vec![crate::convert::tests::photo_pointer()];
        let sent = convert::text(
            &content_to(aci(ME), aci(THEM), ContentBody::DataMessage(d)),
            aci(ME),
        )
        .unwrap();
        let (tx, mut rx) = mpsc::channel(4);
        let account = AccountId::try_from("acc-1").unwrap();
        let them = recipient_id(aci(THEM).into()).unwrap();
        let other = recipient_id(aci(ME).into()).unwrap();
        let rows = [(them, true), (other, false)];
        sent_files(
            &f.db,
            &f.store,
            &mut names,
            &tx,
            &account,
            &sent,
            Some(&rows),
        )
        .await
        .unwrap();
        let Some(Update::MessageUpdated { message, .. }) = rx.recv().await else {
            panic!("pushed");
        };
        let delivery = message.extras.group_delivery.expect("delivery");
        assert_eq!((delivery.sent, delivery.total), (1, 2));
        assert_eq!(delivery.failed.len(), 1);
        f.close().await;
    }

    #[tokio::test]
    async fn files_being_sent_are_kept_and_cut_off_ones_turn_failed() {
        let f = fixture().await;
        let mut names = history::Names::default();
        let mut d = data("asado", 2000);
        d.attachments = vec![crate::convert::tests::photo_pointer()];
        let sent = convert::text(
            &content_to(aci(ME), aci(THEM), ContentBody::DataMessage(d)),
            aci(ME),
        )
        .unwrap();
        let id = sent.id().unwrap();
        let mut sending = sent.clone();
        for a in &mut sending.attachments {
            a.pointer = Vec::new();
        }
        // Saved before the upload: sending, the attachment known, no pointer yet.
        sending_files(&f.db, &f.store, &sending).await.unwrap();
        let page = all(&f.db).await;
        assert_eq!(page[0].status, Some(MessageStatus::Sending));
        assert_eq!(page[0].attachments.len(), 1);
        let att = page[0].attachments[0].id.clone();
        let stored =
            f.db.attachment(&them_chat(), &id, &att)
                .await
                .unwrap()
                .unwrap();
        assert_eq!(stored.pointer, None);

        // It went: the same row gets its pointer and turns sent.
        let (tx, mut rx) = mpsc::channel(4);
        let account = AccountId::try_from("acc-1").unwrap();
        sent_files(&f.db, &f.store, &mut names, &tx, &account, &sent, None)
            .await
            .unwrap();
        let Some(Update::MessageUpdated { message, .. }) = rx.recv().await else {
            panic!("pushed");
        };
        assert_eq!(message.status, Some(MessageStatus::Sent));
        assert_eq!(message.attachments.len(), 1);
        let stored =
            f.db.attachment(&them_chat(), &id, &att)
                .await
                .unwrap()
                .unwrap();
        assert_eq!(stored.pointer, Some(sent.attachments[0].pointer.clone()));

        // Another one was cut off by a quit: at the next start it reads failed.
        let mut other = sending.clone();
        other.sent_at_ms = 3000;
        sending_files(&f.db, &f.store, &other).await.unwrap();
        assert_eq!(f.db.fail_unfinished_sends(4000).await.unwrap(), 1);
        let page = all(&f.db).await;
        let at = |t: u64| page.iter().find(|m| m.sent_at_ms == t).unwrap().status;
        assert_eq!(at(3000), Some(MessageStatus::Failed));
        assert_eq!(at(2000), Some(MessageStatus::Sent), "a sent one stays sent");
        // Sends of this run are left alone.
        let mut newer = sending;
        newer.sent_at_ms = 5000;
        sending_files(&f.db, &f.store, &newer).await.unwrap();
        assert_eq!(f.db.fail_unfinished_sends(4000).await.unwrap(), 0);
        f.close().await;
    }

    #[tokio::test]
    async fn live_messages_their_chat_and_receipts_are_saved() {
        let f = fixture().await;
        let them: ServiceId = aci(THEM).into();
        let received = Message {
            id: convert::message_id(1000, &them).unwrap(),
            chat: them_chat(),
            from_me: false,
            sender_name: Some("Ana".into()),
            text: "hola".into(),
            sent_at_ms: 1000,
            status: None,
            attachments: Vec::new(),
            extras: MessageExtras::default(),
        };
        // The chat is not saved yet: the message brings it.
        message(&f.db, &f.store, aci(ME), &received).await.unwrap();
        let sent = Message {
            id: convert::message_id(2000, &aci(ME).into()).unwrap(),
            from_me: true,
            sender_name: None,
            text: "dale".into(),
            sent_at_ms: 2000,
            status: Some(MessageStatus::Sent),
            ..received.clone()
        };
        message(&f.db, &f.store, aci(ME), &sent).await.unwrap();
        let delivered = Message {
            status: Some(MessageStatus::Delivered),
            ..sent.clone()
        };
        message(&f.db, &f.store, aci(ME), &delivered).await.unwrap();

        let got = all(&f.db).await;
        let rows: Vec<_> = got
            .iter()
            .map(|m| (m.text.as_str(), m.sender_name.as_deref(), m.status))
            .collect();
        assert_eq!(
            rows,
            [
                ("hola", Some("Ana"), None),
                ("dale", None, Some(MessageStatus::Delivered)),
            ]
        );

        // A chat-list update brings the read mark along.
        f.marks.raise(&them_chat(), 1000).await.unwrap();
        let row = f.db.chats().await.unwrap().remove(0);
        assert_eq!(row.unread_count, 1);
        chat(&f.db, &f.marks, &row).await.unwrap();
        assert_eq!(f.db.chats().await.unwrap().remove(0).unread_count, 0);
        f.close().await;
    }

    #[test]
    fn the_author_comes_back_out_of_a_message_id() {
        let them: ServiceId = aci(THEM).into();
        let id = convert::message_id(42, &them).unwrap();
        assert_eq!(convert::message_author(&id), Some(them));
        assert_eq!(
            convert::message_author(&MessageId::try_from("42:nobody").unwrap()),
            None
        );
    }

    #[tokio::test]
    async fn replies_reactions_edits_and_deletes_reach_the_database() {
        let f = fixture().await;
        f.db.set_me(&recipient_id(ServiceId::from(aci(ME))).unwrap())
            .await
            .unwrap();
        let mut names = history::Names::default();
        let text = |c| convert::text(&c, aci(ME)).unwrap();

        // An edit that arrives before its message waits for it.
        let edit = convert::change(
            &content(
                aci(THEM),
                ContentBody::EditMessage(presage::proto::EditMessage {
                    target_sent_timestamp: Some(10),
                    data_message: Some(data("hola, ¿vamos?", 15)),
                }),
            ),
            aci(ME),
        )
        .unwrap();
        let target = edit.target().unwrap();
        assert!(!apply_change(&f.db, &target, &edit).await.unwrap(), "waits");

        let first = text(content(
            aci(THEM),
            ContentBody::DataMessage(data("hola", 10)),
        ));
        save_chat(&f.db, &f.store, &first.chat).await.unwrap();
        save_text(&f.db, &f.store, &mut names, &first)
            .await
            .unwrap();

        let mut reply = data("sí", 20);
        reply.quote = Some(presage::proto::data_message::Quote {
            id: Some(10),
            author_aci: Some(aci(THEM).service_id_string()),
            text: Some("hola".into()),
            ..Default::default()
        });
        let reply = text(content_to(
            aci(ME),
            aci(THEM),
            ContentBody::DataMessage(reply),
        ));
        save_text(&f.db, &f.store, &mut names, &reply)
            .await
            .unwrap();

        let mut like = data("", 30);
        like.body = None;
        like.reaction = Some(presage::proto::data_message::Reaction {
            emoji: Some("👍".into()),
            target_author_aci: Some(aci(THEM).service_id_string()),
            target_sent_timestamp: Some(10),
            ..Default::default()
        });
        let like = convert::change(
            &content(aci(ME), convert::tests::sent_sync(Some(aci(THEM)), like)),
            aci(ME),
        )
        .unwrap();
        assert!(apply_change(&f.db, &target, &like).await.unwrap());

        let page =
            f.db.messages(&them_chat(), None, 10)
                .await
                .unwrap()
                .messages;
        assert_eq!(
            page[0].text, "hola, ¿vamos?",
            "the waiting edit was applied"
        );
        assert_eq!(page[0].extras.edited_at_ms, Some(15));
        let reaction = &page[0].extras.reactions[0];
        assert!(reaction.from_me && reaction.emoji == "👍");
        let quote = page[1].extras.quote.as_ref().unwrap();
        assert_eq!(quote.message.as_ref(), Some(&target));

        let mut gone = data("", 40);
        gone.body = None;
        gone.delete = Some(presage::proto::data_message::Delete {
            target_sent_timestamp: Some(10),
        });
        let gone =
            convert::change(&content(aci(THEM), ContentBody::DataMessage(gone)), aci(ME)).unwrap();
        assert!(apply_change(&f.db, &target, &gone).await.unwrap());
        let deleted = f.db.message(&target).await.unwrap().unwrap();
        assert!(deleted.extras.deleted && deleted.text.is_empty());
        assert!(deleted.extras.reactions.is_empty());
        assert_eq!(deleted.chat, them_chat());
        f.close().await;
    }

    #[tokio::test]
    async fn a_group_call_keeps_one_row_however_many_join() {
        let f = fixture().await;
        let mut names = history::Names::default();
        let update = |from: Aci, era: &str, ms: u64| {
            let mut d = data("", ms);
            d.body = None;
            d.group_v2 = Some(presage::proto::GroupContextV2 {
                master_key: Some(vec![7; 32]),
                revision: Some(1),
                group_change: None,
            });
            d.group_call_update = Some(presage::proto::data_message::GroupCallUpdate {
                era_id: Some(era.to_owned()),
            });
            convert::text(&content(from, ContentBody::DataMessage(d)), aci(ME)).unwrap()
        };
        // They start one and we join; then we start another.
        let first = update(aci(THEM), "era-1", 70);
        let joined = update(aci(ME), "era-1", 71);
        let ours = update(aci(ME), "era-2", 72);
        save_chat(&f.db, &f.store, &first.chat).await.unwrap();
        for text in [&first, &joined, &ours, &first] {
            save_text(&f.db, &f.store, &mut names, text).await.unwrap();
        }
        let chat = first.chat.id().unwrap();
        let rows: Vec<_> =
            f.db.messages(&chat, None, 10)
                .await
                .unwrap()
                .messages
                .into_iter()
                .map(|m| (m.text, m.from_me))
                .collect();
        assert_eq!(
            rows,
            [
                ("Someone started a group call".to_owned(), false),
                (convert::GROUP_CALL_WE_JOINED.to_owned(), true),
            ]
        );
        assert_eq!(f.db.group_call(&chat, "era-1").await.unwrap(), first.id());
        // Our phone's call events name it by RingRTC's id for the era.
        let by_id =
            f.db.group_call_by_id(&chat, convert::group_call_id("era-1"));
        assert_eq!(by_id.await.unwrap(), first.id());

        // Deleted from our phone's call history: the row goes, and a late update for the
        // same call doesn't bring it back.
        let (tx, mut rx) = mpsc::channel(8);
        let account = AccountId::try_from("acc-1").unwrap();
        let deleted = convert::GroupCallSynced {
            chat: chat.clone(),
            call_id: convert::group_call_id("era-1"),
            deleted: true,
        };
        group_call_synced(&f.db, &tx, &account, &deleted)
            .await
            .unwrap();
        assert!(matches!(
            rx.try_recv(),
            Ok(Update::MessageRemoved { message, .. }) if Some(message.clone()) == first.id()
        ));
        save_text(&f.db, &f.store, &mut names, &update(aci(THEM), "era-1", 80))
            .await
            .unwrap();
        let left: Vec<_> =
            f.db.messages(&chat, None, 10)
                .await
                .unwrap()
                .messages
                .into_iter()
                .map(|m| m.text)
                .collect();
        assert_eq!(left, [convert::GROUP_CALL_WE_JOINED.to_owned()]);
        f.close().await;
    }

    #[tokio::test]
    async fn a_call_row_says_missed_or_declined_once_the_call_ends() {
        use crate::convert::tests::{at, hangup, offer};
        use presage::proto::call_message::hangup::Type as Hangup;
        let f = fixture().await;
        let mut names = history::Names::default();
        let mut ringing = Ringing::default();
        let ring = |ms, video| at(content(aci(THEM), offer(video)), ms);
        let signal = |c: &presage::libsignal_service::content::Content| {
            convert::call_signal(c, aci(ME)).unwrap()
        };

        let call = ring(40, true);
        let row = convert::text(&call, aci(ME)).unwrap();
        save_chat(&f.db, &f.store, &row.chat).await.unwrap();
        save_text(&f.db, &f.store, &mut names, &row).await.unwrap();
        let row = row.id().unwrap();
        assert_eq!(
            call_news(&f.db, &mut ringing, signal(&call)).await.unwrap(),
            None
        );

        // An ending for a call we never saw ring changes nothing.
        let mut other = signal(&at(content(aci(THEM), hangup(Hangup::HangupNormal)), 45));
        other.call_id = 8;
        assert_eq!(call_news(&f.db, &mut ringing, other).await.unwrap(), None);

        let gave_up = signal(&at(content(aci(THEM), hangup(Hangup::HangupNormal)), 50));
        assert_eq!(
            call_news(&f.db, &mut ringing, gave_up).await.unwrap(),
            Some(row.clone())
        );
        let saved = f.db.message(&row).await.unwrap().unwrap();
        assert_eq!(saved.text, convert::MISSED_VIDEO_CALL);
        assert_eq!(saved.extras.kind, lunfa_core::MessageKind::Call);
        assert_eq!(
            call_news(&f.db, &mut ringing, gave_up).await.unwrap(),
            None,
            "only the first ending counts"
        );

        // Answered on the phone: the caller's later hangup doesn't make it missed.
        let call = ring(60, false);
        let answered = convert::text(&call, aci(ME)).unwrap();
        save_text(&f.db, &f.store, &mut names, &answered)
            .await
            .unwrap();
        call_news(&f.db, &mut ringing, signal(&call)).await.unwrap();
        let accepted = signal(&at(content(aci(THEM), hangup(Hangup::HangupAccepted)), 70));
        assert_eq!(
            call_news(&f.db, &mut ringing, accepted).await.unwrap(),
            None
        );
        assert_eq!(call_news(&f.db, &mut ringing, gave_up).await.unwrap(), None);
        let answered =
            f.db.message(&answered.id().unwrap())
                .await
                .unwrap()
                .unwrap();
        assert_eq!(answered.text, convert::INCOMING_VOICE_CALL);

        f.close().await;
    }
}
