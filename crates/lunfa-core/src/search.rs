//! First-class search (#42; `SPEC.md`, "Search (first class)"): one box over every
//! account's messages and chat titles, from the local app databases, offline. Messages
//! are found through the full-text index (`messages_fts`, which ignores diacritics);
//! chat titles are matched here, folded the same way.
//!
//! Results never include messages that have expired (disappearing messages past their
//! time) or deleted ones. Message requests and blocked chats are included, as in
//! Signal Desktop.

use serde::{Deserialize, Serialize};

use crate::chat::{ChatId, ChatSummary, MessageId};
use crate::db::{AppDb, DbError, SearchFrom};
use crate::ids::AccountId;

/// The most results one page holds.
pub const SEARCH_LIMIT_MAX: u32 = 200;
/// Results per page when the command doesn't say.
pub const SEARCH_LIMIT_DEFAULT: u32 = 50;
/// The most matching chats the first page lists.
pub const SEARCH_CHATS_MAX: usize = 20;
/// The longest query, in characters.
pub const SEARCH_QUERY_MAX_CHARS: usize = 200;
/// About how many words a snippet holds around the hit.
pub(crate) const SNIPPET_WORDS: u32 = 12;
/// The most characters of a snippet made without a hit (filters only).
pub(crate) const SNIPPET_MAX_CHARS: usize = 80;
/// What marks a cut snippet.
pub(crate) const ELLIPSIS: &str = "…";

/// What kind of messages to find.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchKind {
    /// With a photo or video.
    Media,
    /// With a file that is neither media nor a voice note.
    Files,
    /// Whose text has a web link.
    Links,
    /// Voice notes (by type: transcripts come with voice-to-text).
    Voice,
}

/// What narrows a search, besides its words.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchFilters {
    /// Only this chat.
    pub chat: Option<ChatId>,
    /// Only this person's messages, by their direct chat.
    pub sender: Option<ChatId>,
    /// Only this kind.
    pub kind: Option<SearchKind>,
    /// Sent at or after this time.
    pub from_ms: Option<u64>,
    /// Sent at or before this time.
    pub to_ms: Option<u64>,
}

/// One message found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchHit {
    /// Whose.
    pub account: AccountId,
    /// Where: open it with `load_messages` `around` the message.
    pub chat: ChatId,
    /// The chat's title.
    pub chat_title: String,
    /// The message.
    pub message: MessageId,
    /// Who sent it, if not us.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender_name: Option<String>,
    /// We sent it.
    pub from_me: bool,
    /// When it was sent.
    pub sent_at_ms: u64,
    /// A few words around the hit. Starts or ends with "…" where it was cut.
    pub snippet: String,
    /// The matched words in `snippet`, as `[start, length]` in Unicode scalar values
    /// (Rust `char`s), not bytes.
    pub highlights: Vec<[u32; 2]>,
}

/// A chat whose title matches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchChat {
    /// Whose.
    pub account: AccountId,
    /// The chat.
    pub chat: ChatSummary,
}

/// One page of messages found, newest first, and where the next starts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchPage {
    /// The messages.
    pub hits: Vec<SearchHit>,
    /// Pass back as `before` for the next page; `None` on the last.
    pub next: Option<String>,
}

/// A search as the core hands it to a backend without app databases (the demo).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchRequest {
    /// What was typed.
    pub query: String,
    /// Only this account, or all.
    pub account: Option<AccountId>,
    /// The filters.
    pub filters: SearchFilters,
    /// The page to start after: a backend's own `next`, passed back unread by the core.
    pub before: Option<String>,
    /// At most this many messages.
    pub limit: u32,
}

/// What a search found: matching chats (first page only) and a page of messages.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchResults {
    /// Chats whose title matches.
    pub chats: Vec<SearchChat>,
    /// The messages.
    pub page: SearchPage,
}

impl SearchFilters {
    /// Whether nothing narrows the search.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Runs a search over the open app databases: each is asked for a page, and the pages
/// are merged newest first.
///
/// # Errors
///
/// [`SearchError::BadCursor`] if `before` is not one of ours; [`SearchError::Db`] if a
/// database cannot be read.
pub(crate) async fn in_databases(
    databases: &[(AccountId, AppDb)],
    request: &SearchRequest,
    now_ms: u64,
) -> Result<SearchResults, SearchError> {
    let cursor = match &request.before {
        Some(text) => Some(Cursor::decode(text).ok_or(SearchError::BadCursor)?),
        None => None,
    };
    let fts = fts_query(&request.query);
    if fts.is_none() && request.filters.is_empty() {
        return Ok(SearchResults::default());
    }
    let wanted = |id: &AccountId| request.account.as_ref().is_none_or(|a| a == id);
    let mut found = Vec::new();
    for (account, db) in databases.iter().filter(|(id, _)| wanted(id)) {
        // Newest first by (time, account, row): at the cursor's own time, an account that
        // sorts below the cursor's has all its rows still to come, one above has none.
        let from = cursor.as_ref().map(|c| SearchFrom {
            sent_at_ms: c.sent_at_ms,
            seq: match account.cmp(&c.account) {
                std::cmp::Ordering::Less => i64::MAX,
                std::cmp::Ordering::Equal => c.seq,
                std::cmp::Ordering::Greater => i64::MIN,
            },
        });
        let rows = db
            .search_messages(
                fts.as_deref(),
                &request.filters,
                from,
                request.limit.saturating_add(1),
                now_ms,
            )
            .await?;
        found.extend(rows.into_iter().map(|row| (account, row)));
    }
    found.sort_by(|(a, x), (b, y)| (y.sent_at_ms, *b, y.seq).cmp(&(x.sent_at_ms, *a, x.seq)));
    let limit = usize::try_from(request.limit).unwrap_or(usize::MAX);
    let more = found.len() > limit;
    found.truncate(limit);
    let next = found.last().filter(|_| more).map(|(account, row)| {
        Cursor {
            sent_at_ms: row.sent_at_ms,
            account: (*account).clone(),
            seq: row.seq,
        }
        .encode()
    });
    let hits = found
        .into_iter()
        .map(|(account, row)| SearchHit {
            account: account.clone(),
            chat: row.chat,
            chat_title: row.chat_title,
            message: row.id,
            sender_name: row.sender_name,
            from_me: row.from_me,
            sent_at_ms: row.sent_at_ms,
            snippet: row.snippet,
            highlights: row.highlights,
        })
        .collect();
    let mut chats = Vec::new();
    let query = words(&request.query);
    if cursor.is_none() && !query.is_empty() {
        for (account, db) in databases.iter().filter(|(id, _)| wanted(id)) {
            for chat in db.chats().await? {
                if chats.len() >= SEARCH_CHATS_MAX {
                    break;
                }
                if title_matches(&chat.title, &query) {
                    chats.push(SearchChat {
                        account: account.clone(),
                        chat,
                    });
                }
            }
        }
    }
    Ok(SearchResults {
        chats,
        page: SearchPage { hits, next },
    })
}

/// Why a search over the app databases failed.
#[derive(Debug, thiserror::Error)]
pub(crate) enum SearchError {
    /// `before` is not a `next` this core gave.
    #[error("before is not a next from an earlier page")]
    BadCursor,
    /// A database could not be read.
    #[error(transparent)]
    Db(#[from] DbError),
}

/// Where a page ends: the last hit's time, account and row. Opaque to the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Cursor {
    pub(crate) sent_at_ms: u64,
    pub(crate) account: AccountId,
    pub(crate) seq: i64,
}

impl Cursor {
    pub(crate) fn encode(&self) -> String {
        format!("{}~{}~{}", self.sent_at_ms, self.seq, self.account)
    }

    pub(crate) fn decode(text: &str) -> Option<Self> {
        let mut parts = text.splitn(3, '~');
        let sent_at_ms = parts.next()?.parse().ok()?;
        let seq = parts.next()?.parse().ok()?;
        let account = AccountId::try_from(parts.next()?).ok()?;
        Some(Self {
            sent_at_ms,
            account,
            seq,
        })
    }
}

/// Turns what was typed into an FTS5 query: every word must match, each as a prefix,
/// and a quoted part as a phrase. Everything is quoted, so FTS5's own syntax (`OR`,
/// `NEAR`, `*`, columns) can't be typed in. `None` when there are no words.
pub(crate) fn fts_query(text: &str) -> Option<String> {
    let mut terms = Vec::new();
    for (n, part) in text.split('"').enumerate() {
        let quoted = n % 2 == 1;
        if quoted {
            let words: Vec<&str> = part
                .split(|c: char| !c.is_alphanumeric())
                .filter(|w| !w.is_empty())
                .collect();
            if !words.is_empty() {
                terms.push(format!("\"{}\"", words.join(" ")));
            }
        } else {
            for word in part
                .split(|c: char| !c.is_alphanumeric())
                .filter(|w| !w.is_empty())
            {
                terms.push(format!("\"{word}\"*"));
            }
        }
    }
    (!terms.is_empty()).then(|| terms.join(" "))
}

/// The words of `text`, folded as the index folds them, for matching chat titles.
pub(crate) fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(fold)
        .collect()
}

/// Lower case, without diacritics, as `unicode61 remove_diacritics 2` folds.
pub(crate) fn fold(word: &str) -> String {
    use unicode_normalization::UnicodeNormalization as _;
    use unicode_normalization::char::is_combining_mark;
    word.nfd()
        .filter(|c| !is_combining_mark(*c))
        .flat_map(char::to_lowercase)
        .collect()
}

/// Whether every query word starts some word of `title`.
pub(crate) fn title_matches(title: &str, query: &[String]) -> bool {
    let title = words(title);
    !query.is_empty()
        && query
            .iter()
            .all(|q| title.iter().any(|w| w.starts_with(q.as_str())))
}

/// Takes the hit markers out of an FTS5 snippet: the text, and where the marked words
/// are, in chars.
pub(crate) fn unmark(marked: &str, open: char, close: char) -> (String, Vec<[u32; 2]>) {
    let mut text = String::with_capacity(marked.len());
    let mut highlights = Vec::new();
    let mut at: u32 = 0;
    let mut start = None;
    for c in marked.chars() {
        if c == open {
            start = Some(at);
        } else if c == close {
            if let Some(s) = start.take() {
                highlights.push([s, at.saturating_sub(s)]);
            }
        } else {
            text.push(c);
            at = at.saturating_add(1);
        }
    }
    (text, highlights)
}

/// The start of `body`, for a hit found by filters alone, cut with "…".
pub(crate) fn opening(body: &str) -> String {
    let mut chars = body.chars();
    let head: String = chars.by_ref().take(SNIPPET_MAX_CHARS).collect();
    if chars.next().is_some() {
        format!("{}{ELLIPSIS}", head.trim_end())
    } else {
        head
    }
}

/// Where `query`'s words match in `text`, as [`SearchHit::highlights`] counts them
/// (`[start, length]` in chars): each word of `text` that starts with a query word,
/// folded as the index folds them. For marking a hit in a message's whole text, where
/// the core's highlights only cover the snippet (find in a chat, #42).
#[must_use]
pub fn match_spans(text: &str, query: &str) -> Vec<[u32; 2]> {
    mark_words(text, &words(query))
}

/// Where the words of `text` that start with a query word are, in chars: the demo's
/// highlights, as FTS5 marks them.
pub(crate) fn mark_words(text: &str, query: &[String]) -> Vec<[u32; 2]> {
    let mut marks = Vec::new();
    let mut word = String::new();
    let mut start = 0u32;
    let mut at = 0u32;
    let mut close = |word: &mut String, start: u32, at: u32| {
        if !word.is_empty() {
            let folded = fold(word);
            if query.iter().any(|q| folded.starts_with(q.as_str())) {
                marks.push([start, at.saturating_sub(start)]);
            }
            word.clear();
        }
    };
    for c in text.chars() {
        if c.is_alphanumeric() {
            if word.is_empty() {
                start = at;
            }
            word.push(c);
        } else {
            close(&mut word, start, at);
        }
        at = at.saturating_add(1);
    }
    close(&mut word, start, at);
    marks
}

/// Whether every query word starts some word of `text` (the demo's match).
pub(crate) fn text_matches(text: &str, query: &[String]) -> bool {
    let text = words(text);
    query
        .iter()
        .all(|q| text.iter().any(|w| w.starts_with(q.as_str())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn match_spans_marks_whole_words_that_start_with_the_query_folded() {
        assert_eq!(
            match_spans("Cabañas Lago Escondido, lagos y LAGOM", "lago"),
            vec![[8, 4], [24, 5], [32, 5]]
        );
        assert_eq!(match_spans("Canción", "cancion"), vec![[0, 7]]);
        assert!(match_spans("hola", "").is_empty());
    }

    #[test]
    fn typed_words_become_quoted_prefixes_and_phrases() {
        assert_eq!(
            fts_query("asado domingo").as_deref(),
            Some("\"asado\"* \"domingo\"*")
        );
        assert_eq!(
            fts_query("\"la canción\" ayer").as_deref(),
            Some("\"la canción\" \"ayer\"*")
        );
        // FTS5 syntax can't be typed in.
        assert_eq!(
            fts_query("a OR b* NEAR(c) body:d").as_deref(),
            Some("\"a\"* \"OR\"* \"b\"* \"NEAR\"* \"c\"* \"body\"* \"d\"*")
        );
        assert_eq!(fts_query("  ¿?  "), None);
        assert_eq!(fts_query("\"unclosed"), Some("\"unclosed\"".into()));
    }

    #[test]
    fn titles_match_by_word_prefix_without_accents() {
        let q = words("marti");
        assert!(title_matches("Martín", &q));
        assert!(title_matches("Asado con Martín", &words("asa MART")));
        assert!(!title_matches("Martín", &words("tin")));
        assert!(!title_matches("Martín", &[]));
    }

    #[test]
    fn the_demo_marks_words_by_prefix_in_chars() {
        let q = words("cancion AYER");
        assert_eq!(
            mark_words("¿La canción de ayer?", &q),
            vec![[4, 7], [15, 4]]
        );
        assert!(text_matches("¿La canción de ayer?", &q));
        assert!(!text_matches("la canción", &q));
    }

    #[test]
    fn markers_become_char_offsets() {
        let (text, marks) = unmark("…la \u{2}canción\u{3} de \u{2}ayer\u{3}", '\u{2}', '\u{3}');
        assert_eq!(text, "…la canción de ayer");
        assert_eq!(marks, vec![[4, 7], [15, 4]]);
    }

    #[test]
    fn cursors_round_trip() {
        let account = AccountId::try_from("acc-2").unwrap();
        let cursor = Cursor {
            sent_at_ms: 100,
            account: account.clone(),
            seq: 7,
        };
        assert_eq!(Cursor::decode(&cursor.encode()), Some(cursor.clone()));
        assert!(Cursor::decode("x~1~acc-1").is_none());
    }

    #[test]
    fn a_long_opening_is_cut_with_an_ellipsis() {
        assert_eq!(opening("corto"), "corto");
        let long = "a ".repeat(100);
        assert!(opening(&long).ends_with(ELLIPSIS));
        assert_eq!(opening(&long).chars().count(), SNIPPET_MAX_CHARS);
    }
}
