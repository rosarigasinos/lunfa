//! Web links in message text: found here, so a bubble can make them clickable.
//!
//! Only `http://`, `https://` and `www.` links become links, the ones Signal Desktop and
//! Telegram Desktop open with a click. Nothing else a sender writes can become one: the
//! text around them is escaped (`timeline.rs`), and the link's own text is escaped too.
//! A `www.` link opens as `https://`.
//!
//! The rules follow what people expect from chat apps:
//! - a link starts at the start of the text, after a space, or after `(`, `[`, `<`, `"`
//!   or `'`;
//! - it runs to the next space or `<`, `>`, `"`;
//! - punctuation that ends a sentence (`.`, `,`, `;`, `:`, `!`, `?`, quotes) is not part
//!   of it, nor is a `)` or `]` that closes a bracket opened before the link.

/// Where links start, lowercase.
const STARTS: &[&str] = &["https://", "http://", "www."];

/// One link in a text: its byte range and the URL to open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Link {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) url: String,
}

/// The links in `text`, in order.
pub(crate) fn find(text: &str) -> Vec<Link> {
    let lower = text.to_ascii_lowercase();
    let mut links = Vec::new();
    let mut from = 0usize;
    while from < text.len() {
        let Some((start, prefix)) = next_start(&lower, text, from) else {
            break;
        };
        let end = link_end(text, start);
        let body = text.get(start..end).unwrap_or_default();
        // A scheme or `www.` with nothing that could be a host after it is not a link.
        let host = body.get(prefix.len()..).unwrap_or_default();
        if host.chars().next().is_some_and(char::is_alphanumeric) && end > start {
            let url = if prefix == "www." {
                format!("https://{body}")
            } else {
                body.to_owned()
            };
            links.push(Link { start, end, url });
            from = end;
        } else {
            from = start.saturating_add(prefix.len());
        }
    }
    links
}

/// The next place at or after `from` where a link starts, and which prefix it starts with.
fn next_start<'a>(lower: &str, text: &str, from: usize) -> Option<(usize, &'a str)> {
    let mut best: Option<(usize, &'a str)> = None;
    for prefix in STARTS {
        let mut search = from;
        while let Some(found) = lower.get(search..).and_then(|rest| rest.find(prefix)) {
            let at = search.saturating_add(found);
            if starts_word(text, at) {
                if best.is_none_or(|(b, _)| at < b) {
                    best = Some((at, prefix));
                }
                break;
            }
            search = at.saturating_add(prefix.len());
        }
    }
    best
}

/// Whether a link may start at byte `at`: at the start, or after a space or an opening
/// bracket or quote.
fn starts_word(text: &str, at: usize) -> bool {
    match text.get(..at).and_then(|before| before.chars().next_back()) {
        None => true,
        Some(c) => c.is_whitespace() || matches!(c, '(' | '[' | '<' | '"' | '\''),
    }
}

/// Where the link that starts at byte `start` ends.
fn link_end(text: &str, start: usize) -> usize {
    let rest = text.get(start..).unwrap_or_default();
    let mut end = start;
    for (i, c) in rest.char_indices() {
        if c.is_whitespace() || matches!(c, '<' | '>' | '"') {
            break;
        }
        end = start.saturating_add(i).saturating_add(c.len_utf8());
    }
    // Trim what ends a sentence, and a closing bracket the link didn't open.
    loop {
        let body = text.get(start..end).unwrap_or_default();
        let Some(last) = body.chars().next_back() else {
            return end;
        };
        let trim = match last {
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '*' | '_' => true,
            ')' => body.matches('(').count() < body.matches(')').count(),
            ']' => body.matches('[').count() < body.matches(']').count(),
            _ => false,
        };
        if !trim {
            return end;
        }
        end = end.saturating_sub(last.len_utf8());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn urls(text: &str) -> Vec<String> {
        find(text).into_iter().map(|l| l.url).collect()
    }

    fn spans(text: &str) -> Vec<&str> {
        find(text)
            .into_iter()
            .map(|l| text.get(l.start..l.end).unwrap())
            .collect()
    }

    #[test]
    fn web_links_are_found_and_www_opens_as_https() {
        assert_eq!(
            urls("mirá https://lunfa.example/a?b=1&c=2 y www.example.com/x"),
            [
                "https://lunfa.example/a?b=1&c=2",
                "https://www.example.com/x"
            ]
        );
        assert_eq!(urls("HTTP://EXAMPLE.COM"), ["HTTP://EXAMPLE.COM"]);
    }

    #[test]
    fn sentence_punctuation_and_unopened_brackets_stay_outside() {
        assert_eq!(
            spans("Ver https://a.example/x. Y (https://b.example/y), o \"https://c.example\"!"),
            [
                "https://a.example/x",
                "https://b.example/y",
                "https://c.example"
            ]
        );
        // A bracket the link opened stays in it.
        assert_eq!(
            spans("https://en.wikipedia.org/wiki/Mate_(drink)"),
            ["https://en.wikipedia.org/wiki/Mate_(drink)"]
        );
    }

    #[test]
    fn only_web_links_and_only_at_a_word_start() {
        assert!(urls("javascript:alert(1) file:///etc/passwd ftp://x.example").is_empty());
        assert!(urls("nohttps://a.example awww.example.com").is_empty());
        assert!(urls("https:// y www. y http://").is_empty());
        assert!(urls("").is_empty());
    }

    #[test]
    fn links_after_non_ascii_text_keep_their_byte_ranges() {
        let text = "¡Qué lindo! 🧉 https://ñandú.example/ö";
        assert_eq!(spans(text), ["https://ñandú.example/ö"]);
    }
}
