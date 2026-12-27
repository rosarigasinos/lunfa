//! The shortcut registry and chat navigation (#41, `SPEC.md` "The Telegram feel").
//!
//! - [`ACTIONS`] is the one list of keyboard actions: id, label and default keys. QML binds
//!   its `Shortcut`s from it and draws the cheat sheet from it; no key is hard-coded there.
//! - [`Shortcuts`] is that list with the person's overrides from `ui-settings.json`
//!   applied (`{"shortcuts": {"next_chat": "Ctrl+J"}}`; an empty string turns one off).
//! - The settings screen changes them: [`key_text`] turns a key press into that text,
//!   [`Shortcuts::assign`] takes it, moving it off any action that had it, and
//!   [`Shortcuts::overrides`] is what gets saved.
//! - [`Recent`] remembers the order chats were opened in, for Ctrl+Tab.
//!
//! Keys use Qt's portable text ("Ctrl+Tab", "Alt+Down"), which Qt maps to Cmd on macOS.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use lunfa_core::ChatId;

/// One keyboard action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Action {
    /// Stable, for overrides and for QML.
    pub(crate) id: &'static str,
    /// What the cheat sheet says it does.
    pub(crate) label: &'static str,
    /// The default keys, in Qt's portable text. The first is the one shown.
    pub(crate) keys: &'static [&'static str],
}

/// Every keyboard action, in cheat-sheet order.
pub(crate) const ACTIONS: &[Action] = &[
    Action {
        id: "next_chat",
        label: "Next chat in the list",
        keys: &["Alt+Down", "Ctrl+PgDown"],
    },
    Action {
        id: "previous_chat",
        label: "Previous chat in the list",
        keys: &["Alt+Up", "Ctrl+PgUp"],
    },
    Action {
        id: "recent_chat",
        label: "Back to the chat you had open before (again to go further back)",
        keys: &["Ctrl+Tab"],
    },
    Action {
        id: "recent_chat_forward",
        label: "Forward again through recent chats",
        keys: &["Ctrl+Shift+Tab", "Ctrl+Backtab"],
    },
    Action {
        id: "reply_older",
        label: "Reply to a message: pick it, going up (again for older ones)",
        keys: &["Ctrl+Up"],
    },
    Action {
        id: "reply_newer",
        label: "Pick a newer message to reply to (past the newest: no reply)",
        keys: &["Ctrl+Down"],
    },
    Action {
        id: "search",
        label: "Search chats (or just start typing)",
        keys: &["Ctrl+F", "Ctrl+K"],
    },
    Action {
        id: "find_in_chat",
        label: "Find in this chat (Enter for older, Shift+Enter for newer)",
        keys: &["Ctrl+Shift+F"],
    },
    Action {
        id: "close",
        label: "Close one layer: this list, an error, the search, then the chat",
        keys: &["Esc"],
    },
    Action {
        id: "shortcuts",
        label: "Show the keyboard shortcuts (also ? when not typing)",
        keys: &["Ctrl+/", "F1"],
    },
    Action {
        id: "new_chat",
        label: "Start a chat with a contact",
        keys: &["Ctrl+N"],
    },
    Action {
        id: "settings",
        label: "Open the settings",
        keys: &["Ctrl+,"],
    },
    Action {
        id: "lock",
        label: "Lock Lunfa (when the app lock is on)",
        keys: &["Ctrl+L"],
    },
    Action {
        id: "quit",
        label: "Quit Lunfa (closing the window keeps it running)",
        keys: &["Ctrl+Q"],
    },
];

/// The longest key text an override may have.
const KEYS_MAX_CHARS: usize = 40;

/// The registry with the person's overrides applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Shortcuts {
    /// For each of [`ACTIONS`], in order, its keys; empty when turned off.
    keys: Vec<Vec<String>>,
}

impl Default for Shortcuts {
    fn default() -> Self {
        Self::with_overrides(&BTreeMap::new())
    }
}

impl Shortcuts {
    /// The defaults, with `overrides` (action id → keys) replacing an action's keys. An
    /// empty value turns the action off. Unknown ids and keys that can't be keys are
    /// ignored, with a warning, so a bad settings file never stops the window.
    pub(crate) fn with_overrides(overrides: &BTreeMap<String, String>) -> Self {
        for id in overrides.keys() {
            if !ACTIONS.iter().any(|a| a.id == id) {
                tracing::warn!(id, "unknown shortcut in the settings; ignoring it");
            }
        }
        let keys = ACTIONS
            .iter()
            .map(|action| match overrides.get(action.id) {
                Some(keys) if keys.trim().is_empty() => Vec::new(),
                Some(keys) if plausible_keys(keys) => vec![keys.trim().to_owned()],
                Some(_) => {
                    tracing::warn!(
                        id = action.id,
                        "a shortcut in the settings can't be keys; using the default"
                    );
                    defaults(action)
                }
                None => defaults(action),
            })
            .collect();
        Self { keys }
    }

    /// The action ids, in cheat-sheet order.
    pub(crate) fn ids(&self) -> Vec<String> {
        ACTIONS.iter().map(|a| a.id.to_owned()).collect()
    }

    /// The labels, in the same order.
    pub(crate) fn labels(&self) -> Vec<String> {
        ACTIONS.iter().map(|a| a.label.to_owned()).collect()
    }

    /// Each action's keys, joined with [`KEYS_SEPARATOR`]; "" for one turned off.
    pub(crate) fn keys(&self) -> Vec<String> {
        self.keys.iter().map(|k| k.join(KEYS_SEPARATOR)).collect()
    }

    /// Each action's default keys, joined like [`Shortcuts::keys`].
    pub(crate) fn default_keys() -> Vec<String> {
        ACTIONS
            .iter()
            .map(|a| a.keys.join(KEYS_SEPARATOR))
            .collect()
    }

    /// One action's keys.
    #[cfg(test)]
    fn keys_of(&self, id: &str) -> Option<&[String]> {
        let index = ACTIONS.iter().position(|a| a.id == id)?;
        self.keys.get(index).map(Vec::as_slice)
    }

    /// Gives action `id` the keys `keys` (one sequence), as its only keys. Any other
    /// action that had the same keys loses them: one key press, one action. Returns
    /// those actions' labels, for the settings screen to say what moved; `None` when `id`
    /// is unknown or `keys` can't be keys.
    pub(crate) fn assign(&mut self, id: &str, keys: &str) -> Option<Vec<&'static str>> {
        let index = ACTIONS.iter().position(|a| a.id == id)?;
        if !plausible_keys(keys) {
            return None;
        }
        let keys = keys.trim().to_owned();
        let mut moved = Vec::new();
        for (other, list) in ACTIONS.iter().zip(self.keys.iter_mut()) {
            if other.id != id && list.iter().any(|k| same_keys(k, &keys)) {
                list.retain(|k| !same_keys(k, &keys));
                moved.push(other.label);
            }
        }
        *self.keys.get_mut(index)? = vec![keys];
        Some(moved)
    }

    /// Turns action `id` off. Returns whether it changed anything.
    pub(crate) fn turn_off(&mut self, id: &str) -> bool {
        let Some(list) = ACTIONS
            .iter()
            .position(|a| a.id == id)
            .and_then(|i| self.keys.get_mut(i))
        else {
            return false;
        };
        let changed = !list.is_empty();
        list.clear();
        changed
    }

    /// Puts action `id` back to its default keys, taking them from any other action that
    /// has them since. Returns the labels of those actions, or `None` for an unknown id.
    pub(crate) fn reset(&mut self, id: &str) -> Option<Vec<&'static str>> {
        let action = ACTIONS.iter().find(|a| a.id == id)?;
        let mut moved = Vec::new();
        for (other, list) in ACTIONS.iter().zip(self.keys.iter_mut()) {
            if other.id != id {
                let before = list.len();
                list.retain(|k| !action.keys.iter().any(|d| same_keys(k, d)));
                if list.len() != before {
                    moved.push(other.label);
                }
            }
        }
        let index = ACTIONS.iter().position(|a| a.id == id)?;
        *self.keys.get_mut(index)? = defaults(action);
        Some(moved)
    }

    /// What differs from the defaults, as `ui-settings.json` keeps it: action id → its
    /// keys, or "" for one turned off. An action with more than one key that isn't the
    /// default keeps its first; the settings screen only ever gives one.
    pub(crate) fn overrides(&self) -> BTreeMap<String, String> {
        ACTIONS
            .iter()
            .zip(&self.keys)
            .filter(|(action, keys)| **keys != defaults(action))
            .map(|(action, keys)| {
                (
                    action.id.to_owned(),
                    keys.first().cloned().unwrap_or_default(),
                )
            })
            .collect()
    }
}

/// Whether two key texts are the same keys ("ctrl+k" and "Ctrl+K" are).
fn same_keys(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

/// Qt's modifier flags (`Qt::KeyboardModifier`), as QML's `event.modifiers` has them.
mod modifier {
    pub(super) const SHIFT: i32 = 0x0200_0000;
    pub(super) const CONTROL: i32 = 0x0400_0000;
    pub(super) const ALT: i32 = 0x0800_0000;
    pub(super) const META: i32 = 0x1000_0000;
}

/// What a key press in the settings screen's "press the new keys" field is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Pressed {
    /// Only a modifier so far: keep listening.
    Modifier,
    /// Keys to assign, in Qt's portable text.
    Keys(String),
    /// Not usable as a shortcut, and why, in words for the screen.
    Refused(&'static str),
}

/// Turns a key press (QML's `event.key` and `event.modifiers`, which are Qt's `Qt::Key`
/// and `Qt::KeyboardModifiers`) into Qt's portable key text, such as "Ctrl+Shift+K". Qt
/// reads "Ctrl" as Cmd on macOS, as it does in the defaults.
///
/// A printable key needs Ctrl, Alt or Meta: alone, or with only Shift, it would type.
/// Function keys may stand alone.
pub(crate) fn key_text(key: i32, modifiers: i32) -> Pressed {
    let Some((name, printable)) = key_name(key) else {
        return if is_modifier_key(key) {
            Pressed::Modifier
        } else {
            Pressed::Refused("Lunfa can't use that key for a shortcut.")
        };
    };
    let ctrl = modifiers & modifier::CONTROL != 0;
    let alt = modifiers & modifier::ALT != 0;
    let meta = modifiers & modifier::META != 0;
    // Shift is part of a symbol ("?" is Shift+/ on most layouts), so it only counts with
    // letters and keys that aren't printable.
    let letter = name.len() == 1 && name.chars().all(|c| c.is_ascii_alphabetic());
    let shift = modifiers & modifier::SHIFT != 0 && (letter || !printable);
    let function = name
        .strip_prefix('F')
        .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
    if !(ctrl || alt || meta || function) {
        return Pressed::Refused(if printable {
            "Use Ctrl or Alt with it: alone, it would type."
        } else {
            "Use Ctrl or Alt with it: alone, it moves around the window."
        });
    }
    let mut text = String::new();
    for (on, part) in [
        (ctrl, "Ctrl+"),
        (alt, "Alt+"),
        (shift, "Shift+"),
        (meta, "Meta+"),
    ] {
        if on {
            text.push_str(part);
        }
    }
    text.push_str(&name);
    Pressed::Keys(text)
}

/// Qt's name for `key`, and whether it types a character; `None` for keys a shortcut
/// can't use. Values are `Qt::Key`'s.
fn key_name(key: i32) -> Option<(String, bool)> {
    let named = match key {
        0x0100_0000 => "Esc",
        0x0100_0001 => "Tab",
        0x0100_0002 => "Backtab",
        0x0100_0003 => "Backspace",
        0x0100_0004 => "Return",
        0x0100_0005 => "Enter",
        0x0100_0006 => "Ins",
        0x0100_0007 => "Del",
        0x0100_0010 => "Home",
        0x0100_0011 => "End",
        0x0100_0012 => "Left",
        0x0100_0013 => "Up",
        0x0100_0014 => "Right",
        0x0100_0015 => "Down",
        0x0100_0016 => "PgUp",
        0x0100_0017 => "PgDown",
        0x20 => return Some(("Space".to_owned(), true)),
        // F1 to F35.
        0x0100_0030..=0x0100_0052 => return Some((format!("F{}", key - 0x0100_0030 + 1), false)),
        // Printable ASCII: digits, upper-case letters (Qt's key for a and A), symbols. "+"
        // and "," are fine: Qt reads "Ctrl++" and "Ctrl+,".
        0x21..=0x7e => {
            let c = char::from(u8::try_from(key).ok()?);
            return Some((c.to_string(), true));
        }
        _ => return None,
    };
    Some((named.to_owned(), false))
}

/// Shift, Ctrl, Meta, Alt, AltGr, CapsLock and friends: pressed on their own while the
/// person builds a combination.
fn is_modifier_key(key: i32) -> bool {
    (0x0100_0020..=0x0100_0026).contains(&key) || key == 0x0100_1103
}

/// Between two key sequences of one action, as QML reads them. A comma alone can be a key
/// ("Ctrl+,"), a comma and a space can't.
pub(crate) const KEYS_SEPARATOR: &str = ", ";

fn defaults(action: &Action) -> Vec<String> {
    action.keys.iter().map(|k| (*k).to_owned()).collect()
}

/// Whether `keys` looks like Qt key text: short, one sequence, no empty part. Qt itself
/// ignores what it can't parse; this only keeps nonsense out of the cheat sheet.
fn plausible_keys(keys: &str) -> bool {
    let keys = keys.trim();
    !keys.is_empty()
        && keys.chars().count() <= KEYS_MAX_CHARS
        && !keys.contains(KEYS_SEPARATOR)
        && !keys.chars().any(char::is_control)
        // "Ctrl++" is Ctrl and the plus key; "Ctrl+" alone is nothing.
        && !(keys.ends_with('+') && !keys.ends_with("++"))
}

/// The chat `step` places away from `current` in `order` (the chat list's order),
/// stopping at either end; the first chat when none is open.
pub(crate) fn adjacent(order: &[ChatId], current: Option<&ChatId>, step: i32) -> Option<ChatId> {
    let Some(current) = current.and_then(|c| order.iter().position(|o| o == c)) else {
        return order.first().cloned();
    };
    let last = order.len().saturating_sub(1);
    let target = if step < 0 {
        current.saturating_sub(usize::try_from(step.unsigned_abs()).unwrap_or(usize::MAX))
    } else {
        current
            .saturating_add(usize::try_from(step).unwrap_or(usize::MAX))
            .min(last)
    };
    (target != current)
        .then(|| order.get(target).cloned())
        .flatten()
}

/// How long after one Ctrl+Tab the next one keeps walking back instead of starting over.
pub(crate) const WALK_WINDOW: Duration = Duration::from_millis(1500);
/// How many chats Ctrl+Tab remembers.
const RECENT_MAX: usize = 20;

/// The chats in the order they were opened, newest first, for Ctrl+Tab.
///
/// Like Alt+Tab: one press goes back to the chat before; presses in quick succession walk
/// further back, and the walk only reorders the list when it settles, so walking doesn't
/// shuffle what it walks through.
#[derive(Debug, Clone, Default)]
pub(crate) struct Recent {
    /// Newest first.
    chats: Vec<ChatId>,
    /// While walking: how far back, and when the last press was.
    walk: Option<(usize, Instant)>,
}

impl Recent {
    /// `chat` was opened, other than by walking.
    pub(crate) fn opened(&mut self, chat: &ChatId) {
        self.settle();
        self.chats.retain(|c| c != chat);
        self.chats.insert(0, chat.clone());
        self.chats.truncate(RECENT_MAX);
    }

    /// `chat` is gone from the list.
    pub(crate) fn forget(&mut self, keep: impl Fn(&ChatId) -> bool) {
        let before = self.chats.len();
        self.chats.retain(|c| keep(c));
        if self.chats.len() != before {
            // The walk's place may point elsewhere now: start over.
            self.walk = None;
        }
    }

    /// One press at `now`: back (`forward` false) or forward through the recent chats.
    /// Returns the chat to open, if there is one to go to.
    pub(crate) fn walk(&mut self, forward: bool, now: Instant) -> Option<ChatId> {
        if self.chats.len() < 2 {
            return None;
        }
        let at = match self.walk {
            Some((at, last)) if now.saturating_duration_since(last) <= WALK_WINDOW => at,
            // A new walk: settle the last one first, so the chat it ended on is newest.
            _ => {
                self.settle();
                0
            }
        };
        let last = self.chats.len().saturating_sub(1);
        let next = if forward {
            if at == 0 { last } else { at.saturating_sub(1) }
        } else if at >= last {
            0
        } else {
            at.saturating_add(1)
        };
        self.walk = Some((next, now));
        self.chats.get(next).cloned()
    }

    /// Ends a walk: the chat it stopped on becomes the newest.
    fn settle(&mut self) {
        if let Some((at, _)) = self.walk.take()
            && at < self.chats.len()
        {
            let chat = self.chats.remove(at);
            self.chats.insert(0, chat);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(s: &str) -> ChatId {
        ChatId::try_from(s).unwrap()
    }

    #[test]
    fn every_action_has_a_unique_id_and_keys() {
        let mut ids: Vec<_> = ACTIONS.iter().map(|a| a.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), ACTIONS.len());
        for action in ACTIONS {
            assert!(!action.keys.is_empty(), "{}", action.id);
            assert!(
                action.keys.iter().all(|k| plausible_keys(k)),
                "{}",
                action.id
            );
        }
        let s = Shortcuts::default();
        assert_eq!(s.ids().len(), s.keys().len());
        assert_eq!(s.keys_of("next_chat").unwrap(), ["Alt+Down", "Ctrl+PgDown"]);
    }

    #[test]
    fn overrides_replace_turn_off_or_are_ignored() {
        let overrides: BTreeMap<String, String> = [
            ("next_chat", "Ctrl+J"),
            ("close", ""),
            ("recent_chat", "Ctrl+"),
            ("no_such_action", "Ctrl+Q"),
        ]
        .into_iter()
        .map(|(a, b)| (a.to_owned(), b.to_owned()))
        .collect();
        let s = Shortcuts::with_overrides(&overrides);
        assert_eq!(s.keys_of("next_chat").unwrap(), ["Ctrl+J"]);
        assert!(s.keys_of("close").unwrap().is_empty(), "turned off");
        assert_eq!(
            s.keys_of("recent_chat").unwrap(),
            ["Ctrl+Tab"],
            "not keys: the default stays"
        );
        assert_eq!(s.ids().len(), ACTIONS.len(), "unknown ids add nothing");
        assert!(plausible_keys("Ctrl++"));
        assert!(!plausible_keys("Ctrl+J, Ctrl+K"));
    }

    const CTRL: i32 = modifier::CONTROL;
    const SHIFT: i32 = modifier::SHIFT;

    #[test]
    fn key_presses_become_qt_key_text() {
        let keys = |key, mods| match key_text(key, mods) {
            Pressed::Keys(text) => text,
            other => panic!("{other:?}"),
        };
        assert_eq!(keys(0x4b, CTRL), "Ctrl+K");
        assert_eq!(keys(0x4b, CTRL | SHIFT | modifier::ALT), "Ctrl+Alt+Shift+K");
        assert_eq!(keys(0x0100_0015, modifier::ALT), "Alt+Down");
        assert_eq!(keys(0x0100_0017, CTRL), "Ctrl+PgDown");
        assert_eq!(keys(0x2c, CTRL), "Ctrl+,");
        // "?" already holds the Shift it took to type it.
        assert_eq!(keys(0x3f, CTRL | SHIFT), "Ctrl+?");
        assert_eq!(keys(0x0100_0031, 0), "F2", "function keys may stand alone");
        assert_eq!(keys(0x0100_0001, CTRL | SHIFT), "Ctrl+Shift+Tab");
        assert_eq!(
            key_text(0x0100_0021, CTRL),
            Pressed::Modifier,
            "Ctrl, still held"
        );
        assert!(
            matches!(key_text(0x4b, 0), Pressed::Refused(_)),
            "it would type"
        );
        assert!(matches!(key_text(0x4b, SHIFT), Pressed::Refused(_)));
        assert!(
            matches!(key_text(0x0100_0013, 0), Pressed::Refused(_)),
            "plain Up"
        );
        assert!(
            matches!(key_text(0x0100_00ff, CTRL), Pressed::Refused(_)),
            "unknown key"
        );
    }

    #[test]
    fn assigning_keys_moves_them_off_the_action_that_had_them() {
        let mut s = Shortcuts::default();
        // Ctrl+K is search's second key: it moves; search keeps Ctrl+F.
        assert_eq!(
            s.assign("next_chat", "ctrl+k"),
            Some(vec!["Search chats (or just start typing)"])
        );
        assert_eq!(s.keys_of("next_chat").unwrap(), ["ctrl+k"]);
        assert_eq!(s.keys_of("search").unwrap(), ["Ctrl+F"]);
        assert_eq!(s.assign("next_chat", "Ctrl+J"), Some(vec![]));
        assert_eq!(s.assign("nope", "Ctrl+J"), None);
        assert_eq!(s.assign("next_chat", "Ctrl+"), None);
        assert!(s.turn_off("close"));
        assert!(!s.turn_off("close"));
        let saved = s.overrides();
        assert_eq!(saved.get("next_chat").map(String::as_str), Some("Ctrl+J"));
        assert_eq!(saved.get("close").map(String::as_str), Some(""));
        assert_eq!(
            saved.get("search").map(String::as_str),
            Some("Ctrl+F"),
            "search lost Ctrl+K"
        );
        // What was saved reads back the same.
        assert_eq!(Shortcuts::with_overrides(&saved), s);
    }

    #[test]
    fn reset_puts_the_defaults_back_and_takes_them_from_others() {
        let mut s = Shortcuts::default();
        s.assign("search", "Ctrl+J").unwrap();
        s.assign("close", "Ctrl+F").unwrap();
        assert_eq!(
            s.reset("search"),
            Some(vec![
                "Close one layer: this list, an error, the search, then the chat"
            ])
        );
        assert_eq!(s.keys_of("search").unwrap(), ["Ctrl+F", "Ctrl+K"]);
        assert!(s.keys_of("close").unwrap().is_empty());
        assert_eq!(s.reset("close"), Some(vec![]));
        assert_eq!(s, Shortcuts::default());
        assert!(s.overrides().is_empty());
        assert_eq!(Shortcuts::default_keys(), Shortcuts::default().keys());
    }

    #[test]
    fn adjacent_chats_stop_at_the_ends() {
        let order = [id("a"), id("b"), id("c")];
        assert_eq!(adjacent(&order, None, 1), Some(id("a")));
        assert_eq!(adjacent(&order, Some(&id("a")), 1), Some(id("b")));
        assert_eq!(adjacent(&order, Some(&id("b")), -1), Some(id("a")));
        assert_eq!(adjacent(&order, Some(&id("a")), -1), None);
        assert_eq!(adjacent(&order, Some(&id("c")), 1), None);
        assert_eq!(adjacent(&[], None, 1), None);
        assert_eq!(
            adjacent(&order, Some(&id("gone")), 1),
            Some(id("a")),
            "a chat not in the list counts as none"
        );
    }

    #[test]
    fn ctrl_tab_walks_back_then_settles() {
        let t = Instant::now();
        let later = |ms| t + Duration::from_millis(ms);
        let mut r = Recent::default();
        for chat in ["a", "b", "c"] {
            r.opened(&id(chat));
        }
        // Newest first: c, b, a.
        assert_eq!(r.walk(false, t), Some(id("b")), "the chat before");
        assert_eq!(
            r.walk(false, later(300)),
            Some(id("a")),
            "quick: further back"
        );
        assert_eq!(r.walk(false, later(600)), Some(id("c")), "wraps around");
        assert_eq!(r.walk(true, later(900)), Some(id("a")), "and forward");
        // A pause ends the walk on a: now a, c, b.
        assert_eq!(r.walk(false, later(5000)), Some(id("c")));
        // Opening a chat by other means ends a walk too.
        r.opened(&id("b"));
        assert_eq!(r.walk(false, later(5100)), Some(id("c")));
    }

    #[test]
    fn ctrl_tab_needs_two_chats() {
        let mut r = Recent::default();
        assert_eq!(r.walk(false, Instant::now()), None);
        r.opened(&id("a"));
        assert_eq!(r.walk(false, Instant::now()), None);
        r.opened(&id("b"));
        r.forget(|c| c != &id("a"));
        assert_eq!(r.walk(false, Instant::now()), None);
    }
}
