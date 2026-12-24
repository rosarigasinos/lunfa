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

    /// Whether a hit sorts before this cursor (newest first: by time, then account, then
    /// row, all descending), so it belongs to a later page.
    pub(crate) fn is_after(&self, sent_at_ms: u64, account: &AccountId, seq: i64) -> bool {
        (sent_at_ms, account, seq) < (self.sent_at_ms, &self.account, self.seq)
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

#[cfg(test)]
mod tests {
    use super::*;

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
    fn markers_become_char_offsets() {
        let (text, marks) = unmark("…la \u{2}canción\u{3} de \u{2}ayer\u{3}", '\u{2}', '\u{3}');
        assert_eq!(text, "…la canción de ayer");
        assert_eq!(marks, vec![[4, 7], [15, 4]]);
    }

    #[test]
    fn cursors_round_trip_and_order_newest_first() {
        let account = AccountId::try_from("acc-2").unwrap();
        let cursor = Cursor {
            sent_at_ms: 100,
            account: account.clone(),
            seq: 7,
        };
        assert_eq!(Cursor::decode(&cursor.encode()), Some(cursor.clone()));
        assert!(Cursor::decode("x~1~acc-1").is_none());
        let acc1 = AccountId::try_from("acc-1").unwrap();
        assert!(cursor.is_after(99, &account, 99));
        assert!(cursor.is_after(100, &account, 6));
        assert!(cursor.is_after(100, &acc1, 99));
        assert!(!cursor.is_after(100, &account, 7));
        assert!(!cursor.is_after(101, &acc1, 0));
    }

    #[test]
    fn a_long_opening_is_cut_with_an_ellipsis() {
        assert_eq!(opening("corto"), "corto");
        let long = "a ".repeat(100);
        assert!(opening(&long).ends_with(ELLIPSIS));
        assert_eq!(opening(&long).chars().count(), SNIPPET_MAX_CHARS);
    }
}
