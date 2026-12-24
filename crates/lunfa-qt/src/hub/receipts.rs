//! Read receipts for a few people (#85). With Signal's read-receipt setting off, Lunfa
//! still sends them to the people on the account's list, for what is read in Lunfa, and
//! shows only their read ticks. With it on, everyone gets them and the list is moot.
//!
//! The open chat's header has a ✓✓ switch while the list matters (setting off, a
//! one-to-one chat); the settings screen says how it works and who is on the list.

use std::collections::BTreeSet;

use super::*;

/// One account's list, as the core last answered.
#[derive(Debug, Default)]
pub(super) struct Receipts {
    /// Signal's setting; `None` until the phone has said it.
    signal: Option<bool>,
    people: BTreeSet<ChatId>,
}

/// The ✓✓ switch in the open chat's header.
pub(super) fn set_chat_receipts(hub: &mut UiHub, on: bool) {
    let (Some(account), Some(chat)) = (hub.account.clone(), hub.timeline.chat().cloned()) else {
        return;
    };
    if hub.current_chat_receipts.is_empty() {
        return;
    }
    let request_id = hub.request_id();
    hub.pending.insert(request_id, Pending::SetReceipts);
    hub.submit(Command::SetReadReceipts {
        request_id,
        account,
        chat,
        on,
    });
}

/// The words for a failed change.
pub(super) fn failure_text(code: ErrorCode, message: &str) -> String {
    match code {
        ErrorCode::NotAllowed => {
            String::from("Read receipts can be picked only for people, not groups or Note to Self.")
        }
        _ => format!("Couldn't change read receipts: {message}"),
    }
}

impl UiHub {
    /// The core answered get_read_receipts.
    pub(super) fn receipts_listed(
        &mut self,
        request_id: RequestId,
        account: AccountId,
        signal: Option<bool>,
        people: Vec<ChatId>,
    ) {
        self.pending.remove(&request_id);
        self.receipts.insert(
            account,
            Receipts {
                signal,
                people: people.into_iter().collect(),
            },
        );
        self.sync_receipts();
    }

    /// The core saved a change to the list.
    pub(super) fn receipts_set(
        &mut self,
        request_id: RequestId,
        account: AccountId,
        chat: ChatId,
        on: bool,
    ) {
        self.pending.remove(&request_id);
        let list = self.receipts.entry(account).or_default();
        if on {
            list.people.insert(chat);
        } else {
            list.people.remove(&chat);
        }
        self.sync_receipts();
    }

    /// The core changed `account`'s list on its own (a block or a delete): ask again.
    pub(super) fn forget_receipts(&mut self, account: &AccountId) {
        if self.receipts.remove(account).is_some() {
            self.sync_receipts();
        }
    }

    /// The header switch and the settings note for the shown account. Asks the core for
    /// the list the first time an account shows.
    pub(super) fn sync_receipts(&mut self) {
        let Some(account) = self.account.clone() else {
            self.set_receipts_props(String::new(), String::new());
            return;
        };
        let Some(list) = self.receipts.get(&account) else {
            if !self
                .pending
                .values()
                .any(|p| matches!(p, Pending::GetReceipts))
            {
                let request_id = self.request_id();
                self.pending.insert(request_id, Pending::GetReceipts);
                self.submit(Command::GetReadReceipts {
                    request_id,
                    account,
                });
            }
            self.set_receipts_props(String::new(), String::new());
            return;
        };
        let chat = self.timeline.chat().and_then(|c| self.chats.get(c));
        let header = match (list.signal, chat) {
            (Some(false), Some(chat)) if chat.kind == ChatKind::Direct => {
                if list.people.contains(&chat.id) {
                    "on"
                } else {
                    "off"
                }
            }
            _ => "",
        };
        let names: Vec<&str> = list
            .people
            .iter()
            .filter_map(|c| self.chats.get(c).map(|s| s.title.as_str()))
            .collect();
        let note = match list.signal {
            Some(true) => String::from(
                "Your Signal setting is on: everyone gets read receipts, from Lunfa and from \
                 your phone, so there's no list to pick.",
            ),
            Some(false) if names.is_empty() => String::from(
                "Your Signal setting is off, so nobody gets read receipts. Lunfa can still \
                 send them to a few people: open their chat and turn on ✓✓ at the top. Only \
                 what you read in Lunfa counts, since your phone follows Signal's setting. \
                 You see read ticks only from those people.",
            ),
            Some(false) => format!(
                "Your Signal setting is off, but Lunfa sends read receipts to {}, for what \
                 you read in Lunfa (your phone sends none), and shows their read ticks. \
                 Change it with ✓✓ at the top of their chat.",
                names.join(", ")
            ),
            None => String::from(
                "Lunfa hasn't heard your Signal read-receipt setting from your phone yet.",
            ),
        };
        self.set_receipts_props(header.to_owned(), note);
    }

    fn set_receipts_props(&mut self, header: String, note: String) {
        if self.current_chat_receipts != header || self.read_receipts_note != note {
            self.current_chat_receipts = header;
            self.read_receipts_note = note;
            self.receipts_changed();
        }
    }
}
