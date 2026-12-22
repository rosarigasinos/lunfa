//! The chat list and each chat's messages: from the app database once it holds
//! everything, from presage's store until then.

use lunfa_core::{AccountId, BackendError, ChatId, ChatSummary, MessageId, MessagePage, NewerPage};

use crate::convert::Chat;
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
                row.muted_until_ms = live.muted_until(&row.id).await;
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

impl Handle {
    /// Until when `chat` is muted, from the app database (presage's store doesn't keep
    /// mutes). `None` before the database is attached, or if it can't be read (logged).
    pub(crate) async fn muted_until(&self, chat: &ChatId) -> Option<u64> {
        let db = self.app_db.borrow().clone()?;
        match db.muted_until(chat).await {
            Ok(until) => until,
            Err(err) => {
                tracing::warn!(error = %err, "could not read whether a chat is muted");
                None
            }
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
            row.muted_until_ms = self.muted_until(&row.id).await;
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
