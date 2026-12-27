//! Starting a chat with a contact (the new-chat dialog): the shown account's contacts,
//! filtered by name as the person types, and opening the one picked. A contact with no
//! chat yet gets one from the core (`open_direct_chat`), accepted and empty: nothing is
//! sent until the first message. No phone numbers: only names show.

use lunfa_core::{ChatId, ChatSummary, Command, Contact, ErrorCode};
use serde_json::json;

use super::{Pending, UiHub, chats};
use crate::format;

/// The dialog's contacts and filter.
#[derive(Default)]
pub(crate) struct NewChat {
    contacts: Vec<Contact>,
    query: String,
    /// The list_contacts asked last: only its answer counts.
    listing: Option<lunfa_core::RequestId>,
}

pub(super) fn open(hub: &mut UiHub) {
    let Some(account) = hub.account.clone() else {
        return;
    };
    hub.new_chat = NewChat::default();
    let request_id = hub.request_id();
    hub.new_chat.listing = Some(request_id);
    hub.pending.insert(request_id, Pending::Contacts);
    hub.submit(Command::ListContacts {
        request_id,
        account,
        query: None,
    });
    hub.set_new_chat("loading", String::new());
}

pub(super) fn filter(hub: &mut UiHub, query: String) {
    hub.new_chat.query = query;
    hub.sync_new_chat();
}

pub(super) fn start(hub: &mut UiHub, recipient: &str) {
    let Some(contact) = hub
        .new_chat
        .contacts
        .iter()
        .find(|c| c.recipient.as_str() == recipient)
        .cloned()
    else {
        return;
    };
    let Some(account) = hub.account.clone() else {
        return;
    };
    // Their chat is already in the list: open it, no need to ask.
    if contact.has_chat && hub.chats.get(&contact.recipient).is_some() {
        close(hub);
        chats::open_chat(hub, contact.recipient.as_str().to_owned());
        return;
    }
    let request_id = hub.request_id();
    hub.pending.insert(request_id, Pending::OpenDirect);
    hub.submit(Command::OpenDirectChat {
        request_id,
        account,
        recipient: contact.recipient,
    });
    hub.set_new_chat("opening", String::new());
}

pub(super) fn close(hub: &mut UiHub) {
    hub.new_chat = NewChat::default();
    hub.set_new_chat("", String::new());
}

/// Why the core refused, in the dialog's words.
fn failure_text(code: ErrorCode, message: &str) -> String {
    match code {
        ErrorCode::NotFound => String::from("They're not in your contacts any more."),
        ErrorCode::NotAllowed => format!("Can't start this chat: {message}"),
        _ => format!("Couldn't start the chat: {message}"),
    }
}

impl UiHub {
    fn set_new_chat(&mut self, state: &str, problem: String) {
        if self.new_chat_state != state || self.new_chat_problem != problem {
            state.clone_into(&mut self.new_chat_state);
            self.new_chat_problem = problem;
            self.sync_new_chat_list();
            self.new_chat_changed();
        } else {
            self.sync_new_chat();
        }
    }

    fn sync_new_chat(&mut self) {
        if self.sync_new_chat_list() {
            self.new_chat_changed();
        }
    }

    /// The filtered list as JSON; whether it changed.
    fn sync_new_chat_list(&mut self) -> bool {
        let query = self.new_chat.query.trim().to_lowercase();
        let rows: Vec<serde_json::Value> = self
            .new_chat
            .contacts
            .iter()
            .filter(|c| query.is_empty() || c.name.to_lowercase().contains(&query))
            .map(|c| {
                json!({
                    "recipient": c.recipient.as_str(),
                    "name": c.name,
                    "initials": format::initials(&c.name),
                    "tint": format::tint(c.recipient.as_str()),
                    "hasChat": c.has_chat,
                })
            })
            .collect();
        let list = serde_json::Value::Array(rows).to_string();
        if list == self.new_chat_contacts {
            return false;
        }
        self.new_chat_contacts = list;
        true
    }

    /// list_contacts answered.
    pub(super) fn contacts_listed(
        &mut self,
        request_id: lunfa_core::RequestId,
        account: &lunfa_core::AccountId,
        contacts: Vec<Contact>,
    ) {
        let ours = self.new_chat.listing == Some(request_id)
            && self.account.as_ref() == Some(account)
            && self.new_chat_state == "loading";
        if ours {
            self.new_chat.contacts = contacts;
            self.set_new_chat("ready", String::new());
        }
    }

    /// open_direct_chat answered: the row joins the list (chat_updated brings it too)
    /// and the chat opens.
    pub(super) fn direct_chat_opened(
        &mut self,
        account: &lunfa_core::AccountId,
        chat: ChatSummary,
    ) {
        if self.account.as_ref() != Some(account) || self.new_chat_state != "opening" {
            return;
        }
        let id: ChatId = chat.id.clone();
        let ops = self.chats.upsert(&*self.clock, chat);
        self.sink.chats(ops);
        self.sync_chat_count();
        close(self);
        chats::open_chat(self, id.as_str().to_owned());
    }

    /// list_contacts or open_direct_chat failed.
    pub(super) fn new_chat_failed(&mut self, code: ErrorCode, message: &str) {
        if self.new_chat_state.is_empty() {
            return;
        }
        self.set_new_chat("failed", failure_text(code, message));
    }
}
