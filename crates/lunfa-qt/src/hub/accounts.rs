//! The linked accounts: which one is shown, switching, and the switcher's list.

use super::*;

pub(super) fn switch_account(hub: &mut UiHub, account_id: String) {
    let Ok(account) = AccountId::try_from(account_id) else {
        return;
    };
    if hub.account_ids.contains(&account) {
        hub.use_account(Some(account));
    }
}

impl UiHub {
    /// The core listed the linked accounts: keep the shown one if it's still there (else
    /// show the first), and load every other one's chats for its counts.
    pub(super) fn accounts_listed(&mut self, ids: Vec<AccountId>) {
        if ids != self.account_ids {
            // An account that went away takes its notifications with it.
            if self.account_ids.iter().any(|a| !ids.contains(a)) {
                let ops = self.notifications.clear();
                self.notifier.apply(ops);
            }
            self.others.retain(|a, _| ids.contains(a));
            self.account_ids = ids;
            search::drop_gone_search_account(self);
        }
        let keep = self
            .account
            .clone()
            .filter(|a| self.account_ids.contains(a));
        // At first, one that opened: an account startup went on without has no chats.
        let shown = keep.or_else(|| {
            self.account_ids
                .iter()
                .find(|a| !self.account_problems.contains_key(*a))
                .or_else(|| self.account_ids.first())
                .cloned()
        });
        let missing: Vec<AccountId> = self
            .account_ids
            .iter()
            .filter(|a| Some(*a) != shown.as_ref() && !self.others.contains_key(*a))
            .cloned()
            .collect();
        for account in missing {
            self.others.insert(account.clone(), ChatList::default());
            self.list_chats(account);
        }
        if shown == self.account {
            self.sync_chat_count();
        } else {
            self.use_account(shown);
        }
    }

    /// Shows this account's chats (or none), closing whatever chat was open. The other
    /// accounts keep running: their lists stay, and so do their notifications.
    pub(super) fn use_account(&mut self, account: Option<AccountId>) {
        if self.account == account {
            return;
        }
        let previous = self.account.take();
        let list = std::mem::take(&mut self.chats);
        if let Some(previous) = previous
            && self.account_ids.contains(&previous)
        {
            self.others.insert(previous, list);
        }
        self.account = account.clone();
        self.sync_uploads();
        self.close_viewer();
        video::close_video(self);
        gif::drop_gifs(self);
        find::close_find(self);
        new_chat::close(self);
        // A "From" person is a chat of the account that was shown.
        search::drop_search_sender(self);
        self.stop_voice();
        // The forward dialog lists the shown account's chats: another account, closed.
        forward::close(self);
        safety::drop_all(self);
        recording::cancel(self);
        // An unlinked account stays so (#50); the others say again when they connect.
        self.account_connection = account
            .as_ref()
            .filter(|a| self.unlinked.contains(*a))
            .map(|_| ConnectionState::Unlinked);
        self.notifications.connection_changed(
            self.account_connection
                .unwrap_or(ConnectionState::Connected),
        );
        self.chats = account
            .as_ref()
            .and_then(|a| self.others.remove(a))
            .unwrap_or_default();
        // The search box's text still filters the list it shows now.
        let _ = self.chats.set_filter(&self.chat_filter.clone());
        self.sink.chats(vec![ModelOp::Reset(self.chats.rows())]);
        let ops = self.timeline.open(None, false, 0);
        self.jump_returns.clear();
        self.sync_jump_back();
        self.sink.messages(ops);
        self.unseen = false;
        self.sync_chat_count();
        self.sync_header();
        self.sync_window();
        self.sync_startup();
        self.history.clear();
        self.sync_history();
        if let Some(account) = account {
            let request_id = self.request_id();
            self.pending.insert(request_id, Pending::ConnectionState);
            self.submit(Command::GetConnectionState {
                request_id,
                account: account.clone(),
            });
            self.list_chats(account);
        }
    }

    /// Asks for `account`'s chats; the answer replaces the list.
    pub(super) fn list_chats(&mut self, account: AccountId) {
        let request_id = self.request_id();
        self.pending.insert(request_id, Pending::ListChats);
        self.submit(Command::ListChats {
            request_id,
            account,
        });
    }

    /// The account's profile name ("Club"), when more than one is linked; "Account 2"
    /// (its place in the list) while the core doesn't know the name.
    pub(super) fn account_label(&self, account: &AccountId) -> Option<String> {
        if self.account_ids.len() < 2 {
            return None;
        }
        let at = self.account_ids.iter().position(|a| a == account)?;
        Some(self.account_name_or_place(account, at))
    }

    /// The account's profile name, or "Account N" for the one at `at` in the list.
    pub(super) fn account_name_or_place(&self, account: &AccountId, at: usize) -> String {
        self.account_names
            .get(account)
            .cloned()
            .unwrap_or_else(|| format!("Account {}", at.saturating_add(1)))
    }

    /// One account changed: its name, or whether it opened (#198: startup goes on without
    /// an account that doesn't, and says so here, and again once a retry opens it).
    pub(super) fn account_updated(&mut self, account: lunfa_core::AccountSummary) {
        match account.name.filter(|n| !n.trim().is_empty()) {
            Some(name) => self.account_names.insert(account.id.clone(), name),
            None => self.account_names.remove(&account.id),
        };
        match account.problem {
            Some(problem) => self.account_problems.insert(account.id, problem),
            None => self.account_problems.remove(&account.id),
        };
        self.sync_accounts();
    }

    /// The switcher's list: every account with its label, initials and unread count.
    pub(super) fn sync_accounts(&mut self) {
        let many = self.account_ids.len() > 1;
        let list: Vec<serde_json::Value> = self
            .account_ids
            .iter()
            .enumerate()
            .map(|(i, id)| {
                let current = self.account.as_ref() == Some(id);
                let muted = self.notifications.prefs().muted_in_badge;
                let unread = if current {
                    self.chats.unread_total(muted)
                } else {
                    self.others
                        .get(id)
                        .map_or(0, |list| list.unread_total(muted))
                };
                let label = if many {
                    self.account_name_or_place(id, i)
                } else {
                    self.account_names
                        .get(id)
                        .cloned()
                        .unwrap_or_else(|| String::from("Account"))
                };
                // The name's initials, or the account's place in the list.
                let initials = match self.account_names.get(id) {
                    Some(name) => format::initials(name),
                    None => i.saturating_add(1).to_string(),
                };
                let menu_text = tray_menu_text(&label, unread);
                let problem = self.account_problems.get(id).cloned().unwrap_or_default();
                serde_json::json!({
                    "problem": problem,
                    "unlinked": self.unlinked.contains(id),
                    "id": id.as_str(),
                    "label": label,
                    "menuText": menu_text,
                    "initials": initials,
                    "unread": unread,
                    "current": current,
                })
            })
            .collect();
        let json = serde_json::Value::Array(list).to_string();
        let current = self
            .account
            .as_ref()
            .map(|a| a.as_str().to_owned())
            .unwrap_or_default();
        if json != self.account_list || current != self.current_account {
            self.account_list = json;
            self.current_account = current;
            self.account_list_changed();
        }
    }
}

/// Unread counts above this show as "99+" in the tray menu.
const TRAY_MENU_UNREAD_MAX: u32 = 99;

/// An account's line in the tray menu: its label, and its unread count when there is one.
pub(super) fn tray_menu_text(label: &str, unread: u32) -> String {
    match unread {
        0 => label.to_owned(),
        n if n > TRAY_MENU_UNREAD_MAX => format!("{label} ({TRAY_MENU_UNREAD_MAX}+)"),
        n => format!("{label} ({n})"),
    }
}
