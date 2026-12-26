//! The history import banner (#31): what the chat list shows while a newly linked
//! account's message history comes over from the phone (Signal's "Transfer message
//! history").
//!
//! The core pushes [`HistoryImport`] states in order: waiting for the phone, downloading,
//! importing, then one end state. This module turns the latest one into the banner's text
//! and progress. The account works meanwhile, so the banner never covers anything: it
//! sits under the chat list's header, and the end states stay until the person closes
//! them, so a failure isn't missed.

use lunfa_core::{HistoryImport, HistoryImportFailure};

use crate::attachments::size_text;

/// What QML draws: which look, the text, and the bar.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Banner {
    /// `""` hidden, `"working"`, `"done"` or `"failed"`.
    pub(crate) kind: &'static str,
    pub(crate) text: String,
    /// 0.0 to 1.0 when the share done is known, -1.0 for a bar that only moves, and
    /// ignored once the import ended.
    pub(crate) progress: f64,
}

impl Banner {
    pub(crate) const HIDDEN: Self = Self {
        kind: "",
        text: String::new(),
        progress: -1.0,
    };
}

/// The latest import state of the account on screen, and whether the person closed it.
#[derive(Debug, Clone, Default)]
pub(crate) struct HistoryView {
    state: Option<HistoryImport>,
    dismissed: bool,
    /// Ignore the core: a screenshot is showing a fixed state.
    frozen: bool,
}

impl HistoryView {
    /// The core reports `state`. Returns whether the import just finished with chats to
    /// show, so the chat list should be read again.
    pub(crate) fn update(&mut self, state: HistoryImport) -> bool {
        if self.frozen {
            return false;
        }
        self.state = Some(state);
        self.dismissed = false;
        matches!(state, HistoryImport::Done { chats, .. } if chats > 0)
    }

    /// The person closed the banner. Only an ended import can be closed: one under way
    /// keeps saying where it is.
    pub(crate) fn dismiss(&mut self) -> bool {
        let ended = self.state.is_some_and(ended);
        if ended && !self.dismissed {
            self.dismissed = true;
            return true;
        }
        false
    }

    /// Another account is on screen now.
    pub(crate) fn clear(&mut self) {
        if !self.frozen {
            *self = Self::default();
        }
    }

    /// Shows `state` and ignores the core from now on (screenshots only).
    pub(crate) fn freeze_at(&mut self, state: HistoryImport) {
        self.update(state);
        self.frozen = true;
    }

    pub(crate) fn banner(&self) -> Banner {
        match self.state {
            Some(state) if !self.dismissed => banner(state),
            _ => Banner::HIDDEN,
        }
    }
}

fn ended(state: HistoryImport) -> bool {
    matches!(
        state,
        HistoryImport::Done { .. } | HistoryImport::NoHistory | HistoryImport::Failed { .. }
    )
}

fn banner(state: HistoryImport) -> Banner {
    let working = |text: String, progress: f64| Banner {
        kind: "working",
        text,
        progress,
    };
    match state {
        HistoryImport::WaitingForPhone => working(
            "Waiting for your phone to send your message history. Keep Signal open on it."
                .to_owned(),
            -1.0,
        ),
        HistoryImport::Downloading {
            received_bytes,
            total_bytes: Some(total),
        } if total > 0 => working(
            format!(
                "Downloading your message history: {} of {}",
                size_text(received_bytes),
                size_text(total)
            ),
            share(received_bytes, total),
        ),
        HistoryImport::Downloading { received_bytes, .. } => working(
            format!(
                "Downloading your message history: {}",
                size_text(received_bytes)
            ),
            -1.0,
        ),
        HistoryImport::Importing { messages } => working(
            format!(
                "Saving your message history: {} so far",
                count(messages, "message", "messages")
            ),
            -1.0,
        ),
        // Only a backup import copies media; its own screen (#266) shows the numbers.
        HistoryImport::CopyingMedia {
            copied_bytes,
            total_bytes,
            ..
        } => working(
            "Copying photos and files from the backup".to_owned(),
            if total_bytes > 0 {
                share(copied_bytes, total_bytes)
            } else {
                -1.0
            },
        ),
        HistoryImport::Done {
            chats,
            messages,
            skipped,
        } => {
            let mut text = format!(
                "Message history imported: {} in {}.",
                count(messages, "message", "messages"),
                count(chats, "chat", "chats")
            );
            if skipped > 0 {
                text.push_str(&format!(
                    " {} left out (disappearing, view-once or unreadable).",
                    count(skipped, "item was", "items were")
                ));
            }
            Banner {
                kind: "done",
                text,
                progress: 1.0,
            }
        }
        HistoryImport::NoHistory => Banner {
            kind: "done",
            text: "Linked without message history: new messages will show from now on.".to_owned(),
            progress: 1.0,
        },
        HistoryImport::Failed { reason } => Banner {
            kind: "failed",
            text: format!(
                "Message history import stopped: {}. Messages already saved stay, and new ones arrive as usual.",
                failure_text(reason)
            ),
            progress: 1.0,
        },
    }
}

fn failure_text(reason: HistoryImportFailure) -> &'static str {
    match reason {
        HistoryImportFailure::PhoneTimedOut => "the phone didn't send it in time",
        HistoryImportFailure::PhoneRelinked => "the phone asked to link again",
        HistoryImportFailure::Download => "it couldn't be downloaded",
        HistoryImportFailure::Archive => "it couldn't be read",
        HistoryImportFailure::NotSaved => "this account's messages aren't open",
    }
}

/// `received` of `total` as a share from 0 to 1, in per mille: integers first (u128, so
/// nothing overflows), then one small exact float.
fn share(received: u64, total: u64) -> f64 {
    let per_mille = u128::from(received.min(total)) * 1000 / u128::from(total.max(1));
    f64::from(u32::try_from(per_mille).unwrap_or(1000)) / 1000.0
}

/// "1 message", "1,200 messages".
fn count(n: u64, one: &str, many: &str) -> String {
    if n == 1 {
        return format!("1 {one}");
    }
    let digits = n.to_string();
    let mut grouped = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(c);
    }
    format!("{grouped} {many}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_state_reads_as_a_sentence() {
        let text = |s| banner(s).text;
        assert!(text(HistoryImport::WaitingForPhone).contains("Keep Signal open"));
        let down = banner(HistoryImport::Downloading {
            received_bytes: 3 * 1024 * 1024,
            total_bytes: Some(12 * 1024 * 1024),
        });
        assert_eq!(
            down.text,
            "Downloading your message history: 3.0 MB of 12.0 MB"
        );
        assert!((down.progress - 0.25).abs() < 1e-9);
        let unknown = banner(HistoryImport::Downloading {
            received_bytes: 2048,
            total_bytes: None,
        });
        assert_eq!(unknown.progress, -1.0, "no total: a bar that only moves");
        assert_eq!(
            text(HistoryImport::Importing { messages: 1200 }),
            "Saving your message history: 1,200 messages so far"
        );
        assert_eq!(
            text(HistoryImport::Done {
                chats: 1,
                messages: 1_234_567,
                skipped: 0
            }),
            "Message history imported: 1,234,567 messages in 1 chat."
        );
        assert!(
            text(HistoryImport::Done {
                chats: 3,
                messages: 10,
                skipped: 1
            })
            .ends_with("1 item was left out (disappearing, view-once or unreadable).")
        );
        let failed = banner(HistoryImport::Failed {
            reason: HistoryImportFailure::PhoneTimedOut,
        });
        assert_eq!(failed.kind, "failed");
        assert!(failed.text.contains("didn't send it in time"));
    }

    #[test]
    fn only_an_ended_import_can_be_closed_and_done_rereads_the_chats() {
        let mut view = HistoryView::default();
        assert_eq!(view.banner(), Banner::HIDDEN);
        assert!(!view.update(HistoryImport::Importing { messages: 5 }));
        assert!(!view.dismiss(), "still under way");
        assert_eq!(view.banner().kind, "working");
        assert!(view.update(HistoryImport::Done {
            chats: 2,
            messages: 5,
            skipped: 0
        }));
        assert!(view.dismiss());
        assert_eq!(view.banner(), Banner::HIDDEN);
        assert!(!view.dismiss(), "already closed");
        assert!(!view.update(HistoryImport::NoHistory), "no chats to read");
        assert_eq!(view.banner().kind, "done", "a new state shows again");
        view.clear();
        assert_eq!(view.banner(), Banner::HIDDEN);
    }

    #[test]
    fn shares_and_counts() {
        assert_eq!(share(0, 0), 0.0);
        assert_eq!(share(u64::MAX, u64::MAX), 1.0);
        assert_eq!(share(5, 3), 1.0);
        assert_eq!(count(999, "x", "xs"), "999 xs");
        assert_eq!(count(1000, "x", "xs"), "1,000 xs");
        assert_eq!(count(0, "x", "xs"), "0 xs");
    }
}
