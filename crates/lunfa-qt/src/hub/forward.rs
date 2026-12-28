//! Forwarding a message (the message menu's Forward…): pick up to [`FORWARD_TARGETS_MAX`]
//! of the shown account's chats, add a comment if you like, and the core sends a copy to
//! each. Only chats you can write in are offered: not requests, blocked people, groups
//! that take nothing from you, or imported history.

use lunfa_core::{AccountId, ChatId, ErrorCode, MessageId, RequestId};
use serde_json::json;

use super::messages::{can_forward, message_by_key, quote_preview};
use super::{Pending, UiHub, requests};
use crate::format;
use lunfa_core::Command;

/// Signal's cap on chats one forward goes to.
pub(crate) const FORWARD_TARGETS_MAX: usize = 5;

/// The forward dialog's state.
#[derive(Debug, Default)]
pub(crate) struct Forward {
    /// What is forwarded.
    pub(super) source: Option<(AccountId, ChatId, MessageId)>,
    /// The chats picked, in the order picked.
    pub(super) picked: Vec<ChatId>,
    query: String,
    /// The forward the core is sending.
    pub(super) sending: Option<RequestId>,
}

/// Forward… on message `key`: opens the dialog. False when it can't be forwarded.
pub(super) fn open(hub: &mut UiHub, key: &str) -> bool {
    let (Some(account), Some(chat)) = (hub.account.clone(), hub.timeline.chat().cloned()) else {
        return false;
    };
    let Some(message) = message_by_key(hub, key).filter(|m| can_forward(m)) else {
        return false;
    };
    let preview = quote_preview(message);
    hub.forward = Forward {
        source: Some((account, chat, message.id.clone())),
        ..Forward::default()
    };
    hub.forward_preview = preview;
    hub.set_forward("picking", String::new());
    true
}

pub(super) fn filter(hub: &mut UiHub, query: String) {
    hub.forward.query = query;
    hub.sync_forward();
}

/// Picks chat `id`, or unpicks it. False when five are picked already.
pub(super) fn toggle(hub: &mut UiHub, id: &str) -> bool {
    if hub.forward_state != "picking" && hub.forward_state != "failed" {
        return false;
    }
    let Ok(id) = ChatId::try_from(id.to_owned()) else {
        return false;
    };
    if let Some(at) = hub.forward.picked.iter().position(|c| *c == id) {
        hub.forward.picked.remove(at);
    } else if hub.forward.picked.len() >= FORWARD_TARGETS_MAX {
        return false;
    } else if hub
        .chats
        .get(&id)
        .is_some_and(|c| requests::gate(Some(c)).is_empty())
    {
        hub.forward.picked.push(id);
    } else {
        return false;
    }
    hub.sync_forward();
    true
}

pub(super) fn close(hub: &mut UiHub) {
    hub.forward = Forward::default();
    hub.forward_preview.clear();
    hub.set_forward("", String::new());
}

/// "Ana", "Ana and Bruno", "Ana, Bruno and Carla".
fn names_text(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// Why the core refused, in the dialog's words.
pub(super) fn failure_text(code: ErrorCode, message: String) -> String {
    match code {
        ErrorCode::NotAllowed => super::events::send_failure_text(code, message),
        _ => format!("Couldn't forward it: {message}"),
    }
}

impl UiHub {
    /// forward_message answered. All went: the dialog closes. Some didn't: it stays
    /// with only those picked, and says why, so Send tries them again. A comment that
    /// didn't go where the forward did is said too: in the dialog when it stays, else in
    /// the error bar (the forward itself is there).
    pub(super) fn forwarded(
        &mut self,
        request_id: RequestId,
        sent: &[lunfa_core::chat::ForwardSent],
        failed: Vec<lunfa_core::chat::ForwardFailed>,
    ) {
        if self.forward.sending != Some(request_id) {
            return;
        }
        self.forward.sending = None;
        let comment_failed: Vec<&lunfa_core::chat::ForwardSent> =
            sent.iter().filter(|s| s.comment_failed.is_some()).collect();
        let comment_note = (!comment_failed.is_empty()).then(|| {
            let names: Vec<String> = comment_failed
                .iter()
                .map(|s| self.chat_name(&s.chat))
                .collect();
            let names: Vec<&str> = names.iter().map(String::as_str).collect();
            let why = comment_failed
                .first()
                .and_then(|s| s.comment_failed.as_ref())
                .map(|c| c.message.clone())
                .unwrap_or_default();
            format!(
                "Forwarded to {}, but the comment didn't go: {why}",
                names_text(&names)
            )
        });
        if failed.is_empty() {
            close(self);
            if let Some(note) = comment_note {
                self.report_error(Some(request_id), note);
            }
            return;
        }
        self.forward.picked = failed.iter().map(|f| f.chat.clone()).collect();
        let names: Vec<String> = failed.iter().map(|f| self.chat_name(&f.chat)).collect();
        let why = failed
            .first()
            .map(|f| failure_text(f.code, f.message.clone()))
            .unwrap_or_default();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let mut problem = format!("Not sent to {}. {why}", names_text(&names));
        if let Some(note) = comment_note {
            problem = format!("{problem} {note}");
        }
        self.set_forward("failed", problem);
    }

    /// A chat's title, or its id when the list doesn't have it.
    fn chat_name(&self, chat: &ChatId) -> String {
        self.chats
            .get(chat)
            .map_or_else(|| chat.as_str().to_owned(), |c| c.title.clone())
    }

    /// forward_message refused before anything went.
    pub(super) fn forward_failed(
        &mut self,
        request_id: Option<RequestId>,
        code: ErrorCode,
        message: String,
    ) {
        if request_id.is_some() && self.forward.sending == request_id {
            self.forward.sending = None;
            self.set_forward("failed", failure_text(code, message));
        }
    }

    pub(super) fn set_forward(&mut self, state: &str, problem: String) {
        state.clone_into(&mut self.forward_state);
        self.forward_problem = problem;
        self.sync_forward_list();
        self.forward_changed();
    }

    pub(super) fn sync_forward(&mut self) {
        if self.sync_forward_list() {
            self.forward_changed();
        }
    }

    /// The chats to offer, as JSON, in list order and filtered by name; picked ones stay
    /// where they are, so a click doesn't move the row. Whether it changed.
    fn sync_forward_list(&mut self) -> bool {
        let rows = if self.forward_state.is_empty() {
            Vec::new()
        } else {
            let query = crate::chats::fold(self.forward.query.trim());
            let picked = &self.forward.picked;
            self.chats
                .all_ids()
                .iter()
                .filter_map(|id| self.chats.get(id))
                .filter(|c| requests::gate(Some(c)).is_empty())
                .filter(|c| query.is_empty() || crate::chats::fold(&c.title).contains(&query))
                .map(|c| {
                    json!({
                        "chat": c.id.as_str(),
                        "title": c.title,
                        "initials": format::initials(&c.title),
                        "tint": format::tint(c.id.as_str()),
                        "group": c.kind == lunfa_core::ChatKind::Group,
                        "picked": picked.contains(&c.id),
                    })
                })
                .collect()
        };
        let list = serde_json::Value::Array(rows).to_string();
        let count = i32::try_from(self.forward.picked.len()).unwrap_or(i32::MAX);
        if list == self.forward_targets && count == self.forward_picked {
            return false;
        }
        self.forward_targets = list;
        self.forward_picked = count;
        true
    }
}

/// Send: the core sends a copy to each chat picked, and `comment` after it if not empty.
pub(super) fn send(hub: &mut UiHub, comment: String) {
    if hub.forward_state != "picking" && hub.forward_state != "failed" {
        return;
    }
    let Some((account, chat, message)) = hub.forward.source.clone() else {
        return;
    };
    if hub.forward.picked.is_empty() || hub.account.as_ref() != Some(&account) {
        return;
    }
    let comment = comment.trim();
    let request_id = hub.request_id();
    hub.forward.sending = Some(request_id);
    hub.pending.insert(request_id, Pending::Forward);
    hub.submit(Command::ForwardMessage {
        request_id,
        account,
        chat,
        message,
        to: hub.forward.picked.clone(),
        comment: (!comment.is_empty()).then(|| comment.to_owned()),
    });
    hub.set_forward("sending", String::new());
}
