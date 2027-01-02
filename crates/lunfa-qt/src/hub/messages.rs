//! The open chat: paging, jumps, drafts, scroll places, edits, sends and marking read.

use super::*;
use lunfa_core::{ChatSummary, DELETE_WINDOW_MS, REACTION_MAX_CHARS};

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
    let text_now = text.clone();
    let changed = if text.is_empty() {
        hub.drafts.remove(&chat).is_some()
    } else {
        hub.drafts.get(&chat).map(|(t, _)| t) != Some(&text) && {
            hub.drafts.insert(chat.clone(), (text, cursor));
            true
        }
    };
    if changed {
        hub.composer_typed(&text_now);
    }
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
        hub.stop_typing();
        // The window lost focus, or is closing: keep what was typed.
        hub.save_chat_state();
    }
    hub.maybe_mark_read();
}

impl UiHub {
    /// A draft or scroll place couldn't be saved. It's nothing to stop the person for:
    /// logged, and kept to save at the next chance, unless the backend can't keep it at
    /// all or the chat is gone.
    pub(super) fn chat_state_failed(
        &mut self,
        code: ErrorCode,
        account: AccountId,
        chat: ChatId,
        draft: bool,
    ) {
        tracing::debug!(?code, draft, "a draft or scroll place wasn't saved");
        if matches!(
            code,
            ErrorCode::Unsupported | ErrorCode::NotFound | ErrorCode::InvalidCommand
        ) {
            return;
        }
        if draft {
            self.unsaved_drafts.insert((account, chat));
        } else {
            self.unsaved_anchors.insert((account, chat));
        }
    }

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
            self.pending.insert(
                request_id,
                Pending::ChatState {
                    account: account.clone(),
                    chat: chat.clone(),
                    draft: true,
                },
            );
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
            self.pending.insert(
                request_id,
                Pending::ChatState {
                    account: account.clone(),
                    chat: chat.clone(),
                    draft: false,
                },
            );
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
    let (id, text) = (message.id.clone(), crate::timeline::plain_text(message));
    let kept = message.extras.mentions.clone();
    super::mentions::edit_started(hub, &kept);
    hub.editing = Some(id);
    update!(hub.editing_text = text.clone(), editing_changed);
    text
}

/// The message menu's Edit: starts editing message `key`, if Signal still lets us.
/// Returns its text for the composer, or "" when it can't be edited.
pub(super) fn start_edit(hub: &mut UiHub, key: String) -> String {
    let Some(message) =
        message_by_key(hub, &key).filter(|m| crate::timeline::can_edit(m, hub.clock.now_ms()))
    else {
        return String::new();
    };
    // Its mentions show as "@Name" and count as picked, so they go again with the edit.
    let (id, text) = (message.id.clone(), crate::timeline::plain_text(message));
    let kept = message.extras.mentions.clone();
    super::mentions::edit_started(hub, &kept);
    hub.cancel_reply();
    hub.editing = Some(id);
    update!(hub.editing_text = text.clone(), editing_changed);
    text
}

/// What the message menu offers for message `key`, as JSON for QML (see
/// [`MessageActions`]). Every field is false for a message not in the window.
pub(super) fn message_actions(hub: &UiHub, key: &str) -> String {
    let now = hub.clock.now_ms();
    let actions = message_by_key(hub, key).map(|m| MessageActions {
        copy: !copy_text(m).is_empty(),
        edit: crate::timeline::can_edit(m, now) && !is_imported(m),
        reply: can_reply(m),
        forward: can_forward(m),
        react: can_react(m),
        delete: is_stored(m) && !is_imported(m),
        delete_for_everyone: can_delete_for_everyone(m, now),
        reaction: our_reaction(m).unwrap_or_default().to_owned(),
    });
    serde_json::to_string(&actions.unwrap_or_default()).unwrap_or_default()
}

pub(super) fn start_reply(hub: &mut UiHub, key: String) -> bool {
    let Some(message) = message_by_key(hub, &key).filter(|m| can_reply(m)) else {
        return false;
    };
    let id = message.id.clone();
    let name = if message.from_me {
        String::from("You")
    } else {
        message
            .sender_name
            .clone()
            .unwrap_or_else(|| hub.current_chat_title.clone())
    };
    let text = quote_preview(message);
    if hub.editing.is_some() {
        hub.cancel_edit();
    }
    hub.replying = Some(id);
    hub.replying_name = name;
    hub.replying_text = text;
    hub.replying_changed();
    true
}

/// Ctrl+Up / Ctrl+Down (Telegram's way): picks the next older or newer loaded message to
/// reply to, starting from the newest. Returns its row to show, or -1 when nothing was
/// picked (Ctrl+Down past the newest stops replying).
pub(super) fn step_reply(hub: &mut UiHub, older: bool) -> i32 {
    let rows: Vec<(usize, String)> = hub
        .timeline
        .messages()
        .enumerate()
        .filter(|(_, m)| can_reply(m))
        .map(|(row, m)| (row, m.id.as_str().to_owned()))
        .collect();
    let at = hub
        .replying
        .as_ref()
        .and_then(|id| rows.iter().position(|(_, key)| key == id.as_str()));
    let next = match (at, older) {
        (None, true) => Some(0),
        (None, false) => None,
        (Some(i), true) => Some((i + 1).min(rows.len().saturating_sub(1))),
        (Some(i), false) => i.checked_sub(1),
    };
    let Some((row, key)) = next.and_then(|i| rows.get(i)).cloned() else {
        cancel_reply(hub);
        return -1;
    };
    if start_reply(hub, key) {
        i32::try_from(row).unwrap_or(-1)
    } else {
        -1
    }
}

pub(super) fn cancel_reply(hub: &mut UiHub) {
    if hub.replying.take().is_some() {
        hub.replying_name.clear();
        hub.replying_text.clear();
        hub.replying_changed();
    }
}

pub(super) fn react(hub: &mut UiHub, key: String, emoji: String) {
    let emoji = emoji.trim().to_owned();
    if emoji.is_empty() || emoji.chars().count() > REACTION_MAX_CHARS {
        return;
    }
    let Some(message) = message_by_key(hub, &key).filter(|m| can_react(m)) else {
        return;
    };
    let id = message.id.clone();
    // A click on the emoji we already reacted with takes it off (Signal, Telegram).
    let remove = our_reaction(message) == Some(emoji.as_str());
    let (Some(account), Some(chat)) = (hub.account.clone(), hub.timeline.chat().cloned()) else {
        return;
    };
    let request_id = hub.request_id();
    hub.pending.insert(request_id, Pending::React);
    hub.submit(Command::React {
        request_id,
        account,
        chat,
        message: id,
        emoji,
        remove,
    });
}

/// Retry on our group message that missed someone: the core sends it again to them and
/// answers with the message as it is now (`SendRetried`), which redraws its row. On our
/// text that didn't go, it sends it again whole (hub/resend.rs).
pub(super) fn retry_send(hub: &mut UiHub, key: String) {
    if let Some(id) = message_by_key(hub, &key)
        .filter(|m| crate::timeline::can_resend(m))
        .map(|m| m.id.clone())
    {
        hub.resend(id);
        return;
    }
    let Some(message) = message_by_key(hub, &key).filter(|m| {
        m.from_me
            && !m.extras.deleted
            && !m.extras.view_once
            && m.extras
                .group_delivery
                .as_ref()
                .is_some_and(|d| !d.failed.is_empty())
    }) else {
        return;
    };
    let id = message.id.clone();
    let (Some(account), Some(chat)) = (hub.account.clone(), hub.timeline.chat().cloned()) else {
        return;
    };
    let request_id = hub.request_id();
    hub.pending.insert(request_id, Pending::Retry);
    hub.submit(Command::RetrySend {
        request_id,
        account,
        chat,
        message: id,
    });
}

pub(super) fn delete_message(hub: &mut UiHub, key: String, for_everyone: bool) {
    let now = hub.clock.now_ms();
    let Some(message) = message_by_key(hub, &key).filter(|m| {
        if for_everyone {
            can_delete_for_everyone(m, now)
        } else {
            is_stored(m)
        }
    }) else {
        return;
    };
    let id = message.id.clone();
    if hub.editing.as_ref() == Some(&id) {
        hub.cancel_edit();
    }
    if hub.replying.as_ref() == Some(&id) {
        hub.cancel_reply();
    }
    let (Some(account), Some(chat)) = (hub.account.clone(), hub.timeline.chat().cloned()) else {
        return;
    };
    let request_id = hub.request_id();
    hub.pending
        .insert(request_id, Pending::Delete { for_everyone });
    hub.submit(Command::DeleteMessage {
        request_id,
        account,
        chat,
        message: id,
        for_everyone,
    });
}

/// The text the message menu's Copy puts on the clipboard: what the bubble says, or ""
/// when there is nothing to copy.
pub(super) fn message_text(hub: &UiHub, key: &str) -> String {
    message_by_key(hub, key).map(copy_text).unwrap_or_default()
}

/// What the message menu offers (see [`message_actions`]).
#[derive(Debug, Default, serde::Serialize)]
struct MessageActions {
    /// Copy text: it has text someone wrote.
    copy: bool,
    /// Edit: ours, and Signal still lets us.
    edit: bool,
    /// Reply.
    reply: bool,
    /// Forward…
    forward: bool,
    /// The reaction strip.
    react: bool,
    /// Delete for me.
    delete: bool,
    /// Delete for everyone: ours, and Signal still lets us.
    delete_for_everyone: bool,
    /// Our reaction's emoji, or "": the strip marks it, and picking it again takes it off.
    reaction: String,
}

/// Stored by the core: not a local echo still on its way.
fn is_stored(message: &Message) -> bool {
    !message.id.as_str().starts_with(LOCAL_ID_PREFIX)
}

/// Something people wrote, still there: not a group change or a call line, nor deleted.
fn is_conversation(message: &Message) -> bool {
    use lunfa_core::MessageKind;
    matches!(
        message.extras.kind,
        MessageKind::Text | MessageKind::Sticker | MessageKind::StoryReply
    ) && !message.extras.deleted
}

/// Ours count once Signal has them; a failed or sending one can't be quoted or reacted to.
fn has_reached_signal(message: &Message) -> bool {
    !message.from_me
        || matches!(
            message.status,
            Some(MessageStatus::Sent | MessageStatus::Delivered | MessageStatus::Read)
        )
}

fn can_reply(message: &Message) -> bool {
    is_stored(message)
        && !is_imported(message)
        && is_conversation(message)
        && has_reached_signal(message)
}

/// Brought in from Telegram (#87): only the whole import can be removed, in Settings.
fn is_imported(message: &Message) -> bool {
    message.extras.imported_from.is_some()
}

/// Forward…: something people wrote that Signal has, not view-once (Signal never lets
/// those go further) nor a sticker (the core doesn't forward those). Imported history counts: the core says if an attachment is missing.
pub(super) fn can_forward(message: &Message) -> bool {
    is_stored(message)
        && is_conversation(message)
        && message.extras.kind != lunfa_core::MessageKind::StoryReply
        && has_reached_signal(message)
        && !message.extras.view_once
        && message.extras.kind != lunfa_core::MessageKind::Sticker
        && (!message.text.is_empty() || !message.attachments.is_empty())
}

fn can_react(message: &Message) -> bool {
    can_reply(message)
}

/// Ours, sent, not deleted yet, and younger than Signal's [`DELETE_WINDOW_MS`].
fn can_delete_for_everyone(message: &Message, now_ms: u64) -> bool {
    message.from_me
        && is_stored(message)
        && !is_imported(message)
        && is_conversation(message)
        && has_reached_signal(message)
        && now_ms.saturating_sub(message.sent_at_ms) <= DELETE_WINDOW_MS
}

fn our_reaction(message: &Message) -> Option<&str> {
    message
        .extras
        .reactions
        .iter()
        .find(|r| r.from_me)
        .map(|r| r.emoji.as_str())
}

/// The reply bar's line for `message`: its text, else what it carries.
pub(super) fn quote_preview(message: &Message) -> String {
    use lunfa_core::MessageKind;
    if !message.text.is_empty() && message.extras.kind != MessageKind::Sticker {
        return crate::timeline::plain_text(message);
    }
    if message.extras.kind == MessageKind::Sticker {
        return String::from("Sticker");
    }
    match message.attachments.first() {
        Some(a) if a.content_type.starts_with("image/") => String::from("Photo"),
        Some(a) if a.content_type.starts_with("video/") => String::from("Video"),
        Some(a) if a.content_type.starts_with("audio/") => String::from("Voice message"),
        Some(_) => String::from("File"),
        None => String::new(),
    }
}

/// The quote a local echo shows until the core's stored message replaces it.
fn echo_quote(message: &Message) -> lunfa_core::Quote {
    lunfa_core::Quote {
        message: Some(message.id.clone()),
        from_me: message.from_me,
        sender_name: message.sender_name.clone(),
        text: if message.extras.kind == lunfa_core::MessageKind::Sticker {
            String::new()
        } else {
            message.text.clone()
        },
        has_attachments: !message.attachments.is_empty(),
    }
}

pub(super) fn message_by_key<'a>(hub: &'a UiHub, key: &str) -> Option<&'a Message> {
    let id = MessageId::try_from(key.to_owned()).ok()?;
    hub.timeline.find(&id)
}

/// A message's own text: none for a deleted message, a group change or a call (their
/// text is the core's wording, not something anyone wrote), nor a sticker's emoji.
fn copy_text(message: &Message) -> String {
    if message.extras.deleted || message.extras.kind != lunfa_core::MessageKind::Text {
        String::new()
    } else {
        crate::timeline::plain_text(message)
    }
}

pub(super) fn cancel_edit(hub: &mut UiHub) {
    hub.editing = None;
    super::mentions::clear_picked(hub);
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
        // A caption goes without mentions: send_files takes none.
        super::mentions::clear_picked(hub);
        return hub.send_picked(text, None);
    }
    let (Some(account), Some(chat)) = (hub.account.clone(), hub.timeline.chat().cloned()) else {
        return false;
    };
    let Some(local) = hub.local_id() else {
        return false;
    };
    let (text, mentions, shown) = super::mentions::take_for_send(hub, text);
    let text = text.as_str();
    let quoted = hub.replying.as_ref().and_then(|id| hub.timeline.find(id));
    let quote = quoted.map(|m| m.id.clone());
    let extras = lunfa_core::MessageExtras {
        quote: quoted.map(echo_quote),
        mentions: shown,
        ..Default::default()
    };
    hub.cancel_reply();
    let echo = Message {
        id: local.clone(),
        chat: chat.clone(),
        from_me: true,
        sender_name: None,
        text: text.to_owned(),
        sent_at_ms: hub.clock.now_ms(),
        status: Some(MessageStatus::Sending),
        attachments: Vec::new(),
        extras,
    };
    if !hub.timeline.at_latest() {
        // The echo goes at the bottom; show the bottom first.
        hub.load_latest_of(chat.clone());
    }
    let ops = hub.timeline.add_newest(&*hub.clock, echo);
    hub.sink.messages(ops);
    hub.typing_ended_by_send();
    let request_id = hub.request_id();
    hub.pending.insert(
        request_id,
        Pending::Send {
            local,
            stored: None,
        },
    );
    hub.submit(Command::SendText {
        request_id,
        account,
        chat,
        text: text.to_owned(),
        quote,
        mentions,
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
        let unchanged = self
            .timeline
            .find(&message)
            .is_some_and(|m| crate::timeline::plain_text(m) == text);
        // An edit replaces the message's mentions: the ones it keeps go again (#255).
        let (text, mentions, _) = super::mentions::take_for_send(self, text);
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
            text,
            mentions,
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
        self.sync_scheduled();
        // Picked files belong to their chat.
        if self.picked_chat.as_ref() != self.timeline.chat() {
            self.picked_chat = self.timeline.chat().cloned();
            self.clear_picked();
        }
        self.sync_typing_chat();
        // An edit belongs to its chat: switching chats ends it.
        if self
            .editing
            .as_ref()
            .is_some_and(|id| self.timeline.find(id).is_none())
        {
            self.cancel_edit();
        }
        if self
            .replying
            .as_ref()
            .is_some_and(|id| self.timeline.find(id).is_none())
        {
            self.cancel_reply();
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
