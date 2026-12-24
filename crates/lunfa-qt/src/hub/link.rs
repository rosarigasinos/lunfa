//! Linking an account from the window (#213): the first-run screen and "Add account" both
//! open the link dialog, which sends `link_device` and shows the QR code the core sends.
//! The dialog's state is in `crate::linking`; this sends the command and reads the events.

use lunfa_core::{AccountSummary, DEVICE_NAME_MAX_CHARS, LINK_TIMEOUT_DEFAULT_SECS};

use super::*;
use crate::linking::{DEFAULT_DEVICE_NAME, Phase, countdown};

pub(super) fn start_link(hub: &mut UiHub, device_name: String, history: bool) {
    let name = device_name.trim();
    let name = if name.is_empty() {
        DEFAULT_DEVICE_NAME
    } else {
        name
    };
    if name.chars().count() > DEVICE_NAME_MAX_CHARS {
        hub.link.failed(
            ErrorCode::InvalidCommand,
            &format!("it can be at most {DEVICE_NAME_MAX_CHARS} characters"),
        );
        hub.sync_link();
        return;
    }
    let now = hub.clock.now_ms();
    if !hub.link.start(now, LINK_TIMEOUT_DEFAULT_SECS) {
        return;
    }
    // TODO(#213): pass `history` once `link_device` takes it (core's half). Until then the
    // phone's own "Transfer message history" choice decides.
    let _ = history;
    let request_id = hub.request_id();
    hub.pending.insert(request_id, Pending::Link);
    hub.submit(Command::LinkDevice {
        request_id,
        device_name: name.to_owned(),
        timeout_secs: LINK_TIMEOUT_DEFAULT_SECS,
    });
    hub.sync_link();
}

pub(super) fn cancel_link(hub: &mut UiHub) {
    // TODO(#213): send `cancel_link` once the core has it. Until then the core keeps
    // waiting for the phone in the background; if the phone still scans the old code, the
    // account appears as usual (`linked` is always taken).
    hub.pending.retain(|_, p| !matches!(p, Pending::Link));
    hub.link.reset();
    hub.sync_link();
}

pub(super) fn link_tick(hub: &mut UiHub) {
    hub.sync_link();
}

impl UiHub {
    /// Copies the link dialog's state into its properties.
    pub(super) fn sync_link(&mut self) {
        let now = self.clock.now_ms();
        let state = self.link.phase().name();
        let showing = self.link.phase() == Phase::Showing;
        let countdown = if showing {
            countdown(self.link.seconds_left(now))
        } else {
            String::new()
        };
        let changed = self.link_state != state
            || self.link_qr != self.link.qr()
            || self.link_problem != self.link.problem()
            || self.link_countdown != countdown;
        if changed {
            state.clone_into(&mut self.link_state);
            self.link.qr().clone_into(&mut self.link_qr);
            self.link.problem().clone_into(&mut self.link_problem);
            self.link_countdown = countdown;
            self.link_changed();
        }
    }

    /// The core sent the QR code's URL for our link.
    pub(super) fn link_url(&mut self, for_request: RequestId, url: &str) {
        if matches!(self.pending.get(&for_request), Some(Pending::Link)) && self.link.show(url) {
            self.sync_link();
        }
    }

    /// An account was linked: from our dialog, or from a link cancelled in the window
    /// that the phone still scanned. Either way it joins the list, and our own link
    /// shows it.
    pub(super) fn linked(&mut self, request_id: RequestId, account: AccountSummary) {
        let ours = matches!(self.pending.remove(&request_id), Some(Pending::Link));
        if let Some(name) = account.name.filter(|n| !n.trim().is_empty()) {
            self.account_names.insert(account.id.clone(), name);
        }
        let mut ids = self.account_ids.clone();
        if !ids.contains(&account.id) {
            ids.push(account.id.clone());
        }
        update!(self.accounts = ids.len().to_string(), accounts_changed);
        self.accounts_listed(ids);
        if ours || self.account.is_none() {
            self.link.reset();
            self.sync_link();
            self.use_account(Some(account.id));
        }
        self.sync_accounts();
    }

    /// Our link failed: the dialog says why, with Try again.
    pub(super) fn link_failed(&mut self, code: ErrorCode, message: &str) {
        tracing::info!(?code, "linking failed");
        self.link.failed(code, message);
        self.sync_link();
    }
}
