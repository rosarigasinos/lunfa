//! Message requests and blocking (#208): accept, block, unblock or delete the open chat.
//!
//! A chat someone we never accepted started is a request: the composer gives way to a bar
//! with Accept, Block and Delete, as in Signal Desktop, and it never rings. A blocked chat
//! shows Unblock and Delete instead. The core refuses sends to both, so the bar is the
//! only way on.

use lunfa_core::ChatSummary;

use super::*;

/// What a chat action was, for its error text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChatAction {
    Accept,
    Block,
    Unblock,
    Delete,
}

impl ChatAction {
    /// "Couldn't … the chat": what failed, for people.
    pub(crate) fn failed(self, why: &str) -> String {
        let what = match self {
            Self::Accept => "accept the request",
            Self::Block => "block them",
            Self::Unblock => "unblock them",
            Self::Delete => "delete the chat",
        };
        format!("Couldn't {what}: {why}")
    }
}

/// The open chat's gate on the composer: "request", "blocked", "not_member" or
/// "admins_only" (a group that takes no messages from us, #255), or "" (none).
pub(crate) fn gate(chat: Option<&ChatSummary>) -> &'static str {
    match chat {
        // Imported from Telegram, only in Lunfa: nobody to send to (#87).
        Some(c) if c.local_only => "imported",
        Some(c) if c.blocked => "blocked",
        Some(c) if c.request => "request",
        Some(c) => c.send_blocked.map_or("", lunfa_core::SendBlocked::as_str),
        None => "",
    }
}

/// Runs `action` on chat `chat` of account `account`, as the bar or its dialog saw them
/// when the person chose: by then another chat or account may show. The chat changes
/// when the core pushes it.
pub(super) fn act(hub: &mut UiHub, action: ChatAction, account: &str, chat: &str) {
    let (Ok(account), Ok(chat)) = (AccountId::try_from(account), ChatId::try_from(chat)) else {
        return;
    };
    let request_id = hub.request_id();
    hub.pending.insert(request_id, Pending::ChatAction(action));
    hub.submit(match action {
        ChatAction::Accept => Command::AcceptChat {
            request_id,
            account,
            chat,
        },
        ChatAction::Block => Command::BlockChat {
            request_id,
            account,
            chat,
        },
        ChatAction::Unblock => Command::UnblockChat {
            request_id,
            account,
            chat,
        },
        ChatAction::Delete => Command::DeleteChat {
            request_id,
            account,
            chat,
        },
    });
}

impl UiHub {
    /// Chat `chat` of `account` is gone (deleted here or on another device).
    pub(super) fn chat_removed(&mut self, account: &AccountId, chat: &ChatId) {
        // Nothing more goes to the core about it: its draft and scroll place go too.
        let key = (account.clone(), chat.clone());
        self.unsaved_drafts.remove(&key);
        self.unsaved_anchors.remove(&key);
        // A deleted chat's person leaves the read-receipt list (#85).
        self.forget_receipts(account);
        if self.account.as_ref() == Some(account) {
            self.drafts.remove(chat);
            self.scroll_anchors.remove(chat);
            if self.timeline.chat() == Some(chat) {
                chats::close_chat(self);
            }
            let ops = self.chats.remove(chat);
            self.sink.chats(ops);
        } else if let Some(list) = self.others.get_mut(account) {
            let _ = list.remove(chat);
        }
        self.sync_chat_count();
    }
}
