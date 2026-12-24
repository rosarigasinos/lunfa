//! Disappearing messages (#38): once the core has deleted expired messages from the app
//! database, the copies this backend keeps go too: presage's store and the decrypted
//! attachment bytes in memory.

use lunfa_core::db::AppDb;
use lunfa_core::{AccountId, BackendError, ChatId, MessageId};
use presage::libsignal_service::protocol::Aci;
use presage::store::{ContentsStore as _, Thread};
use presage_store_sqlite::SqliteStore;

use crate::marks::Marks;
use crate::store_file::StoreFile;
use crate::{PresageBackend, convert, history};

impl PresageBackend {
    /// Drops this backend's copies of messages ([`lunfa_core::Backend::forget_messages`]).
    pub(crate) async fn forget_expired(
        &self,
        account: &AccountId,
        messages: &[(ChatId, MessageId)],
    ) {
        self.attachment_cache
            .borrow_mut()
            .forget(account, |id| messages.iter().any(|(_, gone)| gone == id));
        let live = match self.live(account).await {
            Ok(Some(live)) => live,
            Ok(None) => return,
            Err(err) => {
                tracing::warn!(%account, error = %err, "could not open the store to delete disappearing messages");
                return;
            }
        };
        let mut store = live.store().clone();
        let mut threads: Vec<(&ChatId, Option<Thread>)> = Vec::new();
        let mut failed = 0_usize;
        for (chat, id) in messages {
            let thread = match threads.iter().find(|(c, _)| *c == chat) {
                Some((_, thread)) => thread.clone(),
                None => {
                    let thread = live.resolve(chat).await.ok().map(|(_, thread)| thread);
                    threads.push((chat, thread.clone()));
                    thread
                }
            };
            let (Some(thread), Some(time)) = (thread, convert::message_time(id)) else {
                continue;
            };
            // presage finds a message by its time in the thread alone, with no sender: in
            // a group, another member's message sent in the same millisecond goes too.
            // Rare enough to accept.
            if store.delete_message(&thread, time).await.is_err() {
                failed += 1;
            }
        }
        if failed > 0 {
            tracing::warn!(%account, failed, "could not delete some disappearing messages from the store");
        }
    }
}

/// Gives the messages saved before timers were kept (before #38) their timers, once per
/// account: every disappearing message in presage's store that the app database holds.
/// Ours then expire from when we sent them, so most go at the next sweep; read ones
/// from others get their whole timer from now, unread ones once read. Messages the app
/// database no longer holds (deleted for us) are not brought back.
///
/// # Errors
///
/// [`BackendError`] if presage's store or the database cannot be read or written. The
/// caller keeps no marker then, and the next start tries again.
pub(crate) async fn repair_timers(
    store: &SqliteStore,
    store_path: &StoreFile,
    me: Aci,
    marks: &Marks,
    db: &AppDb,
) -> Result<u64, BackendError> {
    let failed = |err: lunfa_core::db::DbError| {
        BackendError::new(format!("could not save to the app database: {err}"))
    };
    let mut timed = 0_u64;
    for thread in history::threads(store_path).await? {
        let chat = convert::chat_of_thread(&thread, me);
        let Some(chat_id) = chat.id() else { continue };
        let mut before = None;
        loop {
            let (texts, has_more) =
                history::texts_before(store, &thread, me, before, REPAIR_PAGE).await?;
            for text in &texts {
                let (Some(timer), Some(id)) = (text.expire_timer_s, text.id()) else {
                    continue;
                };
                if db.set_expire_timer(&id, timer).await.map_err(failed)? {
                    timed = timed.saturating_add(1);
                }
            }
            if !has_more {
                break;
            }
            before = texts.first().map(|t| t.sent_at_ms);
        }
        // Starts the timers of the messages already read.
        let mark = marks.get(&chat_id).await?;
        if mark > 0 {
            db.mark_read(&chat_id, mark).await.map_err(failed)?;
        }
    }
    Ok(timed)
}

const REPAIR_PAGE: usize = 200;
