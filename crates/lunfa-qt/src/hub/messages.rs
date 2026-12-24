//! The open chat: paging, jumps, drafts, scroll places, edits, sends and marking read.

use super::*;
use lunfa_core::ChatSummary;

pub(super) fn set_scroll_anchor(hub: &mut UiHub, key: String, offset: i32) {
    let Some(chat) = hub.timeline.chat().cloned() else {
        return;
    };
    match MessageId::try_from(key) {
        Ok(id) => {
            hub.scroll_anchors.insert(chat.clone(), (id, offset));
        }
        _ => {
            hub.scroll_anchors.remove(&chat);
        }
    }
    if let Some(account) = hub.account.clone() {
        hub.unsaved_anchors.insert((account, chat));
    }
}

pub(super) fn set_draft(hub: &mut UiHub, text: String, cursor: i32) {
    let Some(chat) = hub.timeline.chat().cloned() else {
        return;
    };
    let changed = if text.is_empty() {
        hub.drafts.remove(&chat).is_some()
    } else {
        hub.drafts.get(&chat).map(|(t, _)| t) != Some(&text) && {
            hub.drafts.insert(chat.clone(), (text, cursor));
            true
        }
    };
    if !changed {
        // Only the cursor moved: that isn't saved across restarts.
        if let Some(entry) = hub.drafts.get_mut(&chat) {
            entry.1 = cursor;
        }
        return;
    }
    if let Some(account) = hub.account.clone() {
        hub.unsaved_drafts.insert((account, chat));
    }
}

pub(super) fn set_viewing(hub: &mut UiHub, viewing: bool) {
    hub.viewing = viewing;
    if !viewing {
        // The window lost focus, or is closing: keep what was typed.
        hub.save_chat_state();
    }
    hub.maybe_mark_read();
}

impl UiHub {
    /// Saves the drafts and scroll places that changed in the app database (#41). The
    /// core answers `chat_state_saved`, which needs nothing more.
    pub(super) fn save_chat_state(&mut self) {
        let mut drafts: Vec<_> = self.unsaved_drafts.drain().collect();
        drafts.sort();
        for (account, chat) in drafts {
            let text = self
                .drafts
                .get(&chat)
                .map(|(t, _)| t.chars().take(TEXT_MAX_CHARS).collect())
                .unwrap_or_default();
            let request_id = self.request_id();
            self.submit(Command::SetDraft {
                request_id,
                account,
                chat,
                text,
            });
        }
        let mut anchors: Vec<_> = self.unsaved_anchors.drain().collect();
        anchors.sort();
        for (account, chat) in anchors {
            let (message, offset) = match self.scroll_anchors.get(&chat) {
                Some((id, offset)) => (Some(id.clone()), *offset),
                None => (None, 0),
            };
            let request_id = self.request_id();
            self.submit(Command::SetScrollAnchor {
                request_id,
                account,
                chat,
                message,
                offset,
            });
        }
    }

    /// An account's chat list arrived: the first time this run, take the drafts and
    /// scroll places saved on this device. What was typed since wins.
    pub(super) fn load_chat_state(&mut self, account: &AccountId, chats: &[ChatSummary]) {
        if !self.chat_state_loaded.insert(account.clone()) {
            return;
        }
        for chat in chats {
            if let Some(text) = chat.draft.as_ref().filter(|t| !t.is_empty()) {
                let cursor = i32::try_from(text.encode_utf16().count()).unwrap_or(i32::MAX);
                self.drafts
                    .entry(chat.id.clone())
                    .or_insert_with(|| (text.clone(), cursor));
            }
            if let Some((id, offset)) = &chat.scroll_anchor {
                self.scroll_anchors
                    .entry(chat.id.clone())
                    .or_insert_with(|| (id.clone(), *offset));
            }
        }
    }
}

pub(super) fn load_older(hub: &mut UiHub) {
    if hub.loading_older || !hub.timeline.has_older() {
        return;
    }
    let (Some(account), Some(chat), Some(before)) = (
        hub.account.clone(),
        hub.timeline.chat().cloned(),
        hub.timeline.oldest().cloned(),
    ) else {
        return;
    };
    update!(hub.loading_older = true, loading_older_changed);
    let request_id = hub.request_id();
    hub.pending
        .insert(request_id, Pending::LoadOlder(chat.clone()));
    hub.submit(Command::LoadMessages {
        request_id,
        account,
        chat,
        before: Some(before),
        after: None,
        around: None,
        limit: LOAD_MESSAGES_DEFAULT,
    });
}

pub(super) fn load_latest(hub: &mut UiHub) {
    if hub.timeline.at_latest() {
        return;
    }
    if let Some(chat) = hub.timeline.chat().cloned() {
        hub.load_latest_of(chat);
    }
}

pub(super) fn load_newer(hub: &mut UiHub) {
    if hub.loading_newer || hub.timeline.at_latest() {
        return;
    }
    let (Some(account), Some(chat), Some(after)) = (
        hub.account.clone(),
        hub.timeline.chat().cloned(),
        hub.timeline.newest().cloned(),
    ) else {
        return;
    };
    hub.loading_newer = true;
    let request_id = hub.request_id();
    hub.pending
        .insert(request_id, Pending::LoadNewer(chat.clone()));
    hub.submit(Command::LoadMessages {
        request_id,
        account,
        chat,
        before: None,
        after: Some(after),
        around: None,
        limit: LOAD_MESSAGES_DEFAULT,
    });
}

pub(super) fn jump_to_quote(hub: &mut UiHub, key: String, from: String) {
    if let Ok(from) = MessageId::try_from(from)
        && hub.timeline.find(&from).is_some()
    {
        hub.jump_returns.push(from);
        hub.sync_jump_back();
    }
    hub.jump_to_message(key);
}

pub(super) fn jump_back(hub: &mut UiHub) -> bool {
    let Some(from) = hub.jump_returns.pop() else {
        return false;
    };
    hub.sync_jump_back();
    hub.jump_to_message(from.as_str().to_owned());
    true
}

pub(super) fn jump_to_message(hub: &mut UiHub, key: String) {
    let Ok(target) = MessageId::try_from(key) else {
        return;
    };
    if let Some(row) = hub.timeline.position(&target) {
        hub.message_jump(i32::try_from(row).unwrap_or(i32::MAX));
        return;
    }
    let (Some(account), Some(chat)) = (hub.account.clone(), hub.timeline.chat().cloned()) else {
        return;
    };
    let request_id = hub.request_id();
    hub.pending.insert(
        request_id,
        Pending::LoadAround {
            chat: chat.clone(),
            target: target.clone(),
        },
    );
    hub.submit(Command::LoadMessages {
        request_id,
        account,
        chat,
        before: None,
        after: None,
        around: Some(target),
        limit: LOAD_MESSAGES_DEFAULT,
    });
}

pub(super) fn edit_last(hub: &mut UiHub) -> String {
    let Some(message) = hub.timeline.last_editable(hub.clock.now_ms()) else {
        return String::new();
    };
    let (id, text) = (message.id.clone(), message.text.clone());
    hub.editing = Some(id);
    update!(hub.editing_text = text.clone(), editing_changed);
    text
}

pub(super) fn cancel_edit(hub: &mut UiHub) {
    hub.editing = None;
    update!(hub.editing_text = String::new(), editing_changed);
}

pub(super) fn send_text(hub: &mut UiHub, text: String) -> bool {
    let text = text.trim();
    if text.is_empty() && (hub.picked.is_empty() || hub.editing.is_some()) {
        return false;
    }
    if let Some(message) = hub.editing.clone() {
        return hub.save_edit(message, text);
    }
    let chars = text.chars().count();
    if chars > TEXT_MAX_CHARS {
        hub.report_error(
            None,
            format!("The message is too long: {chars} characters, the most is {TEXT_MAX_CHARS}."),
        );
        return false;
    }
    if !hub.picked.is_empty() {
        return hub.send_picked(text, None);
    }
    let (Some(account), Some(chat)) = (hub.account.clone(), hub.timeline.chat().cloned()) else {
        return false;
    };
    let Some(local) = hub.local_id() else {
        return false;
    };
    let echo = Message {
        id: local.clone(),
        chat: chat.clone(),
        from_me: true,
        sender_name: None,
        text: text.to_owned(),
        sent_at_ms: hub.clock.now_ms(),
        status: Some(MessageStatus::Sending),
        attachments: Vec::new(),
        extras: lunfa_core::MessageExtras::default(),
    };
    if !hub.timeline.at_latest() {
        // The echo goes at the bottom; show the bottom first.
        hub.load_latest_of(chat.clone());
    }
    let ops = hub.timeline.add_newest(&*hub.clock, echo);
    hub.sink.messages(ops);
    let request_id = hub.request_id();
    hub.pending.insert(request_id, Pending::Send { local });
    hub.submit(Command::SendText {
        request_id,
        account,
        chat,
        text: text.to_owned(),
        quote: None,
    });
    true
}

impl UiHub {
    pub(super) fn sync_jump_back(&mut self) {
        update!(
            self.can_jump_back = !self.jump_returns.is_empty(),
            can_jump_back_changed
        );
    }

    /// Marks the open chat read up to its newest stored message, when that is on screen
    /// (see [`UiHub::set_viewing`]), something in it is unread, and that message was not
    /// marked already. The badge changes only when the core's `chat_updated` says so.
    pub(super) fn maybe_mark_read(&mut self) {
        if !self.viewing || self.mark_read_unsupported {
            return;
        }
        let (Some(account), Some(chat)) = (self.account.clone(), self.timeline.chat().cloned())
        else {
            return;
        };
        let unread = self.chats.get(&chat).is_some_and(|c| c.unread_count > 0);
        if !unread && !self.unseen {
            return;
        }
        let Some(up_to) = self.timeline.newest_stored().map(|m| m.id.clone()) else {
            return;
        };
        if self.marked.get(&chat) == Some(&up_to) {
            return;
        }
        self.unseen = false;
        self.marked.insert(chat.clone(), up_to.clone());
        let request_id = self.request_id();
        self.pending.insert(
            request_id,
            Pending::MarkRead {
                chat: chat.clone(),
                up_to: up_to.clone(),
            },
        );
        self.submit(Command::MarkRead {
            request_id,
            account,
            chat,
            up_to,
        });
    }

    /// A mark_read failed. Returns whether to stay quiet about it: `unsupported` (this
    /// backend cannot mark chats read yet) and `not_found` (the chat or message went
    /// away) are nothing the person can act on. Other failures are shown, and the mark is
    /// forgotten so the next chance tries again.
    pub(super) fn mark_read_failed(
        &mut self,
        code: ErrorCode,
        chat: ChatId,
        up_to: &MessageId,
    ) -> bool {
        match code {
            ErrorCode::Unsupported => {
                tracing::debug!("this backend cannot mark chats read; not asking again");
                self.mark_read_unsupported = true;
                true
            }
            ErrorCode::NotFound => {
                tracing::debug!("mark_read: the chat or message is gone");
                true
            }
            _ => {
                if self.marked.get(&chat) == Some(up_to) {
                    self.marked.remove(&chat);
                }
                false
            }
        }
    }

    /// Sends the edit of `message`; the row shows the new text once the core answers.
    pub(super) fn save_edit(&mut self, message: MessageId, text: &str) -> bool {
        let chars = text.chars().count();
        if chars > TEXT_MAX_CHARS {
            self.report_error(
                None,
                format!(
                    "The message is too long: {chars} characters, the most is {TEXT_MAX_CHARS}."
                ),
            );
            return false;
        }
        let unchanged = self.timeline.find(&message).is_some_and(|m| m.text == text);
        self.cancel_edit();
        if unchanged {
            return true;
        }
        let (Some(account), Some(chat)) = (self.account.clone(), self.timeline.chat().cloned())
        else {
            return false;
        };
        let request_id = self.request_id();
        self.pending.insert(request_id, Pending::Edit);
        self.submit(Command::EditText {
            request_id,
            account,
            chat,
            message,
            text: text.to_owned(),
        });
        true
    }

    pub(super) fn load_latest_of(&mut self, chat: ChatId) {
        let Some(account) = self.account.clone() else {
            return;
        };
        let request_id = self.request_id();
        self.pending
            .insert(request_id, Pending::LoadLatest(chat.clone()));
        self.submit(Command::LoadMessages {
            request_id,
            account,
            chat,
            before: None,
            after: None,
            around: None,
            limit: LOAD_MESSAGES_DEFAULT,
        });
    }

    pub(super) fn sync_window(&mut self) {
        // Picked files belong to their chat.
        if self.picked_chat.as_ref() != self.timeline.chat() {
            self.picked_chat = self.timeline.chat().cloned();
            self.clear_picked();
        }
        // An edit belongs to its chat: switching chats ends it.
        if self
            .editing
            .as_ref()
            .is_some_and(|id| self.timeline.find(id).is_none())
        {
            self.cancel_edit();
        }
        update!(
            self.has_older = self.timeline.has_older(),
            has_older_changed
        );
        update!(
            self.at_latest = self.timeline.at_latest(),
            at_latest_changed
        );
    }

    /// An id for a message shown before the core has stored it.
    pub(super) fn local_id(&mut self) -> Option<MessageId> {
        let n = self.next_local;
        self.next_local = self.next_local.saturating_add(1);
        // Only letters, digits and '-': always valid.
        MessageId::try_from(format!("{LOCAL_ID_PREFIX}{n}")).ok()
    }
}
