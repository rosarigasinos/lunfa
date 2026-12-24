//! The app lock (#44): what the lock screen and its settings show. No Qt here.
//!
//! - Turning the lock on sets a passphrase, and each account's key moves from the
//!   keyring into `key.wrapped` (core). A forgotten passphrase means linking again, so
//!   the settings say so before turning it on.
//! - Locked, the window shows only the lock screen; the core keeps running (receiving,
//!   scheduled sends). Notifications name no one meanwhile (`notify.rs`).
//! - At launch with the lock on, startup stops at `passphrase_needed`: the same screen
//!   asks, and `use_passphrase` opens the databases.
//! - Passphrases pass straight through to the core: never kept, logged or shown here.

use lunfa_core::ErrorCode;
use lunfa_core::passphrase::PASSPHRASE_MIN_CHARS;

/// Why the lock screen shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Cover {
    /// It doesn't.
    #[default]
    None,
    /// Startup needs the passphrase to open the databases.
    Startup,
    /// The person (or the idle timer) locked the window.
    Locked,
}

/// The app lock as the UI shows it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct LockView {
    /// The lock is on (a passphrase protects the keys).
    pub(crate) enabled: bool,
    /// The core said the window is locked.
    locked: bool,
    /// Startup waits for the passphrase.
    startup: bool,
    /// An unlock is being checked (Argon2id takes about a second).
    pub(crate) busy: bool,
    /// Why the last unlock failed, for the lock screen; "" for none.
    pub(crate) problem: String,
    /// A settings change (on, off, new passphrase) is under way.
    pub(crate) setting_busy: bool,
    /// Why the last settings change failed; "" for none.
    pub(crate) setting_problem: String,
}

impl LockView {
    /// What covers the window.
    pub(crate) fn cover(&self) -> Cover {
        if self.startup {
            Cover::Startup
        } else if self.locked {
            Cover::Locked
        } else {
            Cover::None
        }
    }

    /// Whether the window is covered: nothing private may show.
    pub(crate) fn covered(&self) -> bool {
        self.cover() != Cover::None
    }

    /// The core's `app_lock` event.
    pub(crate) fn reported(&mut self, enabled: bool, locked: bool) {
        self.enabled = enabled;
        self.locked = locked;
        if !locked {
            self.busy = false;
            self.problem.clear();
        }
    }

    /// Locks at once, before the core answers: the window covers without waiting.
    pub(crate) fn lock_now(&mut self) -> bool {
        if !self.enabled || self.covered() {
            return false;
        }
        self.locked = true;
        self.problem.clear();
        true
    }

    /// Startup stopped for the passphrase (`wrong`: the one tried didn't open the keys).
    pub(crate) fn startup_needs_passphrase(&mut self, wrong: bool) {
        self.startup = true;
        self.enabled = true;
        self.busy = false;
        self.problem = if wrong {
            String::from("That passphrase is not right. Try again.")
        } else {
            String::new()
        };
    }

    /// Startup went past the databases: the passphrase worked, or wasn't needed.
    pub(crate) fn startup_opened(&mut self) {
        if self.startup {
            self.startup = false;
            self.locked = false;
            self.busy = false;
            self.problem.clear();
        }
    }

    /// An unlock is on its way to the core. `false` (and a problem) if it can't be sent.
    pub(crate) fn unlocking(&mut self, passphrase: &str) -> bool {
        if !self.covered() || self.busy {
            return false;
        }
        if passphrase.is_empty() {
            self.problem = String::from("Type your passphrase.");
            return false;
        }
        self.busy = true;
        self.problem.clear();
        true
    }

    /// The core refused to lock (the lock went off meanwhile): uncover.
    pub(crate) fn lock_refused(&mut self) {
        self.locked = false;
    }

    /// The unlock failed.
    pub(crate) fn unlock_failed(&mut self, code: ErrorCode, message: &str) {
        self.busy = false;
        self.problem = match code {
            ErrorCode::WrongPassphrase => String::from("That passphrase is not right. Try again."),
            _ => format!("Couldn't unlock: {message}"),
        };
    }

    /// Checks a new passphrase and its repeat before the core sees them. Returns the
    /// problem, or `None` when they can go.
    pub(crate) fn check_new(passphrase: &str, repeat: &str) -> Option<String> {
        if passphrase.chars().count() < PASSPHRASE_MIN_CHARS {
            return Some(format!(
                "Use at least {PASSPHRASE_MIN_CHARS} characters. A few words you will remember work well."
            ));
        }
        if passphrase != repeat {
            return Some(String::from("The two passphrases are not the same."));
        }
        None
    }

    /// A settings change is on its way. `false` while another is.
    pub(crate) fn changing(&mut self) -> bool {
        if self.setting_busy {
            return false;
        }
        self.setting_busy = true;
        self.setting_problem.clear();
        true
    }

    /// A settings change was refused before it was sent.
    pub(crate) fn refuse(&mut self, problem: String) {
        self.setting_problem = problem;
    }

    /// The settings change worked: the core's `app_lock` event follows (or came).
    pub(crate) fn changed(&mut self, enabled: bool, locked: bool) {
        self.setting_busy = false;
        self.setting_problem.clear();
        self.reported(enabled, locked);
    }

    /// The settings change failed; nothing changed.
    pub(crate) fn change_failed(&mut self, code: ErrorCode, message: &str) {
        self.setting_busy = false;
        self.setting_problem = match code {
            ErrorCode::WrongPassphrase => {
                String::from("That passphrase is not right. Nothing was changed.")
            }
            ErrorCode::NotAllowed => {
                String::from("The app lock changed meanwhile. Nothing was changed.")
            }
            ErrorCode::Keyring => String::from(
                "The system keyring didn't answer while moving the keys. Nothing was changed.",
            ),
            ErrorCode::InvalidCommand => format!(
                "That passphrase can't be used: it needs at least {PASSPHRASE_MIN_CHARS} characters."
            ),
            _ => format!("Nothing was changed: {message}"),
        };
    }
}

/// The idle times auto-lock offers, in minutes (Telegram Desktop's choices); 0 is off.
pub(crate) const AUTO_LOCK_CHOICES: [u32; 5] = [0, 1, 5, 60, 300];

/// Locking the window after a while without use. Off by default. Only does anything
/// while the app lock is on; QML reports use (pointer, keys, window focus) and asks
/// now and then whether it is time.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct AutoLock {
    /// Minutes without use before locking; 0 is off.
    pub(crate) minutes: u32,
    /// When the window was last used, in ms since the epoch.
    pub(crate) last_use_ms: u64,
}

impl AutoLock {
    /// `minutes` as saved, or off when it isn't one of the choices.
    pub(crate) fn with_minutes(minutes: u32) -> Self {
        Self {
            minutes: if AUTO_LOCK_CHOICES.contains(&minutes) {
                minutes
            } else {
                0
            },
            last_use_ms: 0,
        }
    }

    /// The window was used at `now_ms`.
    pub(crate) fn used(&mut self, now_ms: u64) {
        self.last_use_ms = now_ms;
    }

    /// Whether the window has gone unused long enough to lock at `now_ms`.
    pub(crate) fn due(&self, now_ms: u64) -> bool {
        self.minutes > 0
            && now_ms.saturating_sub(self.last_use_ms) >= u64::from(self.minutes) * 60_000
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locking_needs_the_lock_on_and_covers_at_once() {
        let mut lock = LockView::default();
        assert!(!lock.lock_now(), "no lock to lock with");
        lock.reported(true, false);
        assert!(lock.lock_now());
        assert_eq!(lock.cover(), Cover::Locked);
        assert!(!lock.lock_now(), "already locked");
    }

    #[test]
    fn an_unlock_is_checked_once_and_a_wrong_one_says_so() {
        let mut lock = LockView::default();
        lock.reported(true, true);
        assert!(!lock.unlocking(""));
        assert_eq!(lock.problem, "Type your passphrase.");
        assert!(lock.unlocking("correct horse"));
        assert!(!lock.unlocking("again"), "one at a time");
        lock.unlock_failed(ErrorCode::WrongPassphrase, "wrong");
        assert!(!lock.busy);
        assert!(lock.problem.contains("not right"));
        assert!(lock.unlocking("correct horse battery"));
        lock.reported(true, false);
        assert_eq!(lock.cover(), Cover::None);
        assert!(lock.problem.is_empty() && !lock.busy);
    }

    #[test]
    fn startup_asks_until_the_databases_open() {
        let mut lock = LockView::default();
        lock.startup_needs_passphrase(false);
        assert_eq!(lock.cover(), Cover::Startup);
        assert!(lock.enabled);
        assert!(lock.unlocking("correct horse battery"));
        lock.startup_needs_passphrase(true);
        assert!(!lock.busy && lock.problem.contains("not right"));
        lock.startup_opened();
        assert_eq!(lock.cover(), Cover::None);
    }

    #[test]
    fn a_new_passphrase_is_long_enough_and_typed_twice() {
        assert!(LockView::check_new("short", "short").is_some());
        assert!(
            LockView::check_new("correct horse", "correct house")
                .is_some_and(|p| p.contains("not the same"))
        );
        assert_eq!(LockView::check_new("correct horse", "correct horse"), None);
        // Characters, not bytes: eight letters with accents are enough.
        assert_eq!(LockView::check_new("ñandúñan", "ñandúñan"), None);
    }

    #[test]
    fn a_failed_change_leaves_things_as_they_were() {
        let mut lock = LockView::default();
        assert!(lock.changing());
        assert!(!lock.changing(), "one at a time");
        lock.change_failed(ErrorCode::WrongPassphrase, "wrong");
        assert!(!lock.setting_busy && !lock.enabled);
        assert!(lock.setting_problem.contains("Nothing was changed"));
        assert!(lock.changing());
        lock.changed(true, false);
        assert!(lock.enabled && lock.setting_problem.is_empty());
    }

    #[test]
    fn auto_lock_is_off_by_default_and_counts_from_the_last_use() {
        let off = AutoLock::default();
        assert!(!off.due(u64::MAX), "off never locks");

        let mut five = AutoLock::with_minutes(5);
        five.used(1_000);
        assert!(!five.due(1_000 + 5 * 60_000 - 1));
        assert!(five.due(1_000 + 5 * 60_000));
        five.used(1_000 + 4 * 60_000);
        assert!(!five.due(1_000 + 5 * 60_000), "use starts the wait again");

        assert_eq!(AutoLock::with_minutes(7).minutes, 0, "not a choice: off");
    }
}
