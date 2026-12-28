//! Writing to the app database (#30, write half): what the Link & Sync importer (#31),
//! received messages and our own sends call to keep chats and messages on disk.
//!
//! Rules every method keeps, so callers don't have to:
//!
//! - **Merge, never duplicate** (`SPEC.md`). A message is (author, sent time). Saving one
//!   that is already there only fills its gaps: a missing body, a missing or older status,
//!   attachments if it had none. It never overwrites what is there, so an import can't
//!   undo what this device saw live, and running an import twice changes nothing.
//! - **Marks only move forward.** A chat's read mark, its last activity, a message's
//!   delivery status and a person's reaction (removals included) never go back to an
//!   older value, so events that arrive out of order (a read sync before the message,
//!   say) can't lose state.
//! - **One step, one transaction.** A message and its attachments land together or not at
//!   all.
//! - **Nothing is logged.** Bodies, names, attachment pointers and recipient ids stay out
//!   of logs and `Debug` output.
//!
//! - **Changes wait for their message** (#32, `SPEC.md` Receiving). A reaction, edit or
//!   delete for a message not saved yet is kept in `pending_changes` and applied when the
//!   message is saved. Only a message's author may edit or delete it. A change that
//!   waited [`PENDING_CHANGE_MAX_AGE_MS`] is dropped ([`AppDb::drop_stale_changes`]).
//!
//! Reading back (the chat list and timeline) is in `read.rs`.

use std::fmt;

use sqlx::sqlite::SqliteConnection;
use sqlx::{Connection as _, Sqlite, Transaction};

use super::{AppDb, DbError};

/// How long a reaction, edit or delete waits for a message not saved yet before
/// [`AppDb::drop_stale_changes`] drops it: 30 days. Long enough for a Link & Sync import
/// that resumes days later to bring the message; a change older than that waits for a
/// message that won't come.
pub const PENDING_CHANGE_MAX_AGE_MS: u64 = 30 * 24 * 60 * 60 * 1000;
use crate::chat::{
    AttachmentState, ChatId, ChatKind, InvalidId, MessageId, MessageKind, MessageStatus,
    check_opaque,
};

/// A person or group as the app database names them: `aci:<uuid>`, `pni:<uuid>` or
/// `group:<id>`, as the backend makes them. Never a phone number.
///
/// Not part of the UI contract: the UI sees names, not recipient ids.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct RecipientId(String);

impl RecipientId {
    /// The id as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<&str> for RecipientId {
    type Error = InvalidId;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        check_opaque(value)?;
        Ok(Self(value.to_owned()))
    }
}

impl fmt::Debug for RecipientId {
    // A recipient id is a Signal ACI: it identifies a person, so it is not printed.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RecipientId(..)")
    }
}

/// A chat to save: created if new, its title updated if not.
#[derive(Clone, PartialEq, Eq)]
pub struct NewChat {
    /// The chat.
    pub id: ChatId,
    /// What kind of chat. Kept from the first save: a chat id never changes kind.
    pub kind: ChatKind,
    /// The name to show.
    pub title: String,
}

impl fmt::Debug for NewChat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewChat")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

/// A message to save, with what the timeline needs and the author's id, which
/// [`Message`](crate::Message) leaves out.
#[derive(Clone, PartialEq, Eq)]
pub struct NewMessage {
    /// The message.
    pub id: MessageId,
    /// Its chat, which must be saved first ([`AppDb::save_chat`]).
    pub chat: ChatId,
    /// Who sent it, ourselves included.
    pub author: RecipientId,
    /// True if we sent it (from this device or another of ours).
    pub from_me: bool,
    /// When it was sent (the sender's clock, ms since the epoch).
    pub sent_at_ms: u64,
    /// When this device got it, or imported it (ms since the epoch).
    pub received_at_ms: u64,
    /// The text, or the caption of its attachments; `None` if it has none.
    pub body: Option<String>,
    /// For our own messages: how far it got, if known. Must be `None` for others'.
    pub status: Option<MessageStatus>,
    /// Its attachments, in the sender's order.
    pub attachments: Vec<NewAttachment>,
    /// Its kind, quote and mentions (#32). The default is a plain message.
    pub extras: NewExtras,
}

/// What a [`NewMessage`] carries beyond text and attachments (#32).
#[derive(Clone, Default, PartialEq, Eq)]
pub struct NewExtras {
    /// What kind of message.
    pub kind: MessageKind,
    /// The message it replies to.
    pub quote: Option<NewQuote>,
    /// The @mentions in its body.
    pub mentions: Vec<NewMention>,
    /// A disappearing message's timer, in seconds (#38). Ours start at once; someone
    /// else's when the chat is read up to them ([`AppDb::mark_read`]).
    pub expire_timer_s: Option<u32>,
    /// View-once media (#38).
    pub view_once: bool,
    /// View-once media already opened, or ours: saved without its attachments.
    pub viewed: bool,
}

/// The message a [`NewMessage`] replies to, as the reply describes it.
#[derive(Clone, PartialEq, Eq)]
pub struct NewQuote {
    /// Who wrote the quoted message, if the reply says.
    pub author: Option<RecipientId>,
    /// When it was sent: with `author`, its identity.
    pub sent_at_ms: u64,
    /// Its text as quoted.
    pub text: String,
    /// Whether it had attachments.
    pub has_attachments: bool,
}

/// An @mention in a body, by UTF-16 range.
#[derive(Clone, PartialEq, Eq)]
pub struct NewMention {
    /// Where it starts, in UTF-16 code units.
    pub start: u32,
    /// How long, in UTF-16 code units.
    pub length: u32,
    /// Who is mentioned.
    pub recipient: RecipientId,
}

/// What a change to another message did: [`AppDb::edit_message`],
/// [`AppDb::delete_message`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// The message changed.
    Applied,
    /// The message is not saved yet: the change waits for it.
    Pending,
    /// Nothing to do: someone other than the author, a newer change is there, or the
    /// message is deleted.
    Ignored,
}

impl fmt::Debug for NewExtras {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewExtras")
            .field("kind", &self.kind)
            .field("quote", &self.quote.is_some())
            .field("mentions", &self.mentions.len())
            .field("expire_timer_s", &self.expire_timer_s)
            .finish()
    }
}

impl fmt::Debug for NewQuote {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewQuote")
            .field("sent_at_ms", &self.sent_at_ms)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for NewMention {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewMention")
            .field("start", &self.start)
            .field("length", &self.length)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for NewMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewMessage")
            .field("id", &self.id)
            .field("chat", &self.chat)
            .field("from_me", &self.from_me)
            .field("sent_at_ms", &self.sent_at_ms)
            .field("status", &self.status)
            .field("attachments", &self.attachments.len())
            .finish_non_exhaustive()
    }
}

/// One attachment of a [`NewMessage`].
#[derive(Clone, PartialEq, Eq)]
pub struct NewAttachment {
    /// Its MIME type as the sender gave it.
    pub content_type: String,
    /// The size of the whole file, in bytes.
    pub size_bytes: u64,
    /// For images and videos: the size in pixels, if given.
    pub width: Option<u32>,
    /// For images and videos: the size in pixels, if given.
    pub height: Option<u32>,
    /// A blurhash to draw while it loads, if given.
    pub blurhash: Option<String>,
    /// The file name, for files only (never for images or voice notes, #61).
    pub file_name: Option<String>,
    /// True for a voice note.
    pub voice_note: bool,
    /// True for a GIF (a short silent MP4).
    pub gif: bool,
    /// Whether the bytes are here yet.
    pub state: AttachmentState,
    /// What the backend needs to download it later, in the backend's own format (the
    /// presage backend: Signal's `AttachmentPointer` and how to check the bytes, as
    /// protobuf). Holds its key. `None` if it can't be downloaded.
    pub pointer: Option<Vec<u8>>,
}

impl fmt::Debug for NewAttachment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewAttachment")
            .field("content_type", &self.content_type)
            .field("size_bytes", &self.size_bytes)
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

/// What [`AppDb::save_message`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Saved {
    /// The message was new.
    Inserted,
    /// The message was already there (same author and sent time); only its gaps were
    /// filled, if it had any.
    Merged,
}

impl AppDb {
    /// Saves a chat: creates it, or updates the title of one already there.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be written.
    pub async fn save_chat(&self, chat: &NewChat) -> Result<(), DbError> {
        save_chat(&mut *self.pool.acquire().await?, chat).await
    }

    /// Saves which members our group message `message` reached (#255): `true` for each
    /// it reached. A retry passes the members it went to; the others keep their row.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] if the message is not saved; [`DbError::Sql`] if the
    /// database cannot be written.
    pub async fn set_group_delivery(
        &self,
        message: &MessageId,
        members: &[(RecipientId, bool)],
    ) -> Result<(), DbError> {
        let mut tx = self.pool.begin().await?;
        let seq: Option<i64> = sqlx::query_scalar("SELECT seq FROM messages WHERE id = ?")
            .bind(message.as_str())
            .fetch_optional(&mut *tx)
            .await?;
        let seq = seq.ok_or(DbError::NotFound("message"))?;
        for (recipient, delivered) in members {
            sqlx::query(
                "INSERT INTO group_delivery (message, recipient, delivered) VALUES (?, ?, ?) \
                 ON CONFLICT (message, recipient) DO UPDATE SET delivered = excluded.delivered",
            )
            .bind(seq)
            .bind(recipient.as_str())
            .bind(delivered)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Keeps whether only admins may send in the group `chat`, as the group server said
    /// (#255). Nothing for an unknown chat.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be written.
    pub async fn set_announcements_only(&self, chat: &ChatId, only: bool) -> Result<(), DbError> {
        sqlx::query("UPDATE chats SET announcements_only = ? WHERE id = ?")
            .bind(only)
            .bind(chat.as_str())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Whether only admins may send in the group `chat`, as last kept; `None` if never
    /// read.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be read.
    pub async fn announcements_only(&self, chat: &ChatId) -> Result<Option<bool>, DbError> {
        let only: Option<Option<bool>> =
            sqlx::query_scalar("SELECT announcements_only FROM chats WHERE id = ?")
                .bind(chat.as_str())
                .fetch_optional(&self.pool)
                .await?;
        Ok(only.flatten())
    }

    /// Saves why a group takes no messages from us (#255), or that it does (`None`).
    /// `true` if that changed, so the row is pushed again; `false` too for an unknown
    /// chat.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be written.
    pub async fn set_send_blocked(
        &self,
        chat: &ChatId,
        blocked: Option<crate::chat::SendBlocked>,
    ) -> Result<bool, DbError> {
        let done = sqlx::query(
            "UPDATE chats SET send_blocked = ?1 WHERE id = ?2 AND send_blocked IS NOT ?1",
        )
        .bind(blocked.map(crate::chat::SendBlocked::as_str))
        .bind(chat.as_str())
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected() > 0)
    }

    /// Saves the name to show for a person or group, replacing any older one.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be written.
    pub async fn save_recipient(&self, id: &RecipientId, name: &str) -> Result<(), DbError> {
        save_recipient(&mut *self.pool.acquire().await?, id, name).await
    }

    /// Saves a message and its attachments, or fills the gaps of the same message already
    /// there (see the module docs), and moves its chat's last activity up to it.
    ///
    /// # Errors
    ///
    /// - [`DbError::Invalid`] if a time or size does not fit the database, a message
    ///   from someone else has a status, or the same message is saved in another chat.
    /// - [`DbError::Sql`] if the chat is not saved yet, another message already has this
    ///   id, or the database cannot be written. Nothing is saved then.
    pub async fn save_message(&self, message: &NewMessage) -> Result<Saved, DbError> {
        save_message(&mut *self.pool.acquire().await?, message).await
    }
    /// Moves one of our messages' delivery status forward: sending, sent, delivered, read.
    /// `Failed` replaces only `Sending`; a failed message can be sent again (`Sending`) or
    /// turn out to have arrived. Returns whether the status changed.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be read or written.
    pub async fn set_status(
        &self,
        message: &MessageId,
        status: MessageStatus,
    ) -> Result<bool, DbError> {
        let mut tx = self.pool.begin().await?;
        let row: Option<(bool, Option<String>)> =
            sqlx::query_as("SELECT from_me, status FROM messages WHERE id = ?")
                .bind(message.as_str())
                .fetch_optional(&mut *tx)
                .await?;
        let Some((true, old)) = row else {
            // Unknown, or someone else's: nothing to move.
            return Ok(false);
        };
        if !status_advances(old.as_deref().and_then(status_from_str), status) {
            return Ok(false);
        }
        sqlx::query("UPDATE messages SET status = ? WHERE id = ?")
            .bind(status_str(status))
            .bind(message.as_str())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Sets whether an attachment's bytes are here. Returns false if there is no such
    /// attachment.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be written.
    pub async fn set_attachment_state(
        &self,
        message: &MessageId,
        position: u32,
        state: AttachmentState,
    ) -> Result<bool, DbError> {
        let done = sqlx::query(
            "UPDATE attachments SET state = ? \
             WHERE message = (SELECT seq FROM messages WHERE id = ?) AND position = ?",
        )
        .bind(attachment_state_str(state))
        .bind(message.as_str())
        .bind(i64::from(position))
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected() > 0)
    }

    /// Sets until when `chat` is muted (ms since the epoch,
    /// [`MUTED_FOREVER_MS`](crate::chat::MUTED_FOREVER_MS) for "always"), or unmutes it
    /// with `None`. Returns whether it changed; an unsaved chat changes nothing.
    ///
    /// # Errors
    ///
    /// [`DbError::Invalid`] if the time does not fit; [`DbError::Sql`] if the database
    /// cannot be written.
    pub async fn set_muted(&self, chat: &ChatId, until_ms: Option<u64>) -> Result<bool, DbError> {
        let mut conn = self.pool.acquire().await?;
        set_muted(&mut conn, chat, until_ms).await
    }

    /// Keeps `chat`'s disappearing-message timer (#38), `None` for off, at Signal's
    /// timer `version`. An older version than the one kept changes nothing. Returns
    /// whether the timer changed.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] if the chat is not saved; [`DbError::Sql`] if the database
    /// cannot be written.
    pub async fn set_chat_timer(
        &self,
        chat: &ChatId,
        timer_s: Option<u32>,
        version: u32,
    ) -> Result<bool, DbError> {
        let mut conn = self.pool.acquire().await?;
        set_chat_timer(&mut conn, chat, timer_s, version).await
    }

    /// `chat`'s disappearing-message timer and its version (see
    /// [`AppDb::set_chat_timer`]); `None` if the chat is not saved.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be read.
    pub async fn chat_timer(&self, chat: &ChatId) -> Result<Option<(Option<u32>, u32)>, DbError> {
        let row: Option<(Option<i64>, i64)> =
            sqlx::query_as("SELECT expire_timer_s, expire_timer_version FROM chats WHERE id = ?")
                .bind(chat.as_str())
                .fetch_optional(&self.pool)
                .await?;
        row.map(|(timer, version)| {
            let timer = timer
                .map(|t| u32::try_from(t).map_err(|_| DbError::Invalid("chats.expire_timer_s")))
                .transpose()?;
            let version = u32::try_from(version)
                .map_err(|_| DbError::Invalid("chats.expire_timer_version"))?;
            Ok((timer, version))
        })
        .transpose()
    }

    /// Marks view-once media viewed (#38) and deletes its attachments, pointers and all:
    /// it can't be opened again. Any text it came with goes too (body, quote, mentions),
    /// as Signal Desktop erases a viewed message's contents. Returns false if it is
    /// unknown, not view-once or already viewed.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be written.
    pub async fn mark_viewed(&self, message: &MessageId) -> Result<bool, DbError> {
        let mut tx = self.pool.begin().await?;
        let seq: Option<i64> = sqlx::query_scalar(
            "UPDATE messages SET viewed = 1 \
             WHERE id = ? AND view_once = 1 AND viewed = 0 RETURNING seq",
        )
        .bind(message.as_str())
        .fetch_optional(&mut *tx)
        .await?;
        let Some(seq) = seq else {
            return Ok(false);
        };
        sqlx::query("DELETE FROM attachments WHERE message = ?")
            .bind(seq)
            .execute(&mut *tx)
            .await?;
        erase_viewed(&mut tx, seq).await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Keeps `text` as `chat`'s unsent draft, or clears it with `None` or an empty text.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] if the chat is not saved; [`DbError::Sql`] if the database
    /// cannot be written.
    pub async fn set_draft(&self, chat: &ChatId, text: Option<&str>) -> Result<(), DbError> {
        let done = sqlx::query("UPDATE chats SET draft = ? WHERE id = ?")
            .bind(text.filter(|text| !text.is_empty()))
            .bind(chat.as_str())
            .execute(&self.pool)
            .await?;
        if done.rows_affected() == 0 {
            return Err(DbError::NotFound("chat"));
        }
        Ok(())
    }

    /// Keeps where `chat`'s timeline was left: `message` and an offset the UI owns, kept
    /// as given. `None` clears it (at the newest message).
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] if the chat is not saved; [`DbError::Sql`] if the database
    /// cannot be written.
    pub async fn set_scroll_anchor(
        &self,
        chat: &ChatId,
        anchor: Option<(&MessageId, i32)>,
    ) -> Result<(), DbError> {
        let (message, offset) = anchor.map_or((None, None), |(message, offset)| {
            (Some(message.as_str()), Some(i64::from(offset)))
        });
        let done =
            sqlx::query("UPDATE chats SET scroll_message = ?, scroll_offset_px = ? WHERE id = ?")
                .bind(message)
                .bind(offset)
                .bind(chat.as_str())
                .execute(&self.pool)
                .await?;
        if done.rows_affected() == 0 {
            return Err(DbError::NotFound("chat"));
        }
        Ok(())
    }

    /// Our texts still `sending` from before `before_ms`, with no files: sends cut off by
    /// a quit or a crash, which may have gone out. The backend settles each, from what
    /// it knows was sent, before [`AppDb::fail_unfinished_sends`] fails the rest. Each
    /// is its id, chat and sent time.
    ///
    /// # Errors
    ///
    /// [`DbError::Invalid`] if the time does not fit; [`DbError::Sql`] if the database
    /// cannot be read.
    pub async fn unfinished_texts(
        &self,
        before_ms: u64,
    ) -> Result<Vec<(MessageId, ChatId, u64)>, DbError> {
        let before = to_i64(before_ms, "before_ms")?;
        let rows: Vec<(String, String, i64)> = sqlx::query_as(
            "SELECT id, chat, sent_at_ms FROM messages m \
             WHERE from_me = 1 AND status = 'sending' AND sent_at_ms < ? \
             AND NOT EXISTS (SELECT 1 FROM attachments a WHERE a.message = m.seq) \
             ORDER BY sent_at_ms",
        )
        .bind(before)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|(id, chat, at)| {
                Ok((
                    MessageId::try_from(id).map_err(|_| DbError::Invalid("message id"))?,
                    ChatId::try_from(chat).map_err(|_| DbError::Invalid("chat id"))?,
                    u64::try_from(at).map_err(|_| DbError::Invalid("sent_at_ms"))?,
                ))
            })
            .collect()
    }

    /// Takes away the attachments our message `id` was kept with while it waited to
    /// send ([`crate::Backend::hold_files`]): only while it is still `sending`, and only
    /// those with nothing to download. Its send then saves the files as they really
    /// are. Returns how many went.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be written.
    pub async fn clear_held_attachments(&self, id: &MessageId) -> Result<u64, DbError> {
        let done = sqlx::query(
            "DELETE FROM attachments WHERE pointer IS NULL AND message = \
                 (SELECT seq FROM messages WHERE id = ? AND from_me = 1 AND status = 'sending')",
        )
        .bind(id.as_str())
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected())
    }

    /// Marks our messages still `sending` from before `before_ms` as `failed`: a send
    /// that was cut off (Lunfa quit or crashed mid-upload) never finishes by itself.
    /// Returns how many.
    ///
    /// # Errors
    ///
    /// [`DbError::Invalid`] if the time does not fit; [`DbError::Sql`] if the database
    /// cannot be written.
    pub async fn fail_unfinished_sends(&self, before_ms: u64) -> Result<u64, DbError> {
        let before = to_i64(before_ms, "before_ms")?;
        let done = sqlx::query(
            "UPDATE messages SET status = 'failed' \
             WHERE from_me = 1 AND status = 'sending' AND sent_at_ms < ?",
        )
        .bind(before)
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected())
    }

    /// The backend's read mark for `chat` (the newest message read in it); 0 if none.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be read.
    pub async fn read_mark(&self, chat: &ChatId) -> Result<u64, DbError> {
        let mark: Option<i64> =
            sqlx::query_scalar("SELECT read_up_to_ms FROM read_marks WHERE chat = ?")
                .bind(chat.as_str())
                .fetch_optional(&self.pool)
                .await?;
        Ok(mark.and_then(|m| u64::try_from(m).ok()).unwrap_or(0))
    }

    /// Moves the backend's read marks forward, never back: one `(chat, time)` each.
    /// Returns each mark from before, in the same order.
    ///
    /// # Errors
    ///
    /// [`DbError::Invalid`] if a time does not fit; [`DbError::Sql`] if the database
    /// cannot be written. Nothing is written then.
    pub async fn raise_read_marks(&self, marks: &[(ChatId, u64)]) -> Result<Vec<u64>, DbError> {
        let mut tx = self.pool.begin().await?;
        let mut before = Vec::with_capacity(marks.len());
        for (chat, time) in marks {
            let time = to_i64(*time, "read_up_to_ms")?;
            let old: Option<i64> =
                sqlx::query_scalar("SELECT read_up_to_ms FROM read_marks WHERE chat = ?")
                    .bind(chat.as_str())
                    .fetch_optional(&mut *tx)
                    .await?;
            sqlx::query(
                "INSERT INTO read_marks (chat, read_up_to_ms) VALUES (?, ?) \
                 ON CONFLICT (chat) DO UPDATE \
                 SET read_up_to_ms = max(read_up_to_ms, excluded.read_up_to_ms)",
            )
            .bind(chat.as_str())
            .bind(time)
            .execute(&mut *tx)
            .await?;
            before.push(old.and_then(|m| u64::try_from(m).ok()).unwrap_or(0));
        }
        tx.commit().await?;
        Ok(before)
    }

    /// Marks a chat read up to `up_to_ms` (a message's sent time). Never moves back.
    /// Returns whether the mark moved.
    ///
    /// # Errors
    ///
    /// [`DbError::Invalid`] if the time does not fit; [`DbError::Sql`] if the database
    /// cannot be written.
    pub async fn mark_read(&self, chat: &ChatId, up_to_ms: u64) -> Result<bool, DbError> {
        let up_to = to_i64(up_to_ms, "up_to_ms")?;
        let now = now_ms();
        let mut tx = self.pool.begin().await?;
        let done =
            sqlx::query("UPDATE chats SET read_up_to_ms = ? WHERE id = ? AND read_up_to_ms < ?")
                .bind(up_to)
                .bind(chat.as_str())
                .bind(up_to)
                .execute(&mut *tx)
                .await?;
        // Disappearing messages from others start their timers once read (#38).
        sqlx::query(
            "UPDATE messages SET expires_at_ms = ? + expire_timer_s * 1000 \
             WHERE chat = ? AND from_me = 0 AND sent_at_ms <= ? \
               AND expire_timer_s IS NOT NULL AND expires_at_ms IS NULL",
        )
        .bind(now)
        .bind(chat.as_str())
        .bind(up_to)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(done.rows_affected() > 0)
    }

    /// Gives a saved message its disappearing timer, if it has none yet, and starts it if
    /// it is ours or already read ([`AppDb::mark_read`] starts the others). For messages
    /// saved before timers were kept. Returns false if there is no such message.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be written.
    pub async fn set_expire_timer(
        &self,
        message: &MessageId,
        timer_s: u32,
    ) -> Result<bool, DbError> {
        let mut tx = self.pool.begin().await?;
        let seq: Option<i64> = sqlx::query_scalar("SELECT seq FROM messages WHERE id = ?")
            .bind(message.as_str())
            .fetch_optional(&mut *tx)
            .await?;
        let Some(seq) = seq else {
            return Ok(false);
        };
        set_timer(&mut tx, seq, timer_s).await?;
        tx.commit().await?;
        Ok(true)
    }

    /// When the next disappearing message goes, if any has its timer running.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be read.
    pub async fn next_expiry(&self) -> Result<Option<u64>, DbError> {
        let next: Option<i64> = sqlx::query_scalar("SELECT min(expires_at_ms) FROM messages")
            .fetch_one(&self.pool)
            .await?;
        Ok(next.map(|t| u64::try_from(t).unwrap_or(0)))
    }

    /// Deletes every message whose timer ran out by `now_ms` (#38), with its attachments,
    /// reactions, mentions and search entry, and the changes that waited for it. Replies
    /// that quote one lose the quoted text. Returns the deleted messages, by chat, and
    /// the replies whose quote was cleared (to show again).
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be written. Nothing is deleted then.
    pub async fn remove_expired(&self, now_ms: u64) -> Result<Expired, DbError> {
        let now = to_i64(now_ms, "now_ms")?;
        let mut tx = self.pool.begin().await?;
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT chat, id FROM messages WHERE expires_at_ms <= ? ORDER BY expires_at_ms",
        )
        .bind(now)
        .fetch_all(&mut *tx)
        .await?;
        if rows.is_empty() {
            return Ok(Expired::default());
        }
        let requoted: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM messages WHERE (expires_at_ms IS NULL OR expires_at_ms > ?1) \
               AND quote_text IS NOT NULL \
               AND EXISTS (SELECT 1 FROM messages q WHERE q.expires_at_ms <= ?1 \
                 AND q.author = messages.quote_author \
                 AND q.sent_at_ms = messages.quote_sent_at_ms AND q.chat = messages.chat)",
        )
        .bind(now)
        .fetch_all(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE messages SET quote_text = NULL, quote_has_attachments = 0 \
             WHERE EXISTS (SELECT 1 FROM messages q WHERE q.expires_at_ms <= ?1 \
                 AND q.author = messages.quote_author \
                 AND q.sent_at_ms = messages.quote_sent_at_ms AND q.chat = messages.chat)",
        )
        .bind(now)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "DELETE FROM pending_changes WHERE target IN \
                 (SELECT id FROM messages WHERE expires_at_ms <= ?)",
        )
        .bind(now)
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM messages WHERE expires_at_ms <= ?")
            .bind(now)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        let removed = rows
            .into_iter()
            .map(|(chat, id)| {
                let chat = ChatId::try_from(chat).map_err(|_| DbError::Invalid("messages.chat"))?;
                let id = MessageId::try_from(id).map_err(|_| DbError::Invalid("messages.id"))?;
                Ok((chat, id))
            })
            .collect::<Result<_, DbError>>()?;
        let requoted = requoted
            .into_iter()
            .map(|id| MessageId::try_from(id).map_err(|_| DbError::Invalid("messages.id")))
            .collect::<Result<_, DbError>>()?;
        Ok(Expired { removed, requoted })
    }

    /// Saves `author`'s reaction to a message, replacing theirs if this one is newer (one
    /// reaction per person, as in Signal). Returns whether it was saved: false if a newer
    /// reaction or removal is already there, or the message is not saved yet (the reaction
    /// then waits for it, #32).
    ///
    /// # Errors
    ///
    /// [`DbError::Invalid`] if the emoji is empty or the time does not fit;
    /// [`DbError::Sql`] if the database cannot be written.
    pub async fn save_reaction(
        &self,
        message: &MessageId,
        author: &RecipientId,
        emoji: &str,
        sent_at_ms: u64,
    ) -> Result<bool, DbError> {
        save_reaction(
            &mut *self.pool.acquire().await?,
            message,
            author,
            emoji,
            sent_at_ms,
        )
        .await
    }

    /// Removes `author`'s reaction to a message, unless theirs is newer than the removal
    /// (sent at `sent_at_ms`). The removal is kept (as a row with an empty emoji), so the
    /// same or an older reaction arriving later, from an import say, doesn't come back.
    /// Returns whether a reaction was removed. A removal for a message not saved yet waits
    /// for it (#32).
    ///
    /// # Errors
    ///
    /// [`DbError::Invalid`] if the time does not fit; [`DbError::Sql`] if the database
    /// cannot be written.
    pub async fn remove_reaction(
        &self,
        message: &MessageId,
        author: &RecipientId,
        sent_at_ms: u64,
    ) -> Result<bool, DbError> {
        let sent_at = to_i64(sent_at_ms, "sent_at_ms")?;
        let mut tx = self.pool.begin().await?;
        let shown: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM reactions \
                 WHERE message = (SELECT seq FROM messages WHERE id = ?) \
                     AND author = ? AND emoji != ?)",
        )
        .bind(message.as_str())
        .bind(author.as_str())
        .bind(REMOVED_REACTION)
        .fetch_one(&mut *tx)
        .await?;
        let applied = upsert_reaction(&mut tx, message, author, REMOVED_REACTION, sent_at).await?;
        if !applied {
            park_reaction(&mut tx, message, author, REMOVED_REACTION, sent_at).await?;
        }
        tx.commit().await?;
        Ok(shown && applied)
    }
}

impl AppDb {
    /// Records whose account this database belongs to, so reads can tell our own
    /// reactions, quotes and mentions. Replaces any earlier value.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be written.
    pub async fn set_me(&self, me: &RecipientId) -> Result<(), DbError> {
        sqlx::query(
            "INSERT INTO account (key, value) VALUES ('me', ?) \
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        )
        .bind(me.as_str())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The author's edit of `target`: its new body and mentions, sent at
    /// `edited_at_ms`. Only the author's edits count, and only one newer than the edit
    /// there. A message not saved yet gets it when it is saved.
    ///
    /// # Errors
    ///
    /// [`DbError::Invalid`] if a time does not fit; [`DbError::Sql`] if the database
    /// cannot be written.
    pub async fn edit_message(
        &self,
        target: &MessageId,
        author: &RecipientId,
        body: &str,
        mentions: &[NewMention],
        edited_at_ms: u64,
        received_at_ms: u64,
    ) -> Result<Change, DbError> {
        let edited_at = to_i64(edited_at_ms, "edited_at_ms")?;
        let received_at = to_i64(received_at_ms, "received_at_ms")?;
        let mut tx = self.pool.begin().await?;
        let change = match target_seq(&mut tx, target, author).await? {
            Target::Missing => {
                let parked = Parked {
                    target,
                    kind: "edit",
                    author,
                    sent_at: edited_at,
                    payload: Some(body),
                    mentions: Some(mentions_json(mentions)?),
                    received_at,
                };
                park(&mut tx, &parked).await?;
                Change::Pending
            }
            Target::NotTheirs => Change::Ignored,
            Target::Found(seq) => apply_edit(&mut tx, seq, body, mentions, edited_at).await?,
        };
        tx.commit().await?;
        Ok(change)
    }

    /// The author deleted `target` for everyone: its body, attachments, quote, mentions
    /// and reactions go; the row stays, so the timeline can say it was deleted. Only the
    /// author may. A message not saved yet is deleted as soon as it is saved.
    ///
    /// # Errors
    ///
    /// [`DbError::Invalid`] if a time does not fit; [`DbError::Sql`] if the database
    /// cannot be written.
    pub async fn delete_message(
        &self,
        target: &MessageId,
        author: &RecipientId,
        sent_at_ms: u64,
        received_at_ms: u64,
    ) -> Result<Change, DbError> {
        let sent_at = to_i64(sent_at_ms, "sent_at_ms")?;
        let received_at = to_i64(received_at_ms, "received_at_ms")?;
        let mut tx = self.pool.begin().await?;
        let change = match target_seq(&mut tx, target, author).await? {
            Target::Missing => {
                let parked = Parked {
                    target,
                    kind: "delete",
                    author,
                    sent_at,
                    payload: None,
                    mentions: None,
                    received_at,
                };
                park(&mut tx, &parked).await?;
                Change::Pending
            }
            Target::NotTheirs => Change::Ignored,
            Target::Found(seq) => apply_delete(&mut tx, seq).await?,
        };
        tx.commit().await?;
        Ok(change)
    }

    /// Drops the reactions, edits and deletes that waited longer than
    /// [`PENDING_CHANGE_MAX_AGE_MS`] for their message (by our clock when they arrived,
    /// up to `now_ms`): that message is not coming. Returns how many were dropped.
    ///
    /// # Errors
    ///
    /// [`DbError::Invalid`] if `now_ms` does not fit; [`DbError::Sql`] if the database
    /// cannot be written.
    pub async fn drop_stale_changes(&self, now_ms: u64) -> Result<u64, DbError> {
        let now = to_i64(now_ms, "now_ms")?;
        let max_age = to_i64(PENDING_CHANGE_MAX_AGE_MS, "max age")?;
        let done = sqlx::query("DELETE FROM pending_changes WHERE received_at_ms < ?")
            .bind(now.saturating_sub(max_age))
            .execute(&self.pool)
            .await?;
        let views = sqlx::query("DELETE FROM early_views WHERE received_at_ms < ?")
            .bind(now.saturating_sub(max_age))
            .execute(&self.pool)
            .await?;
        Ok(done.rows_affected().saturating_add(views.rows_affected()))
    }

    /// Remembers that another of our devices opened view-once media we don't have yet
    /// (#38): the "opened" sync came before the message.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be written.
    pub async fn note_early_view(&self, message: &MessageId, now_ms: u64) -> Result<(), DbError> {
        sqlx::query(
            "INSERT INTO early_views (target, received_at_ms) VALUES (?, ?) \
             ON CONFLICT DO NOTHING",
        )
        .bind(message.as_str())
        .bind(to_i64(now_ms, "now_ms")?)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Whether `message` was opened on another device before it arrived, forgetting it.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be written.
    pub async fn take_early_view(&self, message: &MessageId) -> Result<bool, DbError> {
        let done = sqlx::query("DELETE FROM early_views WHERE target = ?")
            .bind(message.as_str())
            .execute(&self.pool)
            .await?;
        Ok(done.rows_affected() > 0)
    }

    /// Removes `message` from this device for good: we deleted it for ourselves, here or on
    /// another of our devices. Its attachments, reactions and mentions go with it, and so
    /// do changes still waiting for it. Returns whether it was there.
    ///
    /// A later Link & Sync import of history that still holds it would bring it back (no
    /// record of the removal is kept).
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be written.
    pub async fn remove_message(&self, message: &MessageId) -> Result<bool, DbError> {
        let mut tx = self.pool.begin().await?;
        let done = sqlx::query("DELETE FROM messages WHERE id = ?")
            .bind(message.as_str())
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM pending_changes WHERE target = ?")
            .bind(message.as_str())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(done.rows_affected() > 0)
    }

    /// [`AppDb::remove_message`] for many messages at once, in one transaction: a chat
    /// deleted on another device can name thousands. Returns the ones that were there.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be written; nothing is removed then.
    pub async fn remove_messages(&self, messages: &[MessageId]) -> Result<Vec<MessageId>, DbError> {
        let mut tx = self.pool.begin().await?;
        let mut removed = Vec::new();
        for message in messages {
            let done = sqlx::query("DELETE FROM messages WHERE id = ?")
                .bind(message.as_str())
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM pending_changes WHERE target = ?")
                .bind(message.as_str())
                .execute(&mut *tx)
                .await?;
            if done.rows_affected() > 0 {
                removed.push(message.clone());
            }
        }
        tx.commit().await?;
        Ok(removed)
    }

    /// Rewrites a call's line once its outcome is known, as "Missed voice call" (#32).
    /// Only a call row is touched, and only if its text changes. Returns whether it did.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be written.
    pub async fn set_call_text(&self, call: &MessageId, body: &str) -> Result<bool, DbError> {
        let done = sqlx::query(
            "UPDATE messages SET body = ? \
             WHERE id = ? AND kind = ? AND deleted = 0 AND coalesce(body, '') <> ?",
        )
        .bind(body)
        .bind(call.as_str())
        .bind(message_kind_str(MessageKind::Call))
        .bind(body)
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected() > 0)
    }

    /// The row of the group call with era `era` in `chat`, if one was claimed (#32).
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be read.
    pub async fn group_call(&self, chat: &ChatId, era: &str) -> Result<Option<MessageId>, DbError> {
        let id: Option<String> =
            sqlx::query_scalar("SELECT message FROM group_calls WHERE chat = ? AND era = ?")
                .bind(chat.as_str())
                .bind(era)
                .fetch_optional(&self.pool)
                .await?;
        id.map(|id| {
            MessageId::try_from(id).map_err(|_| super::read::corrupt("group_calls.message"))
        })
        .transpose()
    }

    /// The row of the group call our phone's call events name `call_id` in `chat`.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be read.
    pub async fn group_call_by_id(
        &self,
        chat: &ChatId,
        call_id: u64,
    ) -> Result<Option<MessageId>, DbError> {
        let id: Option<String> =
            sqlx::query_scalar("SELECT message FROM group_calls WHERE chat = ? AND call_id = ?")
                .bind(chat.as_str())
                .bind(i64::from_ne_bytes(call_id.to_ne_bytes()))
                .fetch_optional(&self.pool)
                .await?;
        id.map(|id| {
            MessageId::try_from(id).map_err(|_| super::read::corrupt("group_calls.message"))
        })
        .transpose()
    }

    /// Makes `message` the row of the group call with era `era` (and call id `call_id`,
    /// derived from it) in `chat`, unless another message is already (#32): everyone who
    /// joins a call sends an update for it, and only the first one seen is shown.
    /// Returns whether `message` is the call's row, so claiming the same message again is
    /// harmless. `chat` must be saved.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be written.
    pub async fn claim_group_call(
        &self,
        chat: &ChatId,
        era: &str,
        call_id: u64,
        message: &MessageId,
    ) -> Result<bool, DbError> {
        sqlx::query(
            "INSERT INTO group_calls (chat, era, call_id, message, state) \
             VALUES (?, ?, ?, ?, 'unknown') ON CONFLICT (chat, era) DO NOTHING",
        )
        .bind(chat.as_str())
        .bind(era)
        .bind(i64::from_ne_bytes(call_id.to_ne_bytes()))
        .bind(message.as_str())
        .execute(&self.pool)
        .await?;
        Ok(self.group_call(chat, era).await?.as_ref() == Some(message))
    }

    /// The group calls whose end we haven't seen yet (#32): running, or not asked about
    /// yet. Oldest first.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be read or a row holds a bad value.
    pub async fn open_group_calls(&self) -> Result<Vec<OpenGroupCall>, DbError> {
        let rows: Vec<(String, String, String, String, i64)> = sqlx::query_as(
            "SELECT g.chat, g.era, g.message, g.state, m.sent_at_ms \
             FROM group_calls g JOIN messages m ON m.id = g.message \
             WHERE g.state IN ('unknown', 'active') ORDER BY m.sent_at_ms",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|(chat, era, message, state, sent)| {
                Ok(OpenGroupCall {
                    chat: ChatId::try_from(chat)
                        .map_err(|_| super::read::corrupt("group_calls.chat"))?,
                    era,
                    message: MessageId::try_from(message)
                        .map_err(|_| super::read::corrupt("group_calls.message"))?,
                    active: state == "active",
                    started_at_ms: u64::try_from(sent)
                        .map_err(|_| super::read::corrupt("messages.sent_at_ms"))?,
                })
            })
            .collect()
    }

    /// Keeps what Signal's calling server said about the group call with era `era` in
    /// `chat` (#32): still running, or ended. `ended_at_ms` is when we saw it end, if we
    /// did: its row's text then says how long it lasted. Returns the call's row if
    /// anything changed.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be written.
    pub async fn set_group_call_state(
        &self,
        chat: &ChatId,
        era: &str,
        running: GroupCallState,
    ) -> Result<Option<MessageId>, DbError> {
        let (state, ended) = match running {
            GroupCallState::Active => ("active", None),
            GroupCallState::Ended { at_ms } => ("ended", at_ms),
        };
        let ended = ended.map(|at| i64::try_from(at).unwrap_or(i64::MAX));
        let mut tx = self.pool.begin().await?;
        let row: Option<(String, i64)> = sqlx::query_as(
            "UPDATE group_calls SET state = ?, ended_at_ms = ? \
             WHERE chat = ? AND era = ? AND state IS NOT ? \
             RETURNING message, (SELECT sent_at_ms FROM messages WHERE id = message)",
        )
        .bind(state)
        .bind(ended)
        .bind(chat.as_str())
        .bind(era)
        .bind(state)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((message, started)) = row else {
            return Ok(None);
        };
        // The chat list shows the newest row's body: say there that it ended, too.
        if let Some(ended) = ended {
            let text = crate::chat::group_call_ended_text(
                u64::try_from(started).unwrap_or(0),
                u64::try_from(ended).unwrap_or(0),
            );
            sqlx::query("UPDATE messages SET body = ? WHERE id = ?")
                .bind(text)
                .bind(&message)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        MessageId::try_from(message)
            .map(Some)
            .map_err(|_| super::read::corrupt("group_calls.message"))
    }
}

/// A group call whose end we haven't seen ([`AppDb::open_group_calls`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenGroupCall {
    /// The group's chat.
    pub chat: ChatId,
    /// The call's era, as the calling server names it.
    pub era: String,
    /// The call's row.
    pub message: MessageId,
    /// Whether the calling server said it was running; `false` if not asked yet.
    pub active: bool,
    /// When its row was sent: about when the call started.
    pub started_at_ms: u64,
}

/// What the calling server said about a group call ([`AppDb::set_group_call_state`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupCallState {
    /// It is running.
    Active,
    /// It ended, at `at_ms` if we saw when (else it ended while we weren't looking).
    Ended {
        /// When we saw it end.
        at_ms: Option<u64>,
    },
}

/// Keeps a reaction (or removal) for `message` if the message is not saved yet.
async fn park_reaction(
    tx: &mut Transaction<'_, Sqlite>,
    message: &MessageId,
    author: &RecipientId,
    emoji: &str,
    sent_at: i64,
) -> Result<(), DbError> {
    if let Target::Missing = target_seq(tx, message, author).await? {
        let parked = Parked {
            target: message,
            kind: "reaction",
            author,
            sent_at,
            payload: Some(emoji),
            mentions: None,
            received_at: now_ms(),
        };
        park(tx, &parked).await?;
    }
    Ok(())
}

/// Our clock, in ms since the epoch.
fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Where a change to a message lands.
enum Target {
    /// Not saved yet.
    Missing,
    /// Saved, but written by someone other than the change's author.
    NotTheirs,
    /// Saved, by the change's author.
    Found(i64),
}

async fn target_seq(
    tx: &mut Transaction<'_, Sqlite>,
    target: &MessageId,
    author: &RecipientId,
) -> Result<Target, DbError> {
    let row: Option<(i64, String)> =
        sqlx::query_as("SELECT seq, author FROM messages WHERE id = ?")
            .bind(target.as_str())
            .fetch_optional(&mut **tx)
            .await?;
    Ok(match row {
        None => Target::Missing,
        Some((_, owner)) if owner != author.as_str() => Target::NotTheirs,
        Some((seq, _)) => Target::Found(seq),
    })
}

/// A change kept for a message not saved yet.
struct Parked<'a> {
    target: &'a MessageId,
    kind: &'static str,
    author: &'a RecipientId,
    sent_at: i64,
    payload: Option<&'a str>,
    mentions: Option<String>,
    received_at: i64,
}

/// Keeps a change for a message not saved yet. The same change twice is kept once.
/// [`AppDb::save_chat`] on one connection (or inside a [`Batch`]).
async fn save_chat(conn: &mut SqliteConnection, chat: &NewChat) -> Result<(), DbError> {
    sqlx::query(
        "INSERT INTO chats (id, kind, title) VALUES (?, ?, ?) \
         ON CONFLICT (id) DO UPDATE SET title = excluded.title",
    )
    .bind(chat.id.as_str())
    .bind(kind_str(chat.kind))
    .bind(&chat.title)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// [`AppDb::set_chat_timer`] on one connection.
async fn set_chat_timer(
    conn: &mut SqliteConnection,
    chat: &ChatId,
    timer_s: Option<u32>,
    version: u32,
) -> Result<bool, DbError> {
    let timer = timer_s.filter(|t| *t > 0).map(i64::from);
    let old: Option<(Option<i64>, i64)> =
        sqlx::query_as("SELECT expire_timer_s, expire_timer_version FROM chats WHERE id = ?")
            .bind(chat.as_str())
            .fetch_optional(&mut *conn)
            .await?;
    let Some((old_timer, old_version)) = old else {
        return Err(DbError::NotFound("chat"));
    };
    let version = i64::from(version);
    if version < old_version {
        return Ok(false);
    }
    sqlx::query("UPDATE chats SET expire_timer_s = ?, expire_timer_version = ? WHERE id = ?")
        .bind(timer)
        .bind(version)
        .bind(chat.as_str())
        .execute(&mut *conn)
        .await?;
    Ok(old_timer != timer)
}

/// [`AppDb::set_muted`] on one connection.
async fn set_muted(
    conn: &mut SqliteConnection,
    chat: &ChatId,
    until_ms: Option<u64>,
) -> Result<bool, DbError> {
    let until = until_ms
        .map(|ms| to_i64(ms, "muted_until_ms"))
        .transpose()?;
    let done =
        sqlx::query("UPDATE chats SET muted_until_ms = ? WHERE id = ? AND muted_until_ms IS NOT ?")
            .bind(until)
            .bind(chat.as_str())
            .bind(until)
            .execute(&mut *conn)
            .await?;
    Ok(done.rows_affected() > 0)
}

/// [`AppDb::save_recipient`] on one connection.
async fn save_recipient(
    conn: &mut SqliteConnection,
    id: &RecipientId,
    name: &str,
) -> Result<(), DbError> {
    sqlx::query(
        "INSERT INTO recipients (id, name) VALUES (?, ?) \
         ON CONFLICT (id) DO UPDATE SET name = excluded.name",
    )
    .bind(id.as_str())
    .bind(name)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// [`AppDb::save_message`] on one connection. Inside a [`Batch`] its transaction is a
/// savepoint, so a refused message still leaves nothing behind.
async fn save_message(conn: &mut SqliteConnection, message: &NewMessage) -> Result<Saved, DbError> {
    if !message.from_me && message.status.is_some() {
        return Err(DbError::Invalid(
            "a message from someone else has no status",
        ));
    }
    let sent_at = to_i64(message.sent_at_ms, "sent_at_ms")?;
    let received_at = to_i64(message.received_at_ms, "received_at_ms")?;

    let mut tx = conn.begin().await?;
    let existing: Option<(i64, String, Option<String>)> = sqlx::query_as(
        "SELECT seq, chat, status FROM messages WHERE author = ? AND sent_at_ms = ?",
    )
    .bind(message.author.as_str())
    .bind(sent_at)
    .fetch_optional(&mut *tx)
    .await?;

    let saved = match existing {
        None => {
            let seq: i64 = sqlx::query_scalar(
                "INSERT INTO messages \
                     (id, chat, author, from_me, sent_at_ms, received_at_ms, body, status) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?) RETURNING seq",
            )
            .bind(message.id.as_str())
            .bind(message.chat.as_str())
            .bind(message.author.as_str())
            .bind(message.from_me)
            .bind(sent_at)
            .bind(received_at)
            .bind(message.body.as_deref())
            .bind(message.status.map(status_str))
            .fetch_one(&mut *tx)
            .await?;
            if !message.extras.viewed {
                insert_attachments(&mut tx, seq, &message.attachments).await?;
            }
            write_extras(&mut tx, seq, &message.extras).await?;
            apply_pending(&mut tx, seq, &message.id, &message.author).await?;
            Saved::Inserted
        }
        Some((_, chat, _)) if chat != message.chat.as_str() => {
            // The same (author, sent time) can't be two messages; refuse rather than
            // move it or touch the other chat.
            return Err(DbError::Invalid("this message is saved in another chat"));
        }
        Some((seq, _, old_status)) => {
            let old_status = old_status.as_deref().and_then(status_from_str);
            let status = match message.status {
                Some(new) if message.from_me && status_advances(old_status, new) => Some(new),
                _ => old_status,
            };
            sqlx::query(
                "UPDATE messages \
                 SET body = CASE deleted WHEN 1 THEN NULL ELSE coalesce(body, ?) END, \
                     status = ?, received_at_ms = min(received_at_ms, ?) \
                 WHERE seq = ?",
            )
            .bind(message.body.as_deref())
            .bind(status.map(status_str))
            .bind(received_at)
            .bind(seq)
            .execute(&mut *tx)
            .await?;
            // A deleted message takes no attachments back either, nor viewed view-once
            // media.
            let has_attachments: bool = sqlx::query_scalar(
                "SELECT deleted OR viewed OR ? \
                     OR EXISTS (SELECT 1 FROM attachments WHERE message = seq) \
                 FROM messages WHERE seq = ?",
            )
            .bind(message.extras.viewed)
            .bind(seq)
            .fetch_one(&mut *tx)
            .await?;
            if has_attachments {
                fill_pointers(&mut tx, seq, &message.attachments).await?;
            } else {
                insert_attachments(&mut tx, seq, &message.attachments).await?;
            }
            fill_extras(&mut tx, seq, &message.extras).await?;
            Saved::Merged
        }
    };

    // Viewed view-once media keeps no text, also when it arrives viewed (opened on the
    // phone first) or is seen again (a backfill, a re-delivery).
    if message.extras.view_once || message.extras.viewed {
        let seq: i64 =
            sqlx::query_scalar("SELECT seq FROM messages WHERE author = ? AND sent_at_ms = ?")
                .bind(message.author.as_str())
                .bind(sent_at)
                .fetch_one(&mut *tx)
                .await?;
        erase_viewed(&mut tx, seq).await?;
    }

    sqlx::query("UPDATE chats SET last_activity_ms = max(last_activity_ms, ?) WHERE id = ?")
        .bind(sent_at)
        .bind(message.chat.as_str())
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(saved)
}

/// Erases the text of message `seq` if it is viewed view-once media (#38): its body
/// (and so its search entry), quote and mentions. Signal Desktop does the same
/// (`eraseMessageContents` in `ts/services/MessageUpdater.preload.ts`).
async fn erase_viewed(tx: &mut Transaction<'_, Sqlite>, seq: i64) -> Result<(), DbError> {
    let erased = sqlx::query(
        "UPDATE messages SET body = NULL, quote_author = NULL, quote_sent_at_ms = NULL, \
             quote_text = NULL, quote_has_attachments = 0 \
         WHERE seq = ? AND view_once = 1 AND viewed = 1",
    )
    .bind(seq)
    .execute(&mut **tx)
    .await?;
    if erased.rows_affected() > 0 {
        sqlx::query("DELETE FROM mentions WHERE message = ?")
            .bind(seq)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

/// [`AppDb::save_reaction`] on one connection (a savepoint inside a [`Batch`]).
async fn save_reaction(
    conn: &mut SqliteConnection,
    message: &MessageId,
    author: &RecipientId,
    emoji: &str,
    sent_at_ms: u64,
) -> Result<bool, DbError> {
    if emoji == REMOVED_REACTION {
        return Err(DbError::Invalid("emoji"));
    }
    let sent_at = to_i64(sent_at_ms, "sent_at_ms")?;
    let mut tx = conn.begin().await?;
    let saved = upsert_reaction(&mut tx, message, author, emoji, sent_at).await?;
    if !saved {
        park_reaction(&mut tx, message, author, emoji, sent_at).await?;
    }
    tx.commit().await?;
    Ok(saved)
}

/// Many writes in one transaction, for the Link & Sync importer: one commit (and one
/// fsync) per batch instead of per message. Each message or reaction is still all or
/// nothing on its own (a savepoint), so a refused one costs only itself.
///
/// While a batch is open it holds the database's only connection, so every other read
/// and write waits: keep batches small and [`Batch::commit`] them promptly. Dropping a
/// batch without committing rolls all of it back.
pub struct Batch {
    tx: Transaction<'static, Sqlite>,
}

impl fmt::Debug for Batch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Batch(..)")
    }
}

impl AppDb {
    /// Opens a [`Batch`].
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the transaction cannot start.
    pub async fn batch(&self) -> Result<Batch, DbError> {
        Ok(Batch {
            tx: self.pool.begin().await?,
        })
    }
}

impl Batch {
    /// [`AppDb::save_chat`], in this batch.
    ///
    /// # Errors
    ///
    /// As [`AppDb::save_chat`].
    pub async fn save_chat(&mut self, chat: &NewChat) -> Result<(), DbError> {
        save_chat(&mut self.tx, chat).await
    }

    /// [`AppDb::set_muted`], in this batch.
    ///
    /// # Errors
    ///
    /// As [`AppDb::set_muted`].
    pub async fn set_muted(
        &mut self,
        chat: &ChatId,
        until_ms: Option<u64>,
    ) -> Result<bool, DbError> {
        set_muted(&mut self.tx, chat, until_ms).await
    }

    /// [`AppDb::set_chat_timer`] inside the batch.
    ///
    /// # Errors
    ///
    /// As [`AppDb::set_chat_timer`].
    pub async fn set_chat_timer(
        &mut self,
        chat: &ChatId,
        timer_s: Option<u32>,
        version: u32,
    ) -> Result<bool, DbError> {
        set_chat_timer(&mut self.tx, chat, timer_s, version).await
    }

    /// [`AppDb::save_recipient`], in this batch.
    ///
    /// # Errors
    ///
    /// As [`AppDb::save_recipient`].
    pub async fn save_recipient(&mut self, id: &RecipientId, name: &str) -> Result<(), DbError> {
        save_recipient(&mut self.tx, id, name).await
    }

    /// The batch's connection, for the other `db` modules' writes.
    pub(super) fn conn(&mut self) -> &mut sqlx::SqliteConnection {
        &mut self.tx
    }

    /// [`AppDb::save_message`], in this batch.
    ///
    /// # Errors
    ///
    /// As [`AppDb::save_message`]; the batch stays usable.
    pub async fn save_message(&mut self, message: &NewMessage) -> Result<Saved, DbError> {
        save_message(&mut self.tx, message).await
    }

    /// [`AppDb::save_reaction`], in this batch.
    ///
    /// # Errors
    ///
    /// As [`AppDb::save_reaction`]; the batch stays usable.
    pub async fn save_reaction(
        &mut self,
        message: &MessageId,
        author: &RecipientId,
        emoji: &str,
        sent_at_ms: u64,
    ) -> Result<bool, DbError> {
        save_reaction(&mut self.tx, message, author, emoji, sent_at_ms).await
    }

    /// Marks `target` deleted for everyone, as [`AppDb::delete_message`] does, for a
    /// tombstone in imported history: its row stays, its body, attachments, quote,
    /// mentions and reactions go. Only the author may. Unlike a live delete, nothing is
    /// kept for a message not saved yet: history has no later copy to wait for, so that
    /// is [`Change::Ignored`].
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be written; the batch stays usable.
    pub async fn mark_deleted(
        &mut self,
        target: &MessageId,
        author: &RecipientId,
    ) -> Result<Change, DbError> {
        match target_seq(&mut self.tx, target, author).await? {
            Target::Found(seq) => apply_delete(&mut self.tx, seq).await,
            Target::Missing | Target::NotTheirs => Ok(Change::Ignored),
        }
    }

    /// The author's edit of `target`, as [`AppDb::edit_message`] applies it, for an
    /// edited message in imported history: its newest body and mentions, sent at
    /// `edited_at_ms`. Only the author's edit counts, and only one newer than the edit
    /// there. A message not saved yet is [`Change::Ignored`], as in
    /// [`Batch::mark_deleted`].
    ///
    /// # Errors
    ///
    /// [`DbError::Invalid`] if the time does not fit; [`DbError::Sql`] if the database
    /// cannot be written. The batch stays usable.
    pub async fn mark_edited(
        &mut self,
        target: &MessageId,
        author: &RecipientId,
        body: &str,
        mentions: &[NewMention],
        edited_at_ms: u64,
    ) -> Result<Change, DbError> {
        let edited_at = to_i64(edited_at_ms, "edited_at_ms")?;
        match target_seq(&mut self.tx, target, author).await? {
            Target::Found(seq) => apply_edit(&mut self.tx, seq, body, mentions, edited_at).await,
            Target::Missing | Target::NotTheirs => Ok(Change::Ignored),
        }
    }

    /// Commits everything saved in this batch.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the commit fails; nothing in the batch is saved then.
    pub async fn commit(self) -> Result<(), DbError> {
        self.tx.commit().await?;
        Ok(())
    }
}

async fn park(tx: &mut Transaction<'_, Sqlite>, change: &Parked<'_>) -> Result<(), DbError> {
    sqlx::query(
        "INSERT INTO pending_changes \
             (target, kind, author, sent_at_ms, payload, mentions, received_at_ms) \
         VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT DO NOTHING",
    )
    .bind(change.target.as_str())
    .bind(change.kind)
    .bind(change.author.as_str())
    .bind(change.sent_at)
    .bind(change.payload)
    .bind(change.mentions.as_deref())
    .bind(change.received_at)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// A `pending_changes` row: kind, author, sent time, payload, mentions.
type PendingRow = (String, String, i64, Option<String>, Option<String>);

/// Applies the changes that waited for the message just saved (`seq`, `id`, written by
/// `author`), oldest first, and forgets them.
async fn apply_pending(
    tx: &mut Transaction<'_, Sqlite>,
    seq: i64,
    id: &MessageId,
    author: &RecipientId,
) -> Result<(), DbError> {
    let mut rows: Vec<PendingRow> = sqlx::query_as(
        "DELETE FROM pending_changes WHERE target = ? \
         RETURNING kind, author, sent_at_ms, payload, mentions",
    )
    .bind(id.as_str())
    .fetch_all(&mut **tx)
    .await?;
    rows.sort_by_key(|row| row.2);
    for (kind, by, sent_at, payload, mentions) in rows {
        match kind.as_str() {
            "reaction" => {
                let by = RecipientId::try_from(by.as_str())
                    .map_err(|_| DbError::Invalid("pending_changes.author"))?;
                let emoji = payload.as_deref().unwrap_or(REMOVED_REACTION);
                upsert_reaction(tx, id, &by, emoji, sent_at).await?;
            }
            // Edits and deletes count only from the message's author.
            "edit" if by == author.as_str() => {
                let mentions = mentions_from_json(mentions.as_deref())?;
                let body = payload.as_deref().unwrap_or_default();
                apply_edit(tx, seq, body, &mentions, sent_at).await?;
            }
            "delete" if by == author.as_str() => {
                apply_delete(tx, seq).await?;
            }
            _ => {}
        }
    }
    Ok(())
}

async fn apply_edit(
    tx: &mut Transaction<'_, Sqlite>,
    seq: i64,
    body: &str,
    mentions: &[NewMention],
    edited_at: i64,
) -> Result<Change, DbError> {
    let done = sqlx::query(
        "UPDATE messages SET body = ?, edited_at_ms = ? \
         WHERE seq = ? AND deleted = 0 AND coalesce(edited_at_ms, -1) < ?",
    )
    .bind(body)
    .bind(edited_at)
    .bind(seq)
    .bind(edited_at)
    .execute(&mut **tx)
    .await?;
    if done.rows_affected() == 0 {
        return Ok(Change::Ignored);
    }
    sqlx::query("DELETE FROM mentions WHERE message = ?")
        .bind(seq)
        .execute(&mut **tx)
        .await?;
    insert_mentions(tx, seq, mentions).await?;
    Ok(Change::Applied)
}

async fn apply_delete(tx: &mut Transaction<'_, Sqlite>, seq: i64) -> Result<Change, DbError> {
    let done = sqlx::query(
        "UPDATE messages SET deleted = 1, body = NULL, quote_author = NULL, \
             quote_sent_at_ms = NULL, quote_text = NULL, quote_has_attachments = 0 \
         WHERE seq = ? AND deleted = 0",
    )
    .bind(seq)
    .execute(&mut **tx)
    .await?;
    if done.rows_affected() == 0 {
        return Ok(Change::Ignored);
    }
    for sql in [
        "DELETE FROM attachments WHERE message = ?",
        "DELETE FROM mentions WHERE message = ?",
        "DELETE FROM reactions WHERE message = ?",
    ] {
        sqlx::query(sql).bind(seq).execute(&mut **tx).await?;
    }
    Ok(Change::Applied)
}

/// Writes a new message's kind, quote and mentions.
async fn write_extras(
    tx: &mut Transaction<'_, Sqlite>,
    seq: i64,
    extras: &NewExtras,
) -> Result<(), DbError> {
    sqlx::query("UPDATE messages SET kind = ? WHERE seq = ?")
        .bind(message_kind_str(extras.kind))
        .bind(seq)
        .execute(&mut **tx)
        .await?;
    if extras.kind == MessageKind::SafetyNumberChange {
        sqlx::query("UPDATE messages SET safety_notice = 1 WHERE seq = ?")
            .bind(seq)
            .execute(&mut **tx)
            .await?;
        return Ok(());
    }
    if extras.kind == MessageKind::DeliveryIssue {
        sqlx::query("UPDATE messages SET delivery_issue = 1 WHERE seq = ?")
            .bind(seq)
            .execute(&mut **tx)
            .await?;
        return Ok(());
    }
    if extras.kind == MessageKind::TimerChange {
        // The new timer, not one of its own.
        sqlx::query("UPDATE messages SET timer_notice_s = ? WHERE seq = ?")
            .bind(i64::from(extras.expire_timer_s.unwrap_or(0)))
            .bind(seq)
            .execute(&mut **tx)
            .await?;
        return Ok(());
    }
    if extras.view_once || extras.viewed {
        sqlx::query("UPDATE messages SET view_once = 1, viewed = ? WHERE seq = ?")
            .bind(extras.viewed)
            .bind(seq)
            .execute(&mut **tx)
            .await?;
    }
    if let Some(quote) = &extras.quote {
        set_quote(tx, seq, quote).await?;
    }
    if let Some(timer) = extras.expire_timer_s {
        set_timer(tx, seq, timer).await?;
    }
    insert_mentions(tx, seq, &extras.mentions).await
}

/// What [`AppDb::remove_expired`] did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Expired {
    /// The deleted messages, by chat.
    pub removed: Vec<(ChatId, MessageId)>,
    /// Replies that quoted one and lost the quoted text.
    pub requoted: Vec<MessageId>,
}

/// Gives a message its disappearing timer and, if it is ours or already read, starts it:
/// ours from when we sent it, someone else's from now.
async fn set_timer(
    tx: &mut Transaction<'_, Sqlite>,
    seq: i64,
    timer_s: u32,
) -> Result<(), DbError> {
    let now = now_ms();
    sqlx::query(
        "UPDATE messages SET expire_timer_s = ?1, expires_at_ms = CASE \
             WHEN from_me = 1 THEN sent_at_ms + ?1 * 1000 \
             WHEN sent_at_ms <= (SELECT read_up_to_ms FROM chats WHERE id = messages.chat) \
                 THEN ?2 + ?1 * 1000 \
             END \
         WHERE seq = ?3 AND expire_timer_s IS NULL",
    )
    .bind(i64::from(timer_s))
    .bind(now)
    .bind(seq)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Fills what a saved message lacks from the same message seen again: a quote, mentions,
/// a kind other than text. Never on a deleted message.
async fn fill_extras(
    tx: &mut Transaction<'_, Sqlite>,
    seq: i64,
    extras: &NewExtras,
) -> Result<(), DbError> {
    let (kind, deleted, quoted, mentioned): (String, bool, bool, bool) = sqlx::query_as(
        "SELECT kind, deleted, quote_sent_at_ms IS NOT NULL, \
             EXISTS (SELECT 1 FROM mentions WHERE message = ?) \
         FROM messages WHERE seq = ?",
    )
    .bind(seq)
    .bind(seq)
    .fetch_one(&mut **tx)
    .await?;
    if deleted
        || matches!(
            extras.kind,
            MessageKind::TimerChange | MessageKind::SafetyNumberChange | MessageKind::DeliveryIssue
        )
    {
        return Ok(());
    }
    if extras.view_once || extras.viewed {
        // Only ever adds: once viewed, it stays viewed.
        sqlx::query("UPDATE messages SET view_once = 1, viewed = max(viewed, ?) WHERE seq = ?")
            .bind(extras.viewed)
            .bind(seq)
            .execute(&mut **tx)
            .await?;
        if extras.viewed {
            sqlx::query("DELETE FROM attachments WHERE message = ?")
                .bind(seq)
                .execute(&mut **tx)
                .await?;
        }
    }
    if kind == message_kind_str(MessageKind::Text) && extras.kind != MessageKind::Text {
        sqlx::query("UPDATE messages SET kind = ? WHERE seq = ?")
            .bind(message_kind_str(extras.kind))
            .bind(seq)
            .execute(&mut **tx)
            .await?;
    }
    if let (false, Some(quote)) = (quoted, &extras.quote) {
        set_quote(tx, seq, quote).await?;
    }
    if !mentioned {
        insert_mentions(tx, seq, &extras.mentions).await?;
    }
    // A timer is a gap like the others: the same message seen again with its timer (the
    // repair after #38, say) gets it, and it starts as if just saved.
    if let Some(timer) = extras.expire_timer_s {
        set_timer(tx, seq, timer).await?;
    }
    Ok(())
}

async fn set_quote(
    tx: &mut Transaction<'_, Sqlite>,
    seq: i64,
    quote: &NewQuote,
) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE messages SET quote_author = ?, quote_sent_at_ms = ?, quote_text = ?, \
             quote_has_attachments = ? \
         WHERE seq = ?",
    )
    .bind(quote.author.as_ref().map(RecipientId::as_str))
    .bind(to_i64(quote.sent_at_ms, "quote.sent_at_ms")?)
    .bind(&quote.text)
    .bind(quote.has_attachments)
    .bind(seq)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn insert_mentions(
    tx: &mut Transaction<'_, Sqlite>,
    seq: i64,
    mentions: &[NewMention],
) -> Result<(), DbError> {
    for mention in mentions {
        sqlx::query(
            "INSERT INTO mentions (message, start, length, recipient) VALUES (?, ?, ?, ?) \
             ON CONFLICT DO NOTHING",
        )
        .bind(seq)
        .bind(i64::from(mention.start))
        .bind(i64::from(mention.length))
        .bind(mention.recipient.as_str())
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

fn mentions_json(mentions: &[NewMention]) -> Result<String, DbError> {
    let rows: Vec<(u32, u32, &str)> = mentions
        .iter()
        .map(|m| (m.start, m.length, m.recipient.as_str()))
        .collect();
    serde_json::to_string(&rows).map_err(|_| DbError::Invalid("mentions"))
}

fn mentions_from_json(json: Option<&str>) -> Result<Vec<NewMention>, DbError> {
    let Some(json) = json else {
        return Ok(Vec::new());
    };
    let rows: Vec<(u32, u32, String)> =
        serde_json::from_str(json).map_err(|_| DbError::Invalid("pending_changes.mentions"))?;
    rows.into_iter()
        .map(|(start, length, recipient)| {
            Ok(NewMention {
                start,
                length,
                recipient: RecipientId::try_from(recipient.as_str())
                    .map_err(|_| DbError::Invalid("pending_changes.mentions"))?,
            })
        })
        .collect()
}

pub(super) fn message_kind_str(kind: MessageKind) -> &'static str {
    match kind {
        MessageKind::Text => "text",
        MessageKind::Sticker => "sticker",
        // A timer notice is a group change row with `timer_notice_s` (schema 10).
        // So is a safety number notice, with `safety_notice`, and a delivery issue,
        // with `delivery_issue`.
        MessageKind::GroupUpdate
        | MessageKind::TimerChange
        | MessageKind::SafetyNumberChange
        | MessageKind::DeliveryIssue => "group_update",
        MessageKind::Call => "call",
        MessageKind::StoryReply => "story_reply",
    }
}

/// The emoji stored for a reaction that was removed. Schema 1 has no column for it, and
/// Signal never sends an empty emoji. Readers skip these rows.
pub(crate) const REMOVED_REACTION: &str = "";

/// Saves `emoji` (or a removal) as `author`'s reaction if it is newer than the one there.
/// Returns false if the message is unknown or the one there is as new or newer.
async fn upsert_reaction(
    tx: &mut Transaction<'_, Sqlite>,
    message: &MessageId,
    author: &RecipientId,
    emoji: &str,
    sent_at: i64,
) -> Result<bool, DbError> {
    let done = sqlx::query(
        "INSERT INTO reactions (message, author, emoji, sent_at_ms) \
             SELECT seq, ?, ?, ? FROM messages WHERE id = ? \
         ON CONFLICT (message, author) DO UPDATE \
             SET emoji = excluded.emoji, sent_at_ms = excluded.sent_at_ms \
             WHERE excluded.sent_at_ms > reactions.sent_at_ms",
    )
    .bind(author.as_str())
    .bind(emoji)
    .bind(sent_at)
    .bind(message.as_str())
    .execute(&mut **tx)
    .await?;
    Ok(done.rows_affected() > 0)
}

async fn insert_attachments(
    tx: &mut Transaction<'_, Sqlite>,
    seq: i64,
    attachments: &[NewAttachment],
) -> Result<(), DbError> {
    for (position, attachment) in (0_i64..).zip(attachments) {
        sqlx::query(
            "INSERT INTO attachments (message, position, content_type, size_bytes, width, \
                 height, blurhash, file_name, voice_note, gif, state, pointer) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(seq)
        .bind(position)
        .bind(&attachment.content_type)
        .bind(to_i64(attachment.size_bytes, "size_bytes")?)
        .bind(attachment.width.map(i64::from))
        .bind(attachment.height.map(i64::from))
        .bind(attachment.blurhash.as_deref())
        .bind(attachment.file_name.as_deref())
        .bind(attachment.voice_note)
        .bind(attachment.gif)
        .bind(attachment_state_str(attachment.state))
        .bind(attachment.pointer.as_deref())
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

/// Gives attachments saved without a pointer the one `attachments` has at the same
/// position (a gap, as everywhere in a merge): history imported before imports kept
/// pointers can then be fetched once imported again. A pointer already there stays.
async fn fill_pointers(
    tx: &mut Transaction<'_, Sqlite>,
    seq: i64,
    attachments: &[NewAttachment],
) -> Result<(), DbError> {
    for (position, attachment) in (0_i64..).zip(attachments) {
        let Some(pointer) = attachment.pointer.as_deref() else {
            continue;
        };
        sqlx::query(
            "UPDATE attachments SET pointer = ? \
             WHERE message = ? AND position = ? AND pointer IS NULL",
        )
        .bind(pointer)
        .bind(seq)
        .bind(position)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

fn to_i64(value: u64, what: &'static str) -> Result<i64, DbError> {
    i64::try_from(value).map_err(|_| DbError::Invalid(what))
}

/// Whether `new` may replace `old` (see [`AppDb::set_status`]).
fn status_advances(old: Option<MessageStatus>, new: MessageStatus) -> bool {
    use MessageStatus::{Delivered, Failed, Read, Sending, Sent};
    let rank = |status| match status {
        Sending => 0,
        Sent => 1,
        Delivered => 2,
        Read => 3,
        // Handled below; never compared by rank.
        Failed => -1,
    };
    match (old, new) {
        (None, _) => true,
        (Some(Failed), Failed) => false,
        (Some(Failed), _) => true,
        (Some(old), Failed) => old == Sending,
        (Some(old), new) => rank(new) > rank(old),
    }
}

pub(super) fn kind_str(kind: ChatKind) -> &'static str {
    match kind {
        ChatKind::Direct => "direct",
        ChatKind::Group => "group",
        ChatKind::NoteToSelf => "note_to_self",
    }
}

fn status_str(status: MessageStatus) -> &'static str {
    match status {
        MessageStatus::Sending => "sending",
        MessageStatus::Sent => "sent",
        MessageStatus::Delivered => "delivered",
        MessageStatus::Read => "read",
        MessageStatus::Failed => "failed",
    }
}

pub(super) fn status_from_str(value: &str) -> Option<MessageStatus> {
    [
        MessageStatus::Sending,
        MessageStatus::Sent,
        MessageStatus::Delivered,
        MessageStatus::Read,
        MessageStatus::Failed,
    ]
    .into_iter()
    .find(|status| status_str(*status) == value)
}

pub(super) fn attachment_state_str(state: AttachmentState) -> &'static str {
    match state {
        AttachmentState::NotDownloaded => "not_downloaded",
        AttachmentState::Downloading => "downloading",
        AttachmentState::Ready => "ready",
        AttachmentState::Failed => "failed",
    }
}

#[cfg(test)]
mod tests;
