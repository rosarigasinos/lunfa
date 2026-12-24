//! Typing indicators (#37): telling the chat we type, and showing who types to us.
//!
//! Outgoing: every change of a non-empty composer says "typing" (at most every
//! [`TYPING_SEND_GAP_MS`]; the core throttles what reaches Signal again), an empty composer,
//! another chat or a window that lost focus says "stopped", and a send needs nothing (the
//! receivers stop on the message). Incoming: the core pushes `typing` with true and false,
//! and false itself after a timeout or when the connection drops, so there is no timer here.

use super::*;
use lunfa_core::ChatKind;

/// How often the hub repeats "typing" while the person keeps typing: half the core's
/// refresh, so the core always has a fresh one when its own refresh is due.
const TYPING_SEND_GAP_MS: u64 = lunfa_core::TYPING_REFRESH_MS / 2;

/// Where we said we are typing, and when we last said so.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TypingTo {
    account: AccountId,
    chat: ChatId,
    sent_ms: u64,
}

/// Who types in each chat, in the order they started: (person id, name).
pub(super) type Typists = HashMap<(AccountId, ChatId), Vec<(String, Option<String>)>>;

impl UiHub {
    /// The composer's text changed to `text` (not while editing): typing, or stopped.
    pub(super) fn composer_typed(&mut self, text: &str) {
        if text.trim().is_empty() {
            self.stop_typing();
            return;
        }
        let (Some(account), Some(chat)) = (self.account.clone(), self.timeline.chat().cloned())
        else {
            return;
        };
        let now = self.clock.now_ms();
        if let Some(to) = &self.typing_to
            && to.account == account
            && to.chat == chat
            && now.saturating_sub(to.sent_ms) < TYPING_SEND_GAP_MS
        {
            return;
        }
        self.typing_to = Some(TypingTo {
            account: account.clone(),
            chat: chat.clone(),
            sent_ms: now,
        });
        self.submit_typing(account, chat, true);
    }

    /// Tells the chat we said we type in that we stopped, if we said so.
    pub(super) fn stop_typing(&mut self) {
        if let Some(to) = self.typing_to.take() {
            self.submit_typing(to.account, to.chat, false);
        }
    }

    /// A send ends typing by itself on Signal: forget it without telling anyone.
    pub(super) fn typing_ended_by_send(&mut self) {
        self.typing_to = None;
    }

    /// The open chat changed (or none is open): "stopped" to the one we typed in.
    pub(super) fn sync_typing_chat(&mut self) {
        let left = self.typing_to.as_ref().is_some_and(|to| {
            Some(&to.account) != self.account.as_ref() || Some(&to.chat) != self.timeline.chat()
        });
        if left {
            self.stop_typing();
        }
    }

    fn submit_typing(&mut self, account: AccountId, chat: ChatId, typing: bool) {
        let request_id = self.request_id();
        self.pending.insert(request_id, Pending::Typing);
        self.submit(Command::SetTyping {
            request_id,
            account,
            chat,
            typing,
        });
    }

    /// The core says `person` started or stopped typing in `chat`.
    pub(super) fn someone_typing(
        &mut self,
        account: AccountId,
        chat: ChatId,
        person: String,
        name: Option<String>,
        typing: bool,
    ) {
        let key = (account.clone(), chat.clone());
        let list = self.typists.entry(key.clone()).or_default();
        let had = list.iter().position(|(p, _)| *p == person);
        match (had, typing) {
            (Some(i), true) => {
                if let Some(entry) = list.get_mut(i) {
                    entry.1 = name;
                }
            }
            (None, true) => list.push((person, name)),
            (Some(i), false) => {
                list.remove(i);
            }
            (None, false) => {}
        }
        if list.is_empty() {
            self.typists.remove(&key);
        }
        if self.account.as_ref() == Some(&account) {
            self.sync_typing_line(&chat);
        }
    }

    /// Redraws "typing…" for `chat` in its chat-list row and, if it is open, the header.
    pub(super) fn sync_typing_line(&mut self, chat: &ChatId) {
        let line = self.account.clone().map_or_else(String::new, |account| {
            let kind = self.chats.get(chat).map(|c| c.kind);
            self.typists
                .get(&(account, chat.clone()))
                .map(|list| typing_line(kind, list))
                .unwrap_or_default()
        });
        let ops = self.chats.set_typing(&*self.clock, chat, &line);
        self.sink.chats(ops);
        if self.timeline.chat() == Some(chat) {
            update!(self.current_chat_typing = line, current_chat_changed);
        }
    }

    /// The header's line for the chat just opened (or none).
    pub(super) fn sync_header_typing(&mut self) {
        let line = match (self.account.clone(), self.timeline.chat().cloned()) {
            (Some(account), Some(chat)) => {
                let kind = self.chats.get(&chat).map(|c| c.kind);
                self.typists
                    .get(&(account, chat))
                    .map(|list| typing_line(kind, list))
                    .unwrap_or_default()
            }
            _ => String::new(),
        };
        update!(self.current_chat_typing = line, current_chat_changed);
    }
}

/// "typing…" in a one-to-one chat; in a group who: "Ana is typing…", "Ana and Lucía are
/// typing…", "3 people are typing…". Empty when nobody types.
pub(super) fn typing_line(kind: Option<ChatKind>, typists: &[(String, Option<String>)]) -> String {
    if typists.is_empty() {
        return String::new();
    }
    if kind != Some(ChatKind::Group) {
        return String::from("typing…");
    }
    let names: Vec<&str> = typists
        .iter()
        .map(|(_, name)| name.as_deref().unwrap_or("Someone"))
        .collect();
    match names.as_slice() {
        [one] => format!("{one} is typing…"),
        [a, b] => format!("{a} and {b} are typing…"),
        more => format!("{} people are typing…", more.len()),
    }
}
