//! The app lock (#44): the lock screen, unlocking, and turning the lock on and off.
//! What shows is decided in `crate::lock`; this sends the commands and reads the answers.

use lunfa_core::passphrase::Passphrase;

use super::*;
use crate::lock::{AutoLock, Cover, LockView};

/// A change to the app lock, as the settings ask for it. [`UiHub::send_lock`] turns it
/// into the core's command.
#[derive(Debug)]
pub(super) enum LockChange {
    Enable(Passphrase),
    Change { old: Passphrase, new: Passphrase },
    Disable(Passphrase),
}

pub(super) fn unlock_app(hub: &mut UiHub, passphrase: String) {
    let cover = hub.lock.cover();
    let started = hub.lock.unlocking(&passphrase);
    hub.sync_lock();
    if !started {
        return;
    }
    let request_id = hub.request_id();
    hub.pending.insert(request_id, Pending::Unlock);
    let passphrase = Passphrase::new(passphrase);
    match cover {
        // Startup is waiting to open the databases: the passphrase opens them.
        Cover::Startup => hub.submit(Command::UsePassphrase {
            request_id,
            passphrase,
        }),
        Cover::Locked | Cover::None => hub.send_unlock(request_id, passphrase),
    }
}

pub(super) fn lock_app(hub: &mut UiHub) {
    if !hub.lock.lock_now() {
        return;
    }
    // Cover first: nothing private stays on screen while the core answers.
    hub.covered();
    hub.sync_lock();
    let request_id = hub.request_id();
    hub.send_lock_app(request_id);
}

pub(super) fn enable_app_lock(hub: &mut UiHub, passphrase: String, repeat: String) {
    if let Some(problem) = LockView::check_new(&passphrase, &repeat) {
        hub.lock.refuse(problem);
        hub.sync_lock();
        return;
    }
    hub.change_lock(LockChange::Enable(Passphrase::new(passphrase)));
}

pub(super) fn change_app_lock(hub: &mut UiHub, old: String, new: String, repeat: String) {
    if old.is_empty() {
        hub.lock
            .refuse(String::from("Type your passphrase as it is now."));
        hub.sync_lock();
        return;
    }
    if let Some(problem) = LockView::check_new(&new, &repeat) {
        hub.lock.refuse(problem);
        hub.sync_lock();
        return;
    }
    hub.change_lock(LockChange::Change {
        old: Passphrase::new(old),
        new: Passphrase::new(new),
    });
}

pub(super) fn disable_app_lock(hub: &mut UiHub, passphrase: String) {
    if passphrase.is_empty() {
        hub.lock
            .refuse(String::from("Type your passphrase to turn the lock off."));
        hub.sync_lock();
        return;
    }
    hub.change_lock(LockChange::Disable(Passphrase::new(passphrase)));
}

/// "Remove the old copy", with the passphrase typed again: the enable goes again, with the
/// removal. The lock is already on, so the passphrase must open it.
pub(super) fn remove_old_key_copies(hub: &mut UiHub, passphrase: String) {
    if !hub.lock_old_copies {
        return;
    }
    if passphrase.is_empty() {
        hub.lock
            .refuse(String::from("Type your passphrase to remove the old copy."));
        hub.sync_lock();
        return;
    }
    if !hub.lock.changing() {
        return;
    }
    hub.lock_old_copies = false;
    hub.lock_changed();
    hub.sync_lock();
    let request_id = hub.request_id();
    hub.pending.insert(request_id, Pending::LockSetting(true));
    hub.send_lock(
        request_id,
        LockChange::Enable(Passphrase::new(passphrase)),
        true,
    );
}

/// "Not now": the question goes; nothing is sent.
pub(super) fn dismiss_old_key_copies(hub: &mut UiHub) {
    if hub.lock_old_copies {
        hub.lock_old_copies = false;
        hub.lock.refuse(String::new());
        hub.lock_changed();
        hub.sync_lock();
    }
}

pub(super) fn clear_lock_problem(hub: &mut UiHub) {
    hub.lock.refuse(String::new());
    hub.sync_lock();
}

pub(super) fn set_auto_lock(hub: &mut UiHub, minutes: i32) {
    let minutes = u32::try_from(minutes).unwrap_or(0);
    let now = hub.clock.now_ms();
    hub.auto_lock = AutoLock::with_minutes(minutes);
    hub.auto_lock.used(now);
    (hub.save_settings)(Change::AutoLock(hub.auto_lock.minutes));
    hub.sync_lock();
}

pub(super) fn note_activity(hub: &mut UiHub) {
    let now = hub.clock.now_ms();
    hub.auto_lock.used(now);
}

pub(super) fn check_idle(hub: &mut UiHub) {
    if hub.lock.enabled && !hub.lock.covered() && hub.auto_lock.due(hub.clock.now_ms()) {
        lock_app(hub);
    }
}

impl UiHub {
    /// The auto-lock minutes saved last time (0 is off).
    pub(crate) fn set_auto_lock_saved(&mut self, minutes: u32) {
        self.auto_lock = AutoLock::with_minutes(minutes);
        self.auto_lock.used(self.clock.now_ms());
        self.auto_lock_minutes = i32::try_from(self.auto_lock.minutes).unwrap_or(0);
    }

    /// The cover went: notifications may name people again, and the idle wait starts
    /// from now.
    fn uncovered(&mut self) {
        let ops = self.notifications.set_locked(false);
        self.notifier.apply(ops);
        self.auto_lock.used(self.clock.now_ms());
        gif::reopen_gifs(self);
    }

    fn change_lock(&mut self, change: LockChange) {
        if !self.lock.changing() {
            return;
        }
        self.sync_lock();
        let request_id = self.request_id();
        let enabling = matches!(change, LockChange::Enable(_));
        self.pending
            .insert(request_id, Pending::LockSetting(enabling));
        self.send_lock(request_id, change, false);
    }

    /// The window was just covered: let go of what it showed that's private.
    fn covered(&mut self) {
        self.close_viewer();
        video::close_video(self);
        gif::pause_gifs(self);
        self.stop_voice();
        forward::close(self);
        safety::drop_all(self);
        recording::cancel(self);
        let ops = self.notifications.set_locked(true);
        self.notifier.apply(ops);
    }

    /// Startup reported `failure`: returns it, or `None` when it only means "ask for the
    /// passphrase", which the lock screen does instead of the startup screen.
    pub(super) fn startup_lock(
        &mut self,
        state: StartupState,
        request_id: Option<RequestId>,
        failure: Option<lunfa_core::StartupFailure>,
    ) -> Option<lunfa_core::StartupFailure> {
        if let Some(id) = request_id
            && matches!(self.pending.get(&id), Some(Pending::Unlock))
        {
            self.pending.remove(&id);
        }
        let asks = failure.as_ref().map(|f| f.code);
        match asks {
            Some(ErrorCode::PassphraseNeeded) | Some(ErrorCode::WrongPassphrase) => {
                let first = !self.lock.covered();
                self.lock
                    .startup_needs_passphrase(asks == Some(ErrorCode::WrongPassphrase));
                if first {
                    self.covered();
                }
                self.sync_lock();
                None
            }
            _ => {
                if state > StartupState::OpenDatabase && self.lock.cover() == Cover::Startup {
                    self.lock.startup_opened();
                    self.uncovered();
                    self.sync_lock();
                }
                failure
            }
        }
    }

    /// The core's `app_lock` event: whether the lock is on, and whether the window is
    /// locked (here or from another window or the CLI).
    pub(super) fn app_lock_reported(
        &mut self,
        request_id: Option<RequestId>,
        enabled: bool,
        locked: bool,
        old_key_copies: bool,
    ) {
        let pending = request_id.and_then(|id| self.pending.remove(&id));
        let was_covered = self.lock.covered();
        match pending {
            Some(Pending::LockSetting(_)) => self.lock.changed(enabled, locked),
            _ => self.lock.reported(enabled, locked),
        }
        // The core says whether an old keyring copy is left (it checks again at startup);
        // with the lock off there's nothing left to complete.
        let ask = enabled && old_key_copies;
        if self.lock_old_copies != ask {
            self.lock_old_copies = ask;
            self.lock_changed();
        }
        match (was_covered, self.lock.covered()) {
            (false, true) => self.covered(),
            (true, false) => self.uncovered(),
            _ => {}
        }
        self.sync_lock();
    }

    /// The core refused to lock the window: the cover goes.
    pub(super) fn lock_now_failed(&mut self) {
        self.lock.lock_refused();
        self.uncovered();
        self.sync_lock();
    }

    /// An unlock or a settings change failed.
    pub(super) fn lock_failed(&mut self, setting: bool, code: ErrorCode, message: &str) {
        if setting {
            self.lock.change_failed(code, message);
        } else {
            self.lock.unlock_failed(code, message);
        }
        self.sync_lock();
    }

    /// Copies the lock into the properties QML reads.
    pub(super) fn sync_lock(&mut self) {
        let cover = match self.lock.cover() {
            Cover::None => "",
            Cover::Startup => "startup",
            Cover::Locked => "locked",
        };
        let changed = self.lock_cover != cover
            || self.app_lock_enabled != self.lock.enabled
            || self.lock_busy != self.lock.busy
            || self.lock_problem != self.lock.problem
            || self.lock_setting_busy != self.lock.setting_busy
            || self.lock_setting_problem != self.lock.setting_problem
            || i64::from(self.auto_lock_minutes) != i64::from(self.auto_lock.minutes);
        if changed {
            cover.clone_into(&mut self.lock_cover);
            self.app_lock_enabled = self.lock.enabled;
            self.auto_lock_minutes = i32::try_from(self.auto_lock.minutes).unwrap_or(0);
            self.lock_busy = self.lock.busy;
            self.lock_problem.clone_from(&self.lock.problem);
            self.lock_setting_busy = self.lock.setting_busy;
            self.lock_setting_problem
                .clone_from(&self.lock.setting_problem);
            self.lock_changed();
        }
    }

    /// The lock went on, but an old keyring copy of a key is still there: the settings ask
    /// whether to remove it. The passphrase isn't kept: removing asks for it again.
    pub(super) fn old_key_copies_found(&mut self) {
        tracing::info!("app lock on, with old keyring copies left");
        let locked = self.lock.covered();
        self.lock.changed(true, locked);
        self.lock_old_copies = true;
        self.lock_changed();
        self.sync_lock();
    }

    fn send_lock(&mut self, request_id: RequestId, change: LockChange, remove_old: bool) {
        self.submit(match change {
            LockChange::Enable(passphrase) => Command::EnableAppLock {
                request_id,
                passphrase,
                remove_old_key_copies: remove_old,
            },
            LockChange::Change { old, new } => Command::ChangeAppLock {
                request_id,
                old_passphrase: old,
                new_passphrase: new,
            },
            LockChange::Disable(passphrase) => Command::DisableAppLock {
                request_id,
                passphrase,
            },
        });
    }

    fn send_lock_app(&mut self, request_id: RequestId) {
        self.pending.insert(request_id, Pending::LockNow);
        self.submit(Command::LockApp { request_id });
    }

    fn send_unlock(&mut self, request_id: RequestId, passphrase: Passphrase) {
        self.submit(Command::UnlockApp {
            request_id,
            passphrase,
        });
    }
}
