//! Search over one account's messages (#42): the full-text index for words, the
//! filters, newest first. The core merges accounts ([`crate::search`]).

use sqlx::Row as _;

use super::read::corrupt;
use super::{AppDb, DbError};
use crate::chat::{ChatId, MessageId};
use crate::search::{ELLIPSIS, SNIPPET_WORDS, SearchFilters, SearchKind, opening, unmark};

/// The hit markers FTS5's `snippet()` puts around matched words: control characters
/// that message text can't usefully hold, taken out again by [`unmark`].
const OPEN: char = '\u{2}';
const CLOSE: char = '\u{3}';

/// Where a page of one account's results starts: rows sent before `sent_at_ms`, or at it
/// with a row number below `seq`.
#[derive(Debug, Clone, Copy)]
pub struct SearchFrom {
    /// The time bound.
    pub sent_at_ms: u64,
    /// The row bound at that time: `i64::MAX` takes all of it, `i64::MIN` none.
    pub seq: i64,
}

/// One message found in one account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundMessage {
    /// Its row, for paging.
    pub seq: i64,
    /// The message.
    pub id: MessageId,
    /// Its chat.
    pub chat: ChatId,
    /// The chat's title.
    pub chat_title: String,
    /// Who sent it, if not us.
    pub sender_name: Option<String>,
    /// We sent it.
    pub from_me: bool,
    /// When.
    pub sent_at_ms: u64,
    /// Words around the hit, cut with "…".
    pub snippet: String,
    /// The matched words in `snippet`, `[start, length]` in chars.
    pub highlights: Vec<[u32; 2]>,
}

impl AppDb {
    /// Messages matching `fts` (an FTS5 query from [`crate::search`]; `None` for filters
    /// only) and `filters`, newest first, at most `limit`, from `from` on. Deleted,
    /// expired (`now_ms`), call and group-change rows never match.
    ///
    /// # Errors
    ///
    /// [`DbError::Invalid`] if a time does not fit; [`DbError::Sql`] if the database
    /// cannot be read.
    pub async fn search_messages(
        &self,
        fts: Option<&str>,
        filters: &SearchFilters,
        from: Option<SearchFrom>,
        limit: u32,
        now_ms: u64,
    ) -> Result<Vec<FoundMessage>, DbError> {
        let time = |ms: u64, what| i64::try_from(ms).map_err(|_| DbError::Invalid(what));
        let kind = match filters.kind {
            None => "",
            Some(SearchKind::Media) => {
                "AND EXISTS (SELECT 1 FROM attachments a WHERE a.message = m.seq \
                 AND (a.content_type LIKE 'image/%' OR a.content_type LIKE 'video/%'))"
            }
            Some(SearchKind::Files) => {
                "AND EXISTS (SELECT 1 FROM attachments a WHERE a.message = m.seq \
                 AND a.voice_note = 0 AND a.content_type NOT LIKE 'image/%' \
                 AND a.content_type NOT LIKE 'video/%')"
            }
            Some(SearchKind::Voice) => {
                "AND EXISTS (SELECT 1 FROM attachments a WHERE a.message = m.seq \
                 AND a.voice_note = 1)"
            }
            Some(SearchKind::Links) => "AND (m.body LIKE '%http://%' OR m.body LIKE '%https://%')",
        };
        let (source, text) = if fts.is_some() {
            (
                "messages_fts f JOIN messages m ON m.seq = f.rowid",
                format!(
                    "snippet(messages_fts, 0, char(2), char(3), '{ELLIPSIS}', {SNIPPET_WORDS})"
                ),
            )
        } else {
            ("messages m", "m.body".to_owned())
        };
        let matching = if fts.is_some() {
            "messages_fts MATCH ?"
        } else {
            "? IS NULL"
        };
        // Only constants and the fragments above go into the text; every value is bound.
        let sql = format!(
            "SELECT m.seq, m.id, m.chat, c.title, m.from_me, r.name, m.sent_at_ms, \
                    {text} AS text \
             FROM {source} JOIN chats c ON c.id = m.chat \
             LEFT JOIN recipients r ON r.id = m.author \
             WHERE {matching} \
               AND m.deleted = 0 AND m.view_once = 0 AND m.kind NOT IN ('group_update', 'call') \
               AND (m.expires_at_ms IS NULL OR m.expires_at_ms > ?) \
               AND (? IS NULL OR m.chat = ?) \
               AND (? IS NULL OR m.author = ?) \
               AND (? IS NULL OR m.sent_at_ms >= ?) \
               AND (? IS NULL OR m.sent_at_ms <= ?) \
               AND (? IS NULL OR m.sent_at_ms < ? OR (m.sent_at_ms = ? AND m.seq < ?)) \
               {kind} \
             ORDER BY m.sent_at_ms DESC, m.seq DESC LIMIT ?"
        );
        let chat = filters.chat.as_ref().map(ChatId::as_str);
        let sender = filters.sender.as_ref().map(ChatId::as_str);
        let from_ms = filters.from_ms.map(|ms| time(ms, "from_ms")).transpose()?;
        let to_ms = filters.to_ms.map(|ms| time(ms, "to_ms")).transpose()?;
        let bound = from.map(|f| time(f.sent_at_ms, "before")).transpose()?;
        let bound_seq = from.map(|f| f.seq);
        let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(fts)
            .bind(time(now_ms, "now_ms")?)
            .bind(chat)
            .bind(chat)
            .bind(sender)
            .bind(sender)
            .bind(from_ms)
            .bind(from_ms)
            .bind(to_ms)
            .bind(to_ms)
            .bind(bound)
            .bind(bound)
            .bind(bound)
            .bind(bound_seq)
            .bind(i64::from(limit))
            .fetch_all(&self.pool)
            .await?;
        rows.iter()
            .map(|row| {
                let from_me: bool = row.try_get("from_me")?;
                let text: Option<String> = row.try_get("text")?;
                let (snippet, highlights) = match (fts, text) {
                    (Some(_), Some(marked)) => unmark(&marked, OPEN, CLOSE),
                    (None, Some(body)) => (opening(&body), Vec::new()),
                    (_, None) => (String::new(), Vec::new()),
                };
                let sent_at: i64 = row.try_get("sent_at_ms")?;
                Ok(FoundMessage {
                    seq: row.try_get("seq")?,
                    id: MessageId::try_from(row.try_get::<String, _>("id")?)
                        .map_err(|_| corrupt("messages.id"))?,
                    chat: ChatId::try_from(row.try_get::<String, _>("chat")?)
                        .map_err(|_| corrupt("messages.chat"))?,
                    chat_title: row.try_get("title")?,
                    sender_name: if from_me { None } else { row.try_get("name")? },
                    from_me,
                    sent_at_ms: u64::try_from(sent_at)
                        .map_err(|_| corrupt("messages.sent_at_ms"))?,
                    snippet,
                    highlights,
                })
            })
            .collect()
    }
}
