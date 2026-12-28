//! Reading from the app database (#30, read half): the chat list and timeline pages, in
//! the contract's own types ([`ChatSummary`], [`MessagePage`]), so a backend can answer
//! `ListChats` and `LoadMessages` from disk before the network connects.
//!
//! - **Unread counts are counted, not stored:** messages from others sent after the
//!   chat's read mark (schema 1's `messages_by_chat` index).
//! - **Timeline order** is the sender's clock, then arrival order for equal times, the
//!   same order the importer and live messages write in.
//! - **An attachment's id** is its position in the message (`"0"`, `"1"`, ...), stable
//!   because a saved message's attachments never change order.

use sqlx::Row as _;
use sqlx::sqlite::SqliteRow;

use super::{AppDb, DbError};
use crate::backend::{MessagePage, NewerPage};
use crate::chat::{
    AttachmentId, AttachmentState, AttachmentSummary, ChatId, ChatKind, ChatSummary, DeliveryMiss,
    Mention, Message, MessageExtras, MessageId, MessageKind, MessageStatus, Quote, Reaction,
    SendBlocked,
};

/// What [`AppDb::local_state`] reads: the [`ChatSummary`] fields this device keeps
/// beside a chat's messages.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChatLocalState {
    /// As [`ChatSummary::muted_until_ms`].
    pub muted_until_ms: Option<u64>,
    /// As [`ChatSummary::draft`].
    pub draft: Option<String>,
    /// As [`ChatSummary::scroll_anchor`].
    pub scroll_anchor: Option<(MessageId, i32)>,
    /// As [`ChatSummary::request`], if the chat is a direct one (#208): nobody accepted
    /// it and we sent nothing there.
    pub request: bool,
    /// As [`ChatSummary::blocked`], if the chat is a direct one.
    pub blocked: bool,
    /// As [`ChatSummary::expire_timer_s`] (#38).
    pub expire_timer_s: Option<u32>,
}

impl ChatLocalState {
    /// Copies this into `row`.
    pub fn fill(self, row: &mut ChatSummary) {
        row.muted_until_ms = self.muted_until_ms;
        row.draft = self.draft;
        row.scroll_anchor = self.scroll_anchor;
        let direct = row.kind == ChatKind::Direct;
        row.blocked = direct && self.blocked;
        row.request = direct && self.request && !self.blocked;
        row.expire_timer_s = self.expire_timer_s;
    }
}

/// The chat-list query, ending with `$tail` (a `WHERE` or an `ORDER BY`): one row per
/// chat, with its unread count, newest message and that message's first attachment.
macro_rules! chat_rows {
    ($tail:literal) => {
        concat!(
            "SELECT c.id, c.kind, c.title, c.last_activity_ms, c.muted_until_ms, c.draft, \
                 c.scroll_message, c.scroll_offset_px, \
                 (SELECT count(*) FROM messages u \
                  WHERE u.chat = c.id AND u.from_me = 0 AND u.sent_at_ms > c.read_up_to_ms \
                    AND u.kind NOT IN ('group_update', 'call') AND u.import_batch IS NULL) \
                     AS unread, \
                 m.seq AS last_seq, m.body, m.view_once, \
                 (SELECT json_group_array(json_array(x.start, x.length, coalesce(xr.name, ''))) \
                  FROM mentions x LEFT JOIN recipients xr ON xr.id = x.recipient \
                  WHERE x.message = m.seq) AS last_mentions, a.content_type, a.voice_note, \
                 coalesce(k.blocked, 0) AS blocked, c.expire_timer_s, c.send_blocked, c.local_only, \
                 (c.kind = 'direct' AND NOT c.local_only AND NOT coalesce(k.accepted, 0) \
                   AND NOT EXISTS ( \
                     SELECT 1 FROM messages s WHERE s.chat = c.id AND s.from_me = 1 \
                       AND s.kind != 'group_update' AND s.import_batch IS NULL)) AS request \
             FROM chats c \
             LEFT JOIN chat_consent k ON k.chat = c.id \
             LEFT JOIN messages m ON m.seq = ( \
                 SELECT seq FROM messages WHERE chat = c.id \
                 ORDER BY sent_at_ms DESC, seq DESC LIMIT 1) \
             LEFT JOIN attachments a ON a.message = m.seq AND a.position = 0 ",
            $tail
        )
    };
}

/// The name shown for someone the database has no name for.
const UNKNOWN_NAME: &str = "Unknown";

/// The longest chat-list preview, in characters (the same as the presage backend's).
pub const PREVIEW_MAX_CHARS: usize = 100;

/// Which messages a timeline page holds, from an anchor's (`sent_at_ms`, `seq`).
#[derive(Debug, Clone, Copy)]
enum Window {
    /// Those just before the anchor, going older.
    Before(i64, i64),
    /// The anchor itself and those after it, going newer.
    From(i64, i64),
}

impl AppDb {
    /// The chat list, most recent activity first.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be read, or holds a value schema 1 does not
    /// allow.
    pub async fn chats(&self) -> Result<Vec<ChatSummary>, DbError> {
        let rows = sqlx::query(chat_rows!("ORDER BY c.last_activity_ms DESC, c.id"))
            .fetch_all(&self.pool)
            .await?;
        rows.iter().map(chat_summary).collect()
    }

    /// A page of up to `limit` messages in `chat`, oldest first, ending just before
    /// `before` (or at the newest message). `has_more` says whether older ones remain.
    ///
    /// # Errors
    ///
    /// - [`DbError::NotFound`] if the chat is not saved, or `before` is not a message in it.
    /// - [`DbError::Sql`] if the database cannot be read, or holds a value schema 1 does
    ///   not allow.
    pub async fn messages(
        &self,
        chat: &ChatId,
        before: Option<&MessageId>,
        limit: u32,
    ) -> Result<MessagePage, DbError> {
        let mut conn = self.pool.acquire().await?;
        let known: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM chats WHERE id = ?)")
            .bind(chat.as_str())
            .fetch_one(&mut *conn)
            .await?;
        if !known {
            return Err(DbError::NotFound("chat"));
        }
        // Everything sorts before (i64::MAX, i64::MAX): no `before` means from the newest.
        let (before_sent, before_seq) = match before {
            None => (i64::MAX, i64::MAX),
            Some(id) => sqlx::query_as::<_, (i64, i64)>(
                "SELECT sent_at_ms, seq FROM messages WHERE id = ? AND chat = ?",
            )
            .bind(id.as_str())
            .bind(chat.as_str())
            .fetch_optional(&mut *conn)
            .await?
            .ok_or(DbError::NotFound("message"))?,
        };
        drop(conn);
        let (messages, has_more) = self
            .page(chat, Window::Before(before_sent, before_seq), limit)
            .await?;
        Ok(MessagePage { messages, has_more })
    }

    /// Up to `limit` messages in `chat`, oldest first, starting with `from` itself and
    /// going newer. `has_newer` says whether newer ones remain. With [`AppDb::messages`],
    /// this builds the `after` and `around` windows of `LoadMessages`.
    ///
    /// # Errors
    ///
    /// As [`AppDb::messages`]: [`DbError::NotFound`] if the chat is not saved, or `from`
    /// is not a message in it.
    pub async fn messages_from(
        &self,
        chat: &ChatId,
        from: &MessageId,
        limit: u32,
    ) -> Result<NewerPage, DbError> {
        let mut conn = self.pool.acquire().await?;
        let known: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM chats WHERE id = ?)")
            .bind(chat.as_str())
            .fetch_one(&mut *conn)
            .await?;
        if !known {
            return Err(DbError::NotFound("chat"));
        }
        let (from_sent, from_seq) = sqlx::query_as::<_, (i64, i64)>(
            "SELECT sent_at_ms, seq FROM messages WHERE id = ? AND chat = ?",
        )
        .bind(from.as_str())
        .bind(chat.as_str())
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(DbError::NotFound("message"))?;
        drop(conn);
        let (messages, has_newer) = self
            .page(chat, Window::From(from_sent, from_seq), limit)
            .await?;
        Ok(NewerPage {
            messages,
            has_newer,
        })
    }

    /// Until when `chat` is muted ([`ChatSummary::muted_until_ms`]); `None` if it isn't,
    /// or is not saved. For a backend that builds a list row elsewhere.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be read, or holds a negative time.
    pub async fn muted_until(&self, chat: &ChatId) -> Result<Option<u64>, DbError> {
        let until: Option<Option<i64>> =
            sqlx::query_scalar("SELECT muted_until_ms FROM chats WHERE id = ?")
                .bind(chat.as_str())
                .fetch_optional(&self.pool)
                .await?;
        until
            .flatten()
            .map(|ms| to_u64(ms, "chats.muted_until_ms"))
            .transpose()
    }

    /// What this device keeps about `chat` beside its messages (mute, draft, scroll
    /// anchor), for a backend that builds a list row elsewhere. All empty for a chat that
    /// is not saved.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be read, or holds a value it does not allow.
    pub async fn local_state(&self, chat: &ChatId) -> Result<ChatLocalState, DbError> {
        let row = sqlx::query(
            "SELECT muted_until_ms, draft, scroll_message, scroll_offset_px, expire_timer_s \
             FROM chats WHERE id = ?",
        )
        .bind(chat.as_str())
        .fetch_optional(&self.pool)
        .await?;
        // Kept per person, so known before the chat's row is saved (a stranger's first
        // message is pushed before the mirror saves it).
        let consent = self.consent(chat).await?;
        let request = !consent.accepted && !self.has_sent_in(chat).await?;
        let Some(row) = row else {
            return Ok(ChatLocalState {
                request,
                blocked: consent.blocked,
                ..ChatLocalState::default()
            });
        };
        Ok(ChatLocalState {
            muted_until_ms: row
                .try_get::<Option<i64>, _>("muted_until_ms")?
                .map(|ms| to_u64(ms, "chats.muted_until_ms"))
                .transpose()?,
            draft: row.try_get("draft")?,
            scroll_anchor: scroll_anchor(&row)?,
            request,
            blocked: consent.blocked,
            expire_timer_s: row
                .try_get::<Option<i64>, _>("expire_timer_s")?
                .map(|v| u32::try_from(v).map_err(|_| corrupt("chats.expire_timer_s")))
                .transpose()?,
        })
    }

    /// One chat's list row; `None` if it is not saved.
    ///
    /// # Errors
    ///
    /// As [`AppDb::chats`].
    pub async fn chat(&self, id: &ChatId) -> Result<Option<ChatSummary>, DbError> {
        // Only this chat's row: counting every chat's unread messages grows with the
        // whole history, and mark_read asks for a row each time.
        let row = sqlx::query(chat_rows!("WHERE c.id = ?"))
            .bind(id.as_str())
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(chat_summary).transpose()
    }

    /// Every message in `chat` sent at or before `up_to_ms`, oldest first, and whether
    /// any was sent after it: what another device's "delete this chat" up to that message
    /// takes.
    ///
    /// # Errors
    ///
    /// [`DbError::Invalid`] if the time does not fit; [`DbError::Sql`] if the database
    /// cannot be read.
    pub async fn messages_through(
        &self,
        chat: &ChatId,
        up_to_ms: u64,
    ) -> Result<(Vec<MessageId>, bool), DbError> {
        let up_to = i64::try_from(up_to_ms).map_err(|_| DbError::Invalid("up_to_ms"))?;
        let ids: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM messages WHERE chat = ? AND sent_at_ms <= ? \
             ORDER BY sent_at_ms, seq",
        )
        .bind(chat.as_str())
        .bind(up_to)
        .fetch_all(&self.pool)
        .await?;
        let later: Option<i64> =
            sqlx::query_scalar("SELECT 1 FROM messages WHERE chat = ? AND sent_at_ms > ? LIMIT 1")
                .bind(chat.as_str())
                .bind(up_to)
                .fetch_optional(&self.pool)
                .await?;
        let ids = ids
            .into_iter()
            .map(|id| MessageId::try_from(id).map_err(|_| corrupt("messages.id")))
            .collect::<Result<_, _>>()?;
        Ok((ids, later.is_some()))
    }

    /// The newest `limit` messages from others in `chat` sent after `after_ms` and up to
    /// `up_to_ms`, oldest first: what moving the read mark from one to the other reads.
    /// Counts what the unread count counts (no chat updates, calls or imported history):
    /// imported messages were never sent to this account, so no receipt or read sync
    /// is owed for them.
    ///
    /// # Errors
    ///
    /// [`DbError::Invalid`] if a time does not fit; [`DbError::Sql`] if the database
    /// cannot be read.
    pub async fn incoming_between(
        &self,
        chat: &ChatId,
        after_ms: u64,
        up_to_ms: u64,
        limit: u32,
    ) -> Result<Vec<MessageId>, DbError> {
        let after = i64::try_from(after_ms).map_err(|_| DbError::Invalid("after_ms"))?;
        let up_to = i64::try_from(up_to_ms).map_err(|_| DbError::Invalid("up_to_ms"))?;
        let ids: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM messages \
             WHERE chat = ? AND from_me = 0 AND sent_at_ms > ? AND sent_at_ms <= ? \
               AND kind NOT IN ('group_update', 'call') AND import_batch IS NULL \
             ORDER BY sent_at_ms DESC, seq DESC LIMIT ?",
        )
        .bind(chat.as_str())
        .bind(after)
        .bind(up_to)
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await?;
        ids.into_iter()
            .rev()
            .map(|id| MessageId::try_from(id).map_err(|_| corrupt("messages.id")))
            .collect()
    }

    /// Whether we ever sent anything in `chat` (a message or a call): Lunfa's sign that
    /// the chat is accepted, so its people may get read receipts and typing. A chat a
    /// stranger started gets neither until we answer. Imported messages (Telegram) don't
    /// count: they were never sent on Signal, so they accept nothing.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be read.
    pub async fn has_sent_in(&self, chat: &ChatId) -> Result<bool, DbError> {
        let sent: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM messages \
             WHERE chat = ? AND from_me = 1 AND kind != 'group_update' \
             AND import_batch IS NULL)",
        )
        .bind(chat.as_str())
        .fetch_one(&self.pool)
        .await?;
        Ok(sent)
    }

    /// One message as the timeline shows it, with its chat; `None` if it is not saved.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be read, or holds a value it does not allow.
    pub async fn message(&self, id: &MessageId) -> Result<Option<Message>, DbError> {
        let found: Option<(String, i64, i64)> =
            sqlx::query_as("SELECT chat, sent_at_ms, seq FROM messages WHERE id = ?")
                .bind(id.as_str())
                .fetch_optional(&self.pool)
                .await?;
        let Some((chat, sent_at, seq)) = found else {
            return Ok(None);
        };
        let chat = ChatId::try_from(chat).map_err(|_| corrupt("messages.chat"))?;
        let (messages, _) = self.page(&chat, Window::From(sent_at, seq), 1).await?;
        Ok(messages.into_iter().next())
    }

    /// Whether `message` is view-once media (#38), opened or not. False for an unknown
    /// message.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be read.
    pub async fn is_view_once(&self, message: &MessageId) -> Result<bool, DbError> {
        let found: Option<bool> = sqlx::query_scalar("SELECT view_once FROM messages WHERE id = ?")
            .bind(message.as_str())
            .fetch_optional(&self.pool)
            .await?;
        Ok(found.unwrap_or(false))
    }

    /// One attachment of a message in `chat`, with the backend's pointer to fetch it;
    /// `None` if there is no such chat, message or attachment.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be read, or holds a value it does not allow.
    pub async fn attachment(
        &self,
        chat: &ChatId,
        message: &MessageId,
        attachment: &AttachmentId,
    ) -> Result<Option<StoredAttachment>, DbError> {
        // Ids are positions ("0", "1", ...); anything else names no attachment.
        let Ok(position) = attachment.as_str().parse::<u32>() else {
            return Ok(None);
        };
        let row = sqlx::query(
            "SELECT a.position, a.content_type, a.size_bytes, a.width, a.height, a.blurhash, \
                 a.file_name, a.voice_note, a.gif, a.state, a.pointer \
             FROM attachments a JOIN messages m ON m.seq = a.message \
             WHERE m.id = ? AND m.chat = ? AND a.position = ?",
        )
        .bind(message.as_str())
        .bind(chat.as_str())
        .bind(i64::from(position))
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        Ok(Some(StoredAttachment {
            summary: self::attachment(&row)?,
            pointer: row.try_get("pointer")?,
        }))
    }

    /// Up to `limit` messages of `chat` in `window`, oldest first, with their
    /// attachments, reactions and mentions, and whether more remain past the far end
    /// (older for [`Window::Before`], newer for [`Window::From`]).
    async fn page(
        &self,
        chat: &ChatId,
        window: Window,
        limit: u32,
    ) -> Result<(Vec<Message>, bool), DbError> {
        let mut conn = self.pool.acquire().await?;
        let me: Option<String> = sqlx::query_scalar("SELECT value FROM account WHERE key = 'me'")
            .fetch_optional(&mut *conn)
            .await?;
        let me = me.as_deref();

        // One more than asked, to know whether more remain. A quote links to the quoted
        // message only when it is saved in the same chat.
        // Two static queries (sqlx takes only audited SQL), alike but for the range.
        macro_rules! page_sql {
            ($range:literal) => {
                concat!(
                    "SELECT m.seq, m.id, m.from_me, m.sent_at_ms, m.body, m.status, r.name, \
                         m.kind, m.edited_at_ms, m.deleted, m.quote_author, \
                         m.expire_timer_s, m.expires_at_ms, m.timer_notice_s, m.safety_notice, m.delivery_issue, m.view_once, m.viewed, \
                         m.quote_sent_at_ms, m.quote_text, m.quote_has_attachments, \
                         q.id AS quote_id, q.seq AS quote_seq, qr.name AS quote_name \
                     FROM messages m LEFT JOIN recipients r ON r.id = m.author \
                     LEFT JOIN messages q ON q.author = m.quote_author \
                         AND q.sent_at_ms = m.quote_sent_at_ms AND q.chat = m.chat \
                     LEFT JOIN recipients qr ON qr.id = m.quote_author \
                     WHERE m.chat = ? AND ",
                    $range,
                    " LIMIT ?"
                )
            };
        }
        let (sql, anchor_sent, anchor_seq) = match window {
            Window::Before(sent, seq) => (
                page_sql!("(m.sent_at_ms, m.seq) < (?, ?) ORDER BY m.sent_at_ms DESC, m.seq DESC"),
                sent,
                seq,
            ),
            Window::From(sent, seq) => (
                page_sql!("(m.sent_at_ms, m.seq) >= (?, ?) ORDER BY m.sent_at_ms, m.seq"),
                sent,
                seq,
            ),
        };
        let rows = sqlx::query(sql)
            .bind(chat.as_str())
            .bind(anchor_sent)
            .bind(anchor_seq)
            .bind(i64::from(limit).saturating_add(1))
            .fetch_all(&mut *conn)
            .await?;
        let more = rows.len() > usize::try_from(limit).unwrap_or(usize::MAX);

        let mut messages = Vec::with_capacity(rows.len());
        let mut seqs = Vec::with_capacity(rows.len());
        let mut quoted = Vec::with_capacity(rows.len());
        for row in rows
            .iter()
            .take(usize::try_from(limit).unwrap_or(usize::MAX))
        {
            seqs.push(row.try_get::<i64, _>("seq")?);
            quoted.push(row.try_get::<Option<i64>, _>("quote_seq")?);
            messages.push(message(row, chat, me)?);
        }
        if matches!(window, Window::Before(..)) {
            messages.reverse();
            seqs.reverse();
            quoted.reverse();
        }

        // All the page's attachments in one query.
        let seq_list = serde_json::to_string(&seqs)
            .map_err(|_| DbError::Invalid("message sequence numbers"))?;
        let attachment_rows = sqlx::query(
            "SELECT message, position, content_type, size_bytes, width, height, blurhash, \
                 file_name, voice_note, gif, state \
             FROM attachments WHERE message IN (SELECT value FROM json_each(?)) \
             ORDER BY message, position",
        )
        .bind(&seq_list)
        .fetch_all(&mut *conn)
        .await?;
        for row in &attachment_rows {
            let seq: i64 = row.try_get("message")?;
            let index = seqs.iter().position(|s| *s == seq);
            if let Some(target) = index.and_then(|i| messages.get_mut(i)) {
                target.attachments.push(attachment(row)?);
            }
        }

        let reaction_rows = sqlx::query(
            "SELECT x.message, x.emoji, x.author, x.sent_at_ms, r.name \
             FROM reactions x LEFT JOIN recipients r ON r.id = x.author \
             WHERE x.message IN (SELECT value FROM json_each(?)) AND x.emoji != '' \
             ORDER BY x.message, x.sent_at_ms",
        )
        .bind(&seq_list)
        .fetch_all(&mut *conn)
        .await?;
        for row in &reaction_rows {
            let seq: i64 = row.try_get("message")?;
            let index = seqs.iter().position(|s| *s == seq);
            if let Some(target) = index.and_then(|i| messages.get_mut(i)) {
                let author: String = row.try_get("author")?;
                let from_me = me == Some(author.as_str());
                target.extras.reactions.push(Reaction {
                    emoji: row.try_get("emoji")?,
                    from_me,
                    sender_name: (!from_me).then(|| name_or_unknown(row)).transpose()?,
                    sent_at_ms: to_u64(row.try_get("sent_at_ms")?, "reactions.sent_at_ms")?,
                });
            }
        }

        let mention_rows = sqlx::query(
            "SELECT x.message, x.start, x.length, x.recipient, r.name \
             FROM mentions x LEFT JOIN recipients r ON r.id = x.recipient \
             WHERE x.message IN (SELECT value FROM json_each(?)) \
             ORDER BY x.message, x.start",
        )
        .bind(&seq_list)
        .fetch_all(&mut *conn)
        .await?;
        for row in &mention_rows {
            let seq: i64 = row.try_get("message")?;
            let index = seqs.iter().position(|s| *s == seq);
            if let Some(target) = index.and_then(|i| messages.get_mut(i)) {
                let recipient: String = row.try_get("recipient")?;
                let range = |column: &'static str| -> Result<u32, DbError> {
                    u32::try_from(row.try_get::<i64, _>(column)?).map_err(|_| corrupt(column))
                };
                target.extras.mentions.push(Mention {
                    start: range("start")?,
                    length: range("length")?,
                    name: name_or_unknown(row)?,
                    is_me: me == Some(recipient.as_str()),
                    recipient: ChatId::try_from(recipient).ok(),
                });
            }
        }

        // A quote of a message with mentions says "@Name" where the placeholder was.
        let quoted_seqs: Vec<i64> = messages
            .iter()
            .zip(&quoted)
            .filter(|(m, _)| {
                m.extras
                    .quote
                    .as_ref()
                    .is_some_and(|q| q.text.contains('\u{FFFC}'))
            })
            .filter_map(|(_, seq)| *seq)
            .collect();
        if messages.iter().any(|m| {
            m.extras
                .quote
                .as_ref()
                .is_some_and(|q| q.text.contains('\u{FFFC}'))
        }) {
            let list = serde_json::to_string(&quoted_seqs)
                .map_err(|_| DbError::Invalid("message sequence numbers"))?;
            let rows = sqlx::query(
                "SELECT x.message, x.start, x.length, r.name \
                 FROM mentions x LEFT JOIN recipients r ON r.id = x.recipient \
                 WHERE x.message IN (SELECT value FROM json_each(?)) \
                 ORDER BY x.message, x.start",
            )
            .bind(&list)
            .fetch_all(&mut *conn)
            .await?;
            let mut by_seq: std::collections::HashMap<i64, Vec<Mention>> =
                std::collections::HashMap::new();
            for row in &rows {
                let range = |column: &'static str| -> Result<u32, DbError> {
                    u32::try_from(row.try_get::<i64, _>(column)?).map_err(|_| corrupt(column))
                };
                by_seq
                    .entry(row.try_get("message")?)
                    .or_default()
                    .push(Mention {
                        start: range("start")?,
                        length: range("length")?,
                        name: name_or_unknown(row)?,
                        is_me: false,
                        recipient: None,
                    });
            }
            for (target, seq) in messages.iter_mut().zip(&quoted) {
                let Some(quote) = target.extras.quote.as_mut() else {
                    continue;
                };
                if quote.text.contains('\u{FFFC}') {
                    let mentions = seq.and_then(|seq| by_seq.get(&seq));
                    quote.text = crate::chat::with_mention_names(
                        &quote.text,
                        mentions.map_or(&[], Vec::as_slice),
                    );
                }
            }
        }

        // Our group messages' delivery (#255), named as the UI shows members.
        let delivery_rows = sqlx::query(
            "SELECT x.message, x.recipient, x.delivered, r.name \
             FROM group_delivery x LEFT JOIN recipients r ON r.id = x.recipient \
             WHERE x.message IN (SELECT value FROM json_each(?)) \
             ORDER BY x.message, r.name, x.recipient",
        )
        .bind(&seq_list)
        .fetch_all(&mut *conn)
        .await?;
        for row in &delivery_rows {
            let seq: i64 = row.try_get("message")?;
            let index = seqs.iter().position(|s| *s == seq);
            if let Some(target) = index.and_then(|i| messages.get_mut(i)) {
                let delivery = target.extras.group_delivery.get_or_insert_default();
                delivery.total = delivery.total.saturating_add(1);
                if row.try_get("delivered")? {
                    delivery.sent = delivery.sent.saturating_add(1);
                } else {
                    let recipient: String = row.try_get("recipient")?;
                    delivery.failed.push(DeliveryMiss {
                        recipient: ChatId::try_from(recipient)
                            .map_err(|_| corrupt("group_delivery.recipient"))?,
                        name: name_or_unknown(row)?,
                    });
                }
            }
        }
        // Group calls (#32): whether each is running, and when it ended.
        let call_rows = sqlx::query(
            "SELECT m.seq, m.sent_at_ms, g.state, g.ended_at_ms \
             FROM group_calls g JOIN messages m ON m.id = g.message \
             WHERE m.seq IN (SELECT value FROM json_each(?))",
        )
        .bind(&seq_list)
        .fetch_all(&mut *conn)
        .await?;
        for row in &call_rows {
            let seq: i64 = row.try_get("seq")?;
            let index = seqs.iter().position(|s| *s == seq);
            if let Some(target) = index.and_then(|i| messages.get_mut(i)) {
                let state: String = row.try_get("state")?;
                target.extras.call_active = state == "active";
                let ended: Option<i64> = row.try_get("ended_at_ms")?;
                if let Some(ended) = ended {
                    let ended = to_u64(ended, "group_calls.ended_at_ms")?;
                    target.extras.call_ended_at_ms = Some(ended);
                    target.text = crate::chat::group_call_ended_text(target.sent_at_ms, ended);
                }
            }
        }
        Ok((messages, more))
    }
}

fn chat_summary(row: &SqliteRow) -> Result<ChatSummary, DbError> {
    let id: String = row.try_get("id")?;
    let kind: String = row.try_get("kind")?;
    let last_seq: Option<i64> = row.try_get("last_seq")?;
    let body: Option<String> = row.try_get("body")?;
    let content_type: Option<String> = row.try_get("content_type")?;
    let voice_note: Option<bool> = row.try_get("voice_note")?;
    let view_once: Option<bool> = row.try_get("view_once")?;
    let mentions = row
        .try_get::<Option<String>, _>("last_mentions")?
        .map(|json| mentions_from_json(&json))
        .transpose()?
        .unwrap_or_default();
    let last_message_preview =
        last_seq.and_then(|_| match body.as_deref().filter(|b| !b.trim().is_empty()) {
            None if view_once == Some(true) => {
                Some(crate::chat::view_once_preview(content_type.as_deref()).to_owned())
            }
            Some(body) if body.contains('\u{FFFC}') => {
                Some(preview(&crate::chat::with_mention_names(body, &mentions)))
            }
            Some(body) => Some(preview(body)),
            None => content_type
                .map(|ct| attachment_preview(&ct, voice_note.unwrap_or(false)).to_owned()),
        });
    Ok(ChatSummary {
        id: ChatId::try_from(id).map_err(|_| corrupt("chats.id"))?,
        kind: kind_from_str(&kind).ok_or_else(|| corrupt("chats.kind"))?,
        title: row.try_get("title")?,
        last_message_preview,
        last_activity_ms: to_u64(row.try_get("last_activity_ms")?, "chats.last_activity_ms")?,
        unread_count: u32::try_from(row.try_get::<i64, _>("unread")?).unwrap_or(u32::MAX),
        muted_until_ms: row
            .try_get::<Option<i64>, _>("muted_until_ms")?
            .map(|ms| to_u64(ms, "chats.muted_until_ms"))
            .transpose()?,
        draft: row.try_get("draft")?,
        scroll_anchor: scroll_anchor(row)?,
        // A blocked chat isn't a request any more: blocking answers it.
        request: row.try_get::<bool, _>("request")? && !row.try_get::<bool, _>("blocked")?,
        blocked: row.try_get("blocked")?,
        expire_timer_s: row
            .try_get::<Option<i64>, _>("expire_timer_s")?
            .map(|v| u32::try_from(v).map_err(|_| corrupt("chats.expire_timer_s")))
            .transpose()?,
        send_blocked: row
            .try_get::<Option<String>, _>("send_blocked")?
            .map(|v| SendBlocked::parse(&v).ok_or_else(|| corrupt("chats.send_blocked")))
            .transpose()?,
        local_only: row.try_get("local_only")?,
    })
}

/// A chat row's scroll anchor: both columns, or neither.
fn scroll_anchor(row: &SqliteRow) -> Result<Option<(MessageId, i32)>, DbError> {
    let message: Option<String> = row.try_get("scroll_message")?;
    let offset: Option<i64> = row.try_get("scroll_offset_px")?;
    match (message, offset) {
        (Some(message), Some(offset)) => Ok(Some((
            MessageId::try_from(message).map_err(|_| corrupt("chats.scroll_message"))?,
            i32::try_from(offset).map_err(|_| corrupt("chats.scroll_offset_px"))?,
        ))),
        _ => Ok(None),
    }
}

/// The row's `name`, or [`UNKNOWN_NAME`].
fn name_or_unknown(row: &SqliteRow) -> Result<String, DbError> {
    Ok(row
        .try_get::<Option<String>, _>("name")?
        .unwrap_or_else(|| UNKNOWN_NAME.to_owned()))
}

fn message(row: &SqliteRow, chat: &ChatId, me: Option<&str>) -> Result<Message, DbError> {
    let id: String = row.try_get("id")?;
    let from_me: bool = row.try_get("from_me")?;
    let status: Option<String> = row.try_get("status")?;
    let status = match status {
        None => None,
        Some(s) => Some(status_from_str(&s).ok_or_else(|| corrupt("messages.status"))?),
    };
    let sender_name: Option<String> = if from_me { None } else { row.try_get("name")? };
    let extras = extras(row, me)?;
    let mut text = row
        .try_get::<Option<String>, _>("body")?
        .unwrap_or_default();
    if extras.kind == MessageKind::TimerChange && text.is_empty() {
        let who = (!from_me).then(|| sender_name.as_deref().unwrap_or(UNKNOWN_NAME));
        text = crate::chat::timer_change_text(who, extras.expire_timer_s);
    }
    Ok(Message {
        id: MessageId::try_from(id).map_err(|_| corrupt("messages.id"))?,
        chat: chat.clone(),
        from_me,
        sender_name,
        text,
        sent_at_ms: to_u64(row.try_get("sent_at_ms")?, "messages.sent_at_ms")?,
        status,
        attachments: Vec::new(),
        extras,
    })
}

/// A message row's kind, quote, edit and delete; reactions and mentions are filled after.
fn extras(row: &SqliteRow, me: Option<&str>) -> Result<MessageExtras, DbError> {
    let kind: String = row.try_get("kind")?;
    let quote = match row.try_get::<Option<i64>, _>("quote_sent_at_ms")? {
        None => None,
        Some(_) => {
            let author: Option<String> = row.try_get("quote_author")?;
            let from_me = author.is_some() && author.as_deref() == me;
            let message = row
                .try_get::<Option<String>, _>("quote_id")?
                .map(|id| MessageId::try_from(id).map_err(|_| corrupt("messages.id")))
                .transpose()?;
            let sender_name = match (from_me, &author) {
                (true, _) | (false, None) => None,
                (false, Some(_)) => Some(
                    row.try_get::<Option<String>, _>("quote_name")?
                        .unwrap_or_else(|| UNKNOWN_NAME.to_owned()),
                ),
            };
            Some(Quote {
                message,
                from_me,
                sender_name,
                text: row
                    .try_get::<Option<String>, _>("quote_text")?
                    .unwrap_or_default(),
                has_attachments: row.try_get("quote_has_attachments")?,
            })
        }
    };
    if row.try_get::<Option<i64>, _>("safety_notice")?.is_some() {
        return Ok(MessageExtras {
            kind: MessageKind::SafetyNumberChange,
            ..MessageExtras::default()
        });
    }
    if row.try_get::<Option<i64>, _>("delivery_issue")?.is_some() {
        return Ok(MessageExtras {
            kind: MessageKind::DeliveryIssue,
            ..MessageExtras::default()
        });
    }
    let notice: Option<i64> = row.try_get("timer_notice_s")?;
    if let Some(timer) = notice {
        // A timer notice (schema 10): the new timer, and nothing else.
        return Ok(MessageExtras {
            kind: MessageKind::TimerChange,
            expire_timer_s: u32::try_from(timer)
                .map_err(|_| corrupt("messages.timer_notice_s"))
                .map(|t| (t > 0).then_some(t))?,
            ..MessageExtras::default()
        });
    }
    Ok(MessageExtras {
        kind: message_kind_from_str(&kind).ok_or_else(|| corrupt("messages.kind"))?,
        reactions: Vec::new(),
        quote,
        edited_at_ms: row
            .try_get::<Option<i64>, _>("edited_at_ms")?
            .map(|v| to_u64(v, "messages.edited_at_ms"))
            .transpose()?,
        deleted: row.try_get("deleted")?,
        mentions: Vec::new(),
        expire_timer_s: row
            .try_get::<Option<i64>, _>("expire_timer_s")?
            .map(|v| u32::try_from(v).map_err(|_| corrupt("messages.expire_timer_s")))
            .transpose()?,
        expires_at_ms: row
            .try_get::<Option<i64>, _>("expires_at_ms")?
            .map(|v| to_u64(v, "messages.expires_at_ms"))
            .transpose()?,
        view_once: row.try_get("view_once")?,
        viewed: row.try_get("viewed")?,
        group_delivery: None,
        call_active: false,
        call_ended_at_ms: None,
        imported_from: imported_from(&row.try_get::<String, _>("id")?),
    })
}

/// Where a message was imported from, by its id (#81): Telegram imports' ids start
/// with `tg:` ([`crate::telegram::telegram_message_id`]).
fn imported_from(id: &str) -> Option<String> {
    id.starts_with("tg:").then(|| "telegram".to_owned())
}

fn message_kind_from_str(value: &str) -> Option<MessageKind> {
    [
        MessageKind::Text,
        MessageKind::Sticker,
        MessageKind::GroupUpdate,
        MessageKind::Call,
        MessageKind::StoryReply,
    ]
    .into_iter()
    .find(|kind| super::write::message_kind_str(*kind) == value)
}

/// An attachment as [`AppDb::attachment`] reads it: what the timeline shows, and the
/// backend's pointer to fetch its bytes.
#[derive(Clone, PartialEq, Eq)]
pub struct StoredAttachment {
    /// What the timeline shows.
    pub summary: AttachmentSummary,
    /// What the backend saved to fetch it ([`NewAttachment::pointer`](super::NewAttachment::pointer));
    /// `None` if it can't be fetched. Holds its key: never log it.
    pub pointer: Option<Vec<u8>>,
}

impl std::fmt::Debug for StoredAttachment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredAttachment")
            .field("summary", &self.summary)
            .field("pointer", &self.pointer.as_ref().map(|_| ".."))
            .finish()
    }
}

pub(super) fn attachment(row: &SqliteRow) -> Result<AttachmentSummary, DbError> {
    let position: i64 = row.try_get("position")?;
    let state: String = row.try_get("state")?;
    let pixels = |column: &'static str| -> Result<Option<u32>, DbError> {
        row.try_get::<Option<i64>, _>(column)?
            .map(|v| u32::try_from(v).map_err(|_| corrupt(column)))
            .transpose()
    };
    Ok(AttachmentSummary {
        id: AttachmentId::try_from(position.to_string())
            .map_err(|_| corrupt("attachments.position"))?,
        content_type: row.try_get("content_type")?,
        size_bytes: to_u64(row.try_get("size_bytes")?, "attachments.size_bytes")?,
        width: pixels("width")?,
        height: pixels("height")?,
        blurhash: row.try_get("blurhash")?,
        file_name: row.try_get("file_name")?,
        voice_note: row.try_get("voice_note")?,
        gif: row.try_get("gif")?,
        state: attachment_state_from_str(&state).ok_or_else(|| corrupt("attachments.state"))?,
    })
}

/// Mentions as the chat list query lists them: `[[start, length, name], …]`.
fn mentions_from_json(json: &str) -> Result<Vec<Mention>, DbError> {
    let rows: Vec<(u32, u32, String)> =
        serde_json::from_str(json).map_err(|_| corrupt("mentions"))?;
    Ok(rows
        .into_iter()
        .map(|(start, length, name)| Mention {
            start,
            length,
            name: if name.is_empty() {
                UNKNOWN_NAME.to_owned()
            } else {
                name
            },
            is_me: false,
            recipient: None,
        })
        .collect())
}

/// The text shortened to one line for the chat list: whitespace collapsed, at most
/// [`PREVIEW_MAX_CHARS`] characters with an ellipsis when cut.
fn preview(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() > PREVIEW_MAX_CHARS {
        let mut short: String = line.chars().take(PREVIEW_MAX_CHARS - 1).collect();
        short.push('…');
        short
    } else {
        line
    }
}

/// The chat-list preview of a message with no text (the demo backend's words).
fn attachment_preview(content_type: &str, voice_note: bool) -> &'static str {
    if voice_note {
        "Voice message"
    } else if content_type.starts_with("image/") {
        "Photo"
    } else {
        "File"
    }
}

fn to_u64(value: i64, what: &'static str) -> Result<u64, DbError> {
    u64::try_from(value).map_err(|_| corrupt(what))
}

/// A value schema 1's checks should have kept out. Names the column, never the value.
pub(super) fn corrupt(column: &'static str) -> DbError {
    DbError::Sql(sqlx::Error::ColumnDecode {
        index: column.to_owned(),
        source: "a value schema 1 does not allow".into(),
    })
}

fn kind_from_str(value: &str) -> Option<ChatKind> {
    [ChatKind::Direct, ChatKind::Group, ChatKind::NoteToSelf]
        .into_iter()
        .find(|kind| super::write::kind_str(*kind) == value)
}

fn status_from_str(value: &str) -> Option<MessageStatus> {
    super::write::status_from_str(value)
}

fn attachment_state_from_str(value: &str) -> Option<AttachmentState> {
    [
        AttachmentState::NotDownloaded,
        AttachmentState::Downloading,
        AttachmentState::Ready,
        AttachmentState::Failed,
    ]
    .into_iter()
    .find(|state| super::write::attachment_state_str(*state) == value)
}

#[cfg(test)]
mod tests;
