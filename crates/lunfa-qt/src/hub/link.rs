//! Linking an account from the window (#213): the first-run screen and "Add account" both
//! open the link dialog, which sends `link_device` and shows the QR code the core sends.
//! The dialog's state is in `crate::linking`; this sends the command and reads the events.

use lunfa_core::{AccountSummary, DEVICE_NAME_MAX_CHARS, LINK_TIMEOUT_DEFAULT_SECS};

use super::*;
use crate::linking::{DEFAULT_DEVICE_NAME, Phase, countdown};

/// Settings' real-account switch: the core keeps it (release builds on production).
pub(super) fn set_production_link(hub: &mut UiHub, on: bool) {
    if !hub.production_link_shown {
        return;
    }
    let request_id = hub.request_id();
    hub.pending.insert(request_id, Pending::ProductionLink);
    hub.submit(Command::SetProductionLink { request_id, on });
}

pub(super) fn prepare_link(hub: &mut UiHub, again: bool) -> bool {
    if hub.link.phase() != Phase::Idle {
        // A link runs: the dialog shows it, whichever it is.
        return true;
    }
    let account = hub
        .account
        .clone()
        .filter(|a| again && hub.unlinked.contains(a));
    let ok = account.is_some() || !again;
    let name = account
        .as_ref()
        .map(|a| {
            hub.account_label(a)
                .unwrap_or_else(|| String::from("your account"))
        })
        .unwrap_or_default();
    hub.relink = account;
    if hub.relink_name != name {
        hub.relink_name = name;
        hub.link_changed();
    }
    ok
}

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
    let request_id = hub.request_id();
    hub.pending.insert(request_id, Pending::Link);
    hub.submit(Command::LinkDevice {
        request_id,
        device_name: name.to_owned(),
        timeout_secs: LINK_TIMEOUT_DEFAULT_SECS,
        history,
        account: hub.relink.clone(),
    });
    hub.sync_link();
}

/// Cancel (or Esc) in the link dialog: the core stops waiting for the phone and keeps
/// nothing. The link answers `cancelled`, quietly; one that ended meanwhile answers our
/// cancel with `not_found`, also quietly.
pub(super) fn cancel_link(hub: &mut UiHub) {
    let running: Vec<RequestId> = hub
        .pending
        .iter()
        .filter(|(_, p)| matches!(p, Pending::Link))
        .map(|(id, _)| *id)
        .collect();
    for link in running {
        hub.pending.insert(link, Pending::LinkCancelling);
        let request_id = hub.request_id();
        hub.pending.insert(request_id, Pending::CancelLink);
        hub.submit(Command::CancelLink { request_id, link });
    }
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
    pub(super) fn link_url(&mut self, for_request: RequestId, url: &str, code_secs: u32) {
        let now = self.clock.now_ms();
        if matches!(self.pending.get(&for_request), Some(Pending::Link))
            && self.link.show(url, now, code_secs)
        {
            self.sync_link();
        }
    }

    /// An account was linked: from our dialog, or from a link the phone finished as the
    /// person cancelled it. Either way it joins the list, and our own link shows it.
    pub(super) fn linked(&mut self, request_id: RequestId, account: AccountSummary) {
        // A link cancelled just as the phone finished still answers `linked` (and the
        // cancel `not_found`): the account is kept, so it opens as after any link.
        let ours = matches!(
            self.pending.remove(&request_id),
            Some(Pending::Link | Pending::LinkCancelling)
        );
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
            self.relink = None;
            self.relink_name.clear();
            self.link.reset();
            self.sync_link();
            self.use_account(Some(account.id));
        }
        self.sync_accounts();
    }

    /// Our link failed: the dialog says why, with Try again.
    pub(super) fn link_failed(&mut self, code: ErrorCode, message: &str) {
        tracing::info!(?code, "linking failed");
        if code == ErrorCode::NotAllowed
            && message == lunfa_core::PRODUCTION_LINK_OFF
            && self.production_link_shown
        {
            // The switch exists but is off: point at it.
            self.link.fail(String::from(
                "Linking a real Signal account is off. Turn it on in Settings › Real Signal \
                 account, once Lunfa has passed its test on staging.",
            ));
        } else {
            self.link.failed(code, message);
        }
        self.sync_link();
    }
}
