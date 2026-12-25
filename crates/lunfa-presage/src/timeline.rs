//! The chat list and each chat's messages: from the app database once it holds
//! everything, from presage's store until then.

use lunfa_core::db::AppDb;
use lunfa_core::{AccountId, BackendError, ChatId, ChatSummary, MessageId, MessagePage, NewerPage};

use crate::accounts::slot_number;

use crate::convert::{self, Chat, Target};
use crate::live::Handle;
use crate::{PresageBackend, history};

impl PresageBackend {
    /// The chat list ([`lunfa_core::Backend::chats`]).
    pub(crate) async fn chat_list(
        &self,
        account: &AccountId,
    ) -> Result<Vec<ChatSummary>, BackendError> {
        if let Some(db) = self.readable_db(account) {
            return db.chats().await.map_err(read_failed);
        }
        let live = self.linked(account).await?;
        let newest = history::newest_texts(live.store(), &live.store_path, live.me).await?;
        let mut rows = Vec::with_capacity(newest.len());
        for (chat, text) in &newest {
            let unread = live.unread(chat).await?;
            if let Some(mut row) = history::chat_row(live.store(), chat, text, unread).await {
                live.fill_local(&mut row).await;
                rows.push(row);
            }
        }
        Ok(rows)
    }

    /// A page of a chat's messages ([`lunfa_core::Backend::messages`]).
    pub(crate) async fn message_page(
        &self,
        account: &AccountId,
        chat: &ChatId,
        before: Option<&MessageId>,
        limit: u32,
    ) -> Result<MessagePage, BackendError> {
        if let Some(db) = self.readable_db(account) {
            return db.messages(chat, before, limit).await.map_err(read_failed);
        }
        let live = self.linked(account).await?;
        let (_, thread) = live.resolve(chat).await?;
        let before_time = match before {
            None => None,
            Some(id) => Some(live.check_message(&thread, chat, id).await?),
        };
        let want = usize::try_from(limit).unwrap_or(usize::MAX);
        let (texts, has_more) =
            history::texts_before(live.store(), &thread, live.me, before_time, want).await?;
        let mut names = history::Names::default();
        let mut messages = Vec::with_capacity(texts.len());
        for text in texts {
            if let Some(message) = history::message(live.store(), &mut names, live.me, text).await {
                messages.push(message);
            }
        }
        Ok(MessagePage { messages, has_more })
    }
    /// A chat's messages from one on, going newer ([`lunfa_core::Backend::messages_from`]):
    /// from the app database only. Until its first full copy finishes, presage's store
    /// has no index by time to page forward on, so this answers `unsupported` then.
    pub(crate) async fn message_page_from(
        &self,
        account: &AccountId,
        chat: &ChatId,
        from: &MessageId,
        limit: u32,
    ) -> Result<NewerPage, BackendError> {
        if let Some(db) = self.readable_db(account) {
            return db
                .messages_from(chat, from, limit)
                .await
                .map_err(read_failed);
        }
        self.linked(account).await?;
        Err(BackendError::unsupported(
            "newer messages load once the app database holds this account's history; \
             try again in a moment",
        ))
    }
}

impl PresageBackend {
    /// The app database for a chat's local state: attached, but not necessarily holding
    /// everything yet ([`Self::readable_db`]).
    fn local_db(&self, account: &AccountId) -> Result<AppDb, BackendError> {
        if slot_number(account).is_none() {
            return Err(BackendError::not_found(format!("no account {account}")));
        }
        self.app_db_watch(account).borrow().clone().ok_or_else(|| {
            BackendError::new("the account's database is not open yet; try again in a moment")
        })
    }

    /// Keeps a chat's draft ([`lunfa_core::Backend::set_draft`]).
    pub(crate) async fn save_draft(
        &self,
        account: &AccountId,
        chat: &ChatId,
        text: Option<&str>,
    ) -> Result<(), BackendError> {
        self.local_db(account)?
            .set_draft(chat, text)
            .await
            .map_err(read_failed)
    }

    /// Keeps a chat's scroll anchor ([`lunfa_core::Backend::set_scroll_anchor`]).
    pub(crate) async fn save_scroll_anchor(
        &self,
        account: &AccountId,
        chat: &ChatId,
        anchor: Option<(&MessageId, i32)>,
    ) -> Result<(), BackendError> {
        self.local_db(account)?
            .set_scroll_anchor(chat, anchor)
            .await
            .map_err(read_failed)
    }
}

impl Handle {
    /// Fills in what the app database keeps for a row built from presage's store, which
    /// doesn't: the mute, the draft and the scroll anchor. Left empty before the database
    /// is attached, or if it can't be read (logged).
    pub(crate) async fn fill_local(&self, row: &mut ChatSummary) {
        // Whether we may write in a group (#255) is in presage's store: kept in the app
        // database too, so its chat list says it.
        let group = match convert::parse_chat(&row.id) {
            Some(Target::Group(id)) => crate::send::group_key(self.store(), id).await,
            _ => None,
        };
        if let Some(key) = group {
            row.send_blocked = crate::send::send_blocked(self.store(), self.me, key).await;
        }
        let Some(db) = self.app_db.borrow().clone() else {
            return;
        };
        if group.is_some()
            && let Err(err) = db.set_send_blocked(&row.id, row.send_blocked).await
        {
            tracing::warn!(error = %err, "could not save whether we may write in a group");
        }
        match db.local_state(&row.id).await {
            Ok(state) => state.fill(row),
            Err(err) => tracing::warn!(error = %err, "could not read a chat's local state"),
        }
    }

    /// How many texts from others in `chat` are newer than its read mark.
    pub(crate) async fn unread(&self, chat: &Chat) -> Result<u32, BackendError> {
        let Some(id) = chat.id() else {
            return Ok(0);
        };
        let mark = self.marks.get(&id).await?;
        history::unread(self.store(), &chat.thread(self.me), self.me, mark).await
    }

    /// The chat's list row as it is now; `None` if it holds no text.
    pub(crate) async fn row(&self, chat: &Chat) -> Result<Option<ChatSummary>, BackendError> {
        let (mut newest, _) =
            history::texts_before(self.store(), &chat.thread(self.me), self.me, None, 1).await?;
        let Some(newest) = newest.pop() else {
            return Ok(None);
        };
        let unread = self.unread(chat).await?;
        let mut row = history::chat_row(self.store(), chat, &newest, unread).await;
        if let Some(row) = &mut row {
            self.fill_local(row).await;
        }
        Ok(row)
    }
}

/// A failed read from the app database, as the core reports it.
pub(crate) fn read_failed(err: lunfa_core::db::DbError) -> BackendError {
    match err {
        lunfa_core::db::DbError::NotFound(what) => {
            BackendError::not_found(format!("no such {what}"))
        }
        other => BackendError::new(format!("could not read the app database: {other}")),
    }
}
