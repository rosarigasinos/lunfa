//! The startup screen, the connection line and the history import banner.

use super::*;

/// How many log lines Show log asks for.
const LOG_LINES_SHOWN: u32 = 200;

pub(super) fn tick_startup(hub: &mut UiHub) {
    if hub.startup.tick(Instant::now()) {
        hub.sync_startup();
    }
}

pub(super) fn retry_startup(hub: &mut UiHub) {
    if !hub.startup.failed() {
        // Over, with accounts left behind: the core tries those again.
        if !hub.startup.retry_left_behind() {
            return;
        }
        hub.sync_startup();
    }
    let request_id = hub.request_id();
    hub.submit(Command::RetryStartup { request_id });
}

pub(super) fn show_log(hub: &mut UiHub) {
    let request_id = hub.request_id();
    hub.pending.insert(request_id, Pending::Log);
    hub.submit(Command::GetLog {
        request_id,
        limit: LOG_LINES_SHOWN,
    });
}

pub(super) fn continue_startup(hub: &mut UiHub) {
    if hub.startup.dismiss() {
        hub.sync_startup();
    }
}

pub(super) fn dismiss_history(hub: &mut UiHub) {
    if hub.history.dismiss() {
        hub.sync_history();
    }
}

impl UiHub {
    /// Copies the history banner into the properties QML reads.
    pub(super) fn sync_history(&mut self) {
        let banner = self.history.banner();
        let changed = self.history_kind != banner.kind
            || self.history_text != banner.text
            || self.history_progress.to_bits() != banner.progress.to_bits();
        if changed {
            self.history_kind = banner.kind.to_owned();
            self.history_text = banner.text;
            self.history_progress = banner.progress;
            self.history_changed();
        }
    }

    /// Shows a fixed history import state (`lunfa --preview-history`, for screenshots).
    pub(crate) fn preview_history(&mut self, state: HistoryImport) {
        self.history.freeze_at(state);
        self.sync_history();
    }

    /// Shows a fixed startup state, ignoring the core's (`lunfa --preview-startup`, for
    /// screenshots of the startup screen).
    /// `error` comes during the step it names, as an account's error would.
    pub(crate) fn preview_startup(
        &mut self,
        state: StartupState,
        elapsed_ms: u64,
        error: Option<(StartupState, String)>,
    ) {
        let now = Instant::now();
        match error {
            // An account that didn't open during an earlier step: marked there, and
            // startup went on.
            Some((during, error)) if during != state => {
                self.startup.freeze_at(during, 0, None, now);
                self.startup.fail(error);
                self.startup.freeze_at(state, elapsed_ms, None, now);
            }
            // The step under way failed: startup stopped there, waiting for Retry.
            Some((_, error)) => self.startup.freeze_at(state, elapsed_ms, Some(error), now),
            None => self.startup.freeze_at(state, elapsed_ms, None, now),
        }
        self.sync_startup();
    }

    /// Copies the startup view into the properties QML reads.
    pub(super) fn sync_startup(&mut self) {
        let mut changed = false;
        if self.startup_step != self.startup.step() {
            self.startup_step = self.startup.step();
            changed = true;
        }
        if self.startup_step_ms != self.startup.step_ms() {
            self.startup_step_ms = self.startup.step_ms().to_vec();
            changed = true;
        }
        if self.startup_errors != self.startup.errors() {
            self.startup_errors = self.startup.errors().to_vec();
            changed = true;
        }
        if self.startup_blocking != self.startup.blocking() {
            self.startup_blocking = self.startup.blocking();
            changed = true;
        }
        if self.startup_failed != self.startup.failed() {
            self.startup_failed = self.startup.failed();
            changed = true;
        }
        if self.startup_error_step != self.startup.error_step() {
            self.startup_error_step = self.startup.error_step();
            changed = true;
        }
        if changed {
            self.startup_changed();
        }
        use crate::startup::connection;
        let shown = match self.account_connection {
            // Startup stopped on a failed step: Retry, whatever the socket says.
            _ if self.startup.connection() == connection::FAILED => connection::FAILED,
            Some(ConnectionState::Offline) => connection::OFFLINE,
            Some(ConnectionState::Connecting) => connection::CONNECTING,
            Some(ConnectionState::CatchingUp) => connection::CATCHING_UP,
            Some(ConnectionState::Connected) => connection::NONE,
            Some(ConnectionState::Unlinked) => connection::UNLINKED,
            // Until the core says, startup's steps tell.
            None => self.startup.connection(),
        };
        update!(self.connection = shown.to_owned(), connection_changed);
    }
}
