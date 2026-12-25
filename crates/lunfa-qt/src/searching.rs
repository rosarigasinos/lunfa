//! Message search (#42), the parts with no Qt and no core: a hit's snippet with its
//! matches in bold, and which answer still counts while the person types.

use crate::timeline::escape;

/// `snippet` as StyledText, escaped, with each `(start, length)` of `highlights` (Unicode
/// scalar offsets into `snippet`, as the core sends them) in bold. Overlapping or
/// out-of-range spans are clipped, never a panic.
pub(crate) fn highlighted(snippet: &str, highlights: &[(usize, usize)]) -> String {
    let chars: Vec<char> = snippet.chars().collect();
    let mut bold = vec![false; chars.len()];
    for &(start, len) in highlights {
        let end = start.saturating_add(len).min(chars.len());
        for b in bold.iter_mut().take(end).skip(start) {
            *b = true;
        }
    }
    let mut out = String::with_capacity(snippet.len() + 16);
    let mut run = String::new();
    let mut in_bold = false;
    for (c, b) in chars.iter().zip(bold) {
        if b != in_bold {
            flush(&mut out, &mut run, in_bold);
            in_bold = b;
        }
        run.push(*c);
    }
    flush(&mut out, &mut run, in_bold);
    out
}

fn flush(out: &mut String, run: &mut String, bold: bool) {
    if run.is_empty() {
        return;
    }
    if bold {
        out.push_str("<b>");
        out.push_str(&escape(run));
        out.push_str("</b>");
    } else {
        out.push_str(&escape(run));
    }
    run.clear();
}

/// The shortest query worth asking the core about: one letter matches nearly
/// everything, and chat names already filter locally.
pub(crate) const MIN_QUERY_CHARS: usize = 2;

/// Whether `query` (trimmed) should go to the core.
pub(crate) fn worth_searching(query: &str) -> bool {
    query.trim().chars().count() >= MIN_QUERY_CHARS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_are_bold_and_the_rest_is_escaped() {
        assert_eq!(
            highlighted("¿el asado <ya>?", &[(4, 5)]),
            "¿el <b>asado</b> &lt;ya&gt;?"
        );
        assert_eq!(
            highlighted("canción y más", &[(0, 7), (10, 3)]),
            "<b>canción</b> y <b>más</b>"
        );
    }

    #[test]
    fn bad_spans_are_clipped_not_a_panic() {
        assert_eq!(highlighted("hola", &[(2, 99)]), "ho<b>la</b>");
        assert_eq!(highlighted("hola", &[(9, 1)]), "hola");
        assert_eq!(highlighted("hola", &[(0, 2), (1, 2)]), "<b>hol</b>a");
        assert_eq!(highlighted("", &[(0, 1)]), "");
    }

    #[test]
    fn one_letter_waits() {
        assert!(!worth_searching(" a "));
        assert!(worth_searching("as"));
        assert!(worth_searching("é😀"));
    }
}
