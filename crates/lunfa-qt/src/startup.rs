//! What the window shows while Lunfa starts, and how it's connected afterwards.
//!
//! `SPEC.md`, Startup: "keyring → open database → show UI from the database → connect →
//! drain queue → ready", each step visible with its elapsed time. The core pushes
//! [`StartupState`] as it goes; this module turns that into:
//!
//! - **The startup screen** ([`StartupView::blocking`]): while there is nothing to show
//!   yet (before `show_cached_ui`), and after startup when an account failed to open, until
//!   the person carries on without it. QML draws it only after a short delay, so a fast
//!   start never flashes it.
//! - **The connection line** ([`StartupView::connection`]): once chats are on screen,
//!   "Connecting…" and "Updating…" in the chat list's header instead of a screen. Once the
//!   core reports the account's `connection_state` (#63), the hub follows that instead,
//!   so a reconnect after startup shows too.
//!
//! Each step's time starts from the core's `elapsed_ms` and counts on here, on the Qt
//! thread. A failed step stops startup until Retry (`retry_startup`).
// TODO(#28): Use passphrase, once the passphrase fallback exists.

use std::time::{Duration, Instant};

use lunfa_core::StartupState;

/// The steps the startup screen lists, in order. `starting` and `ready` are not steps:
/// before the first, nothing has begun; after the last, everything is done.
pub(crate) const STEPS: [StartupState; 5] = [
    StartupState::Keyring,
    StartupState::OpenDatabase,
    StartupState::ShowCachedUi,
    StartupState::Connect,
    StartupState::DrainQueue,
];

/// "Not started yet", in [`StartupView::step_ms`].
pub(crate) const NOT_STARTED: i64 = -1;

/// [`step_index`] once ready: one past the last step.
const READY: i32 = 5;
const _: () = assert!(STEPS.len() == 5, "READY must be one past the last step");

/// Where `state` is in [`STEPS`]: -1 before the first step, [`READY`] once ready.
fn step_index(state: StartupState) -> i32 {
    match state {
        StartupState::Starting => -1,
        StartupState::Ready => READY,
        other => STEPS
            .iter()
            .position(|s| *s == other)
            .and_then(|i| i32::try_from(i).ok())
            .unwrap_or(-1),
    }
}

/// The connection line's states, as QML reads them.
pub(crate) mod connection {
    /// Connected, or not connecting yet: the line is hidden.
    pub(crate) const NONE: &str = "";
    /// The network dropped; a reconnect waits (#63).
    pub(crate) const OFFLINE: &str = "offline";
    pub(crate) const CONNECTING: &str = "connecting";
    pub(crate) const CATCHING_UP: &str = "catching_up";
    /// Signal refused this device: it was unlinked from the phone (#50).
    pub(crate) const UNLINKED: &str = "unlinked";
    /// A step after the chats failed: startup waits for Retry.
    pub(crate) const FAILED: &str = "failed";
}

/// Startup as the window sees it.
#[derive(Debug, Clone)]
pub(crate) struct StartupView {
    /// The step under way, as [`step_index`] numbers it.
    step: i32,
    /// When the step under way began.
    step_began: Option<Instant>,
    /// Each step's time in ms: final for steps done, live for the step under way
    /// (refreshed by [`StartupView::tick`]), [`NOT_STARTED`] for the rest.
    step_ms: Vec<i64>,
    /// What went wrong during startup: the step under way's failure, then errors the core
    /// pushed with no request id.
    errors: Vec<String>,
    /// The step under way failed, and startup waits for Retry.
    failed: bool,
    /// The step that was under way when the first error with no request id came (an
    /// account that didn't open), or -1: the screen marks it failed, not done.
    error_step: i32,
    /// The person chose to carry on without what failed.
    dismissed: bool,
    /// The person asked to try the accounts left behind again: their errors, if they
    /// still don't open, come back as startup's.
    retrying: bool,
    /// Ignore the core's startup states: a screenshot is showing a fixed one.
    frozen: bool,
}

impl Default for StartupView {
    fn default() -> Self {
        Self {
            step: -1,
            step_began: None,
            step_ms: vec![NOT_STARTED; STEPS.len()],
            errors: Vec::new(),
            failed: false,
            error_step: -1,
            dismissed: false,
            retrying: false,
            frozen: false,
        }
    }
}

impl StartupView {
    /// The core reports `state`, which had run `elapsed_ms` when it was reported, at
    /// `now`, and `failure` if the step failed. Returns whether anything shown changed.
    ///
    /// Startup only goes forward: a state behind the current one is ignored (a late
    /// answer to `get_startup_state`). The same state again is a failure, or the step
    /// starting over after Retry.
    pub(crate) fn enter(
        &mut self,
        state: StartupState,
        elapsed_ms: u64,
        failure: Option<String>,
        now: Instant,
    ) -> bool {
        if self.frozen {
            return false;
        }
        let next = step_index(state);
        let began = now
            .checked_sub(Duration::from_millis(elapsed_ms))
            .unwrap_or(now);
        if next < self.step {
            return false;
        }
        if next == self.step {
            let failed = failure.is_some();
            let changed = failed || failed != self.failed;
            self.set_failure(failure);
            self.step_began = (next < READY).then_some(began);
            self.tick(now);
            if failed {
                // The step's time stops where it failed.
                self.step_began = None;
            }
            return changed;
        }
        self.finish_step(now);
        // Steps the core skipped (the demo goes straight to ready) took no time.
        let from = usize::try_from(self.step + 1).unwrap_or(0);
        let to = usize::try_from(next).unwrap_or(0).min(STEPS.len());
        for ms in self.step_ms.iter_mut().take(to).skip(from) {
            *ms = 0;
        }
        self.step = next;
        if let Some(ms) = usize::try_from(next)
            .ok()
            .and_then(|i| self.step_ms.get_mut(i))
        {
            *ms = 0;
            self.step_began = Some(began);
        } else {
            self.step_began = None;
        }
        let failed = failure.is_some();
        self.set_failure(failure);
        self.tick(now);
        if failed {
            self.step_began = None;
        }
        true
    }

    /// The step under way's failure: the first of `errors` while it lasts.
    fn set_failure(&mut self, failure: Option<String>) {
        if self.failed && !self.errors.is_empty() {
            self.errors.remove(0);
        }
        self.failed = failure.is_some();
        if let Some(reason) = failure {
            self.errors.insert(0, reason);
            self.dismissed = false;
        }
    }

    /// The step under way failed and waits for Retry.
    pub(crate) fn failed(&self) -> bool {
        self.failed
    }

    /// Fixes the step under way's time at `now`.
    fn finish_step(&mut self, now: Instant) {
        if let (Some(began), Some(ms)) = (
            self.step_began.take(),
            usize::try_from(self.step)
                .ok()
                .and_then(|i| self.step_ms.get_mut(i)),
        ) {
            *ms = millis(now.saturating_duration_since(began));
        }
    }

    /// Refreshes the live time of the step under way. Returns whether it changed.
    pub(crate) fn tick(&mut self, now: Instant) -> bool {
        let Some(began) = self.step_began else {
            return false;
        };
        let Some(ms) = usize::try_from(self.step)
            .ok()
            .and_then(|i| self.step_ms.get_mut(i))
        else {
            return false;
        };
        let live = millis(now.saturating_duration_since(began));
        let changed = *ms != live;
        *ms = live;
        changed
    }

    /// Something failed during startup.
    pub(crate) fn fail(&mut self, message: String) {
        if self.error_step < 0 && (0..READY).contains(&self.step) {
            self.error_step = self.step;
        }
        self.errors.push(message);
        self.dismissed = false;
    }

    /// The person carries on without what failed.
    pub(crate) fn dismiss(&mut self) -> bool {
        if self.failed {
            // Startup is stopped: there is nothing to carry on to.
            return false;
        }
        let changed = !self.dismissed && !self.errors.is_empty();
        self.dismissed = true;
        self.retrying = false;
        changed
    }

    /// Shows `state` and ignores the core's from now on (screenshots only).
    pub(crate) fn freeze_at(
        &mut self,
        state: StartupState,
        elapsed_ms: u64,
        failure: Option<String>,
        now: Instant,
    ) {
        self.frozen = false;
        self.enter(state, elapsed_ms, failure, now);
        self.frozen = true;
    }

    /// Whether errors with no request id still belong to startup.
    pub(crate) fn in_progress(&self) -> bool {
        self.step < READY || self.retrying || (self.has_errors() && !self.dismissed)
    }

    /// Retry once startup is over but accounts were left behind: their errors go, and
    /// the ones that still don't open come back. Returns whether there was anything to
    /// try again (a failed step retries through [`StartupView::failed`] instead).
    pub(crate) fn retry_left_behind(&mut self) -> bool {
        if self.failed || !self.ready() || !self.has_errors() {
            return false;
        }
        self.errors.clear();
        self.error_step = -1;
        self.dismissed = false;
        self.retrying = true;
        true
    }

    pub(crate) fn step(&self) -> i32 {
        self.step
    }

    /// The step to mark failed for an error with no request id, or -1.
    pub(crate) fn error_step(&self) -> i32 {
        self.error_step
    }

    pub(crate) fn step_ms(&self) -> &[i64] {
        &self.step_ms
    }

    pub(crate) fn errors(&self) -> &[String] {
        &self.errors
    }

    fn has_errors(&self) -> bool {
        !self.errors.is_empty()
    }

    pub(crate) fn ready(&self) -> bool {
        self.step == READY
    }

    /// Whether the startup screen covers the window: nothing to show yet (a step before
    /// the chats failed included), or startup is over and something failed that the
    /// person hasn't seen. A failure once chats show doesn't hide them: the connection
    /// line says so, with Retry.
    pub(crate) fn blocking(&self) -> bool {
        self.step < step_index(StartupState::ShowCachedUi)
            || (self.ready() && self.has_errors() && !self.dismissed)
    }

    /// The connection line, once chats are on screen.
    pub(crate) fn connection(&self) -> &'static str {
        if self.failed && self.step >= step_index(StartupState::ShowCachedUi) {
            return connection::FAILED;
        }
        match self.step {
            s if s == step_index(StartupState::Connect) => connection::CONNECTING,
            s if s == step_index(StartupState::DrainQueue) => connection::CATCHING_UP,
            _ => connection::NONE,
        }
    }
}

fn millis(d: Duration) -> i64 {
    i64::try_from(d.as_millis()).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(start: Instant, ms: u64) -> Instant {
        start + Duration::from_millis(ms)
    }

    #[test]
    fn each_step_keeps_its_own_time() {
        let t = Instant::now();
        let mut view = StartupView::default();
        assert!(view.blocking(), "nothing to show before the first step");
        assert!(view.enter(StartupState::Keyring, 0, None, t));
        assert!(view.tick(at(t, 1200)));
        assert_eq!(view.step_ms()[0], 1200, "the step under way counts up");
        assert!(view.enter(StartupState::OpenDatabase, 0, None, at(t, 1500)));
        assert!(view.enter(StartupState::ShowCachedUi, 0, None, at(t, 1540)));
        assert!(!view.blocking(), "chats can show from here");
        assert!(view.enter(StartupState::Connect, 0, None, at(t, 1600)));
        assert_eq!(view.connection(), connection::CONNECTING);
        assert!(view.enter(StartupState::DrainQueue, 0, None, at(t, 2600)));
        assert_eq!(view.connection(), connection::CATCHING_UP);
        assert!(view.enter(StartupState::Ready, 0, None, at(t, 2900)));
        assert_eq!(view.step_ms(), [1500, 40, 60, 1000, 300]);
        assert_eq!(view.connection(), connection::NONE);
        assert!(!view.tick(at(t, 9000)), "nothing counts once ready");
        assert!(!view.in_progress());
    }

    #[test]
    fn retry_tries_the_accounts_left_behind_and_shows_those_that_still_fail() {
        let t = Instant::now();
        let mut view = StartupView::default();
        view.enter(StartupState::Keyring, 0, None, t);
        view.enter(StartupState::Ready, 0, None, at(t, 10));
        view.fail(String::from("account acc-2 did not open"));
        assert!(view.blocking());
        assert!(view.retry_left_behind());
        assert!(view.errors().is_empty());
        assert!(!view.blocking(), "chats show while it tries");
        // Still broken: back on screen.
        assert!(view.in_progress(), "its error is startup's again");
        view.fail(String::from("account acc-2 did not open"));
        assert!(view.blocking());
        assert!(view.dismiss());
        assert!(!view.in_progress());
    }

    #[test]
    fn another_lunfa_running_shows_before_the_first_step_and_clears_when_it_quits() {
        let t = Instant::now();
        let mut view = StartupView::default();
        let reason = String::from("Lunfa is already running with this data");
        assert!(view.enter(StartupState::Starting, 0, Some(reason.clone()), t));
        assert!(view.failed());
        assert!(view.blocking());
        assert_eq!(view.errors(), [reason]);
        // The other one quit: the core goes on from `starting`.
        assert!(view.enter(StartupState::Starting, 0, None, at(t, 5000)));
        assert!(!view.failed());
        assert!(view.errors().is_empty());
        assert!(view.enter(StartupState::Keyring, 0, None, at(t, 5000)));
    }

    #[test]
    fn skipped_steps_take_no_time_and_startup_never_goes_back() {
        let t = Instant::now();
        let mut view = StartupView::default();
        // The core today goes keyring → open database → ready.
        view.enter(StartupState::Keyring, 0, None, t);
        view.enter(StartupState::OpenDatabase, 0, None, at(t, 10));
        view.enter(StartupState::Ready, 0, None, at(t, 30));
        assert_eq!(view.step_ms(), [10, 20, 0, 0, 0]);
        assert!(
            !view.enter(StartupState::Keyring, 0, None, at(t, 40)),
            "a late answer to get_startup_state doesn't take it back"
        );
        assert!(view.ready());
        assert!(!view.blocking());
    }

    #[test]
    fn a_failed_account_keeps_the_screen_until_the_person_carries_on() {
        let t = Instant::now();
        let mut view = StartupView::default();
        view.enter(StartupState::Keyring, 0, None, t);
        view.fail("account 1: the keyring didn't answer".into());
        view.enter(StartupState::Ready, 0, None, at(t, 5000));
        assert!(view.blocking(), "the failure stays on screen");
        assert!(view.in_progress());
        assert!(view.dismiss());
        assert!(!view.blocking());
        assert!(!view.in_progress());
        assert!(!view.dismiss(), "only once");
    }

    #[test]
    fn an_error_marks_the_step_it_came_in() {
        let start = Instant::now();
        let mut view = StartupView::default();
        view.fail("before any step".to_owned());
        assert_eq!(view.error_step(), -1);
        view.enter(StartupState::Keyring, 0, None, start);
        view.fail("account a: the keyring did not answer".to_owned());
        view.enter(StartupState::OpenDatabase, 0, None, at(start, 10));
        view.fail("account b: the database did not open".to_owned());
        view.enter(StartupState::Ready, 0, None, at(start, 20));
        // The first error's step: the keyring, not the step under way at the end.
        assert_eq!(view.error_step(), 0);
        assert!(view.blocking());

        let mut late = StartupView::default();
        late.enter(StartupState::Ready, 0, None, start);
        late.fail("after startup".to_owned());
        assert_eq!(late.error_step(), -1);
    }

    #[test]
    fn a_frozen_view_ignores_the_core() {
        let t = Instant::now();
        let mut view = StartupView::default();
        view.freeze_at(StartupState::Keyring, 0, None, t);
        assert!(!view.enter(StartupState::Ready, 0, None, at(t, 10)));
        assert_eq!(view.step(), 0);
    }

    #[test]
    fn a_failed_step_stops_startup_until_it_starts_over() {
        let t = Instant::now();
        let mut view = StartupView::default();
        view.enter(StartupState::ShowCachedUi, 0, None, t);
        view.enter(StartupState::Connect, 0, None, at(t, 100));
        assert!(!view.blocking());
        // The core counts from when the step began: 4 s ago, as far as it knows.
        assert!(view.enter(
            StartupState::Connect,
            4000,
            Some("no network".into()),
            at(t, 4100)
        ));
        assert!(view.failed());
        assert!(!view.blocking(), "the chats stay on screen");
        assert_eq!(view.connection(), connection::FAILED);
        assert_eq!(view.errors(), ["no network"]);
        assert_eq!(view.step_ms()[3], 4000);
        assert!(!view.tick(at(t, 9000)), "a failed step's time stops");
        assert!(!view.dismiss(), "nothing to carry on to");
        // Retry: the step starts over.
        assert!(view.enter(StartupState::Connect, 0, None, at(t, 9000)));
        assert!(!view.failed());
        assert!(view.errors().is_empty());
        assert!(view.tick(at(t, 9250)));
        assert_eq!(view.step_ms()[3], 250);
    }

    #[test]
    fn a_step_before_the_chats_that_fails_covers_the_window() {
        let t = Instant::now();
        let mut view = StartupView::default();
        view.enter(StartupState::Keyring, 60_000, Some("timeout".into()), t);
        assert!(view.blocking());
        assert_eq!(view.connection(), connection::NONE);
    }

    #[test]
    fn the_core_s_elapsed_time_is_the_starting_point() {
        let t = Instant::now();
        let mut view = StartupView::default();
        view.enter(StartupState::Keyring, 1500, None, t);
        assert_eq!(view.step_ms()[0], 1500);
        view.tick(at(t, 500));
        assert_eq!(view.step_ms()[0], 2000);
    }
}
