//! The chat list: opening and closing chats, keyboard navigation, search, the header.

use super::*;

pub(super) fn open_chat(hub: &mut UiHub, chat_id: String) {
    let Ok(chat) = ChatId::try_from(chat_id) else {
        hub.report_error(None, String::from("That chat id is not valid."));
        return;
    };
    if hub.timeline.chat() == Some(&chat) {
        return;
    }
    if !hub.walking {
        hub.recent.opened(&chat);
    }
    hub.save_chat_state();
    find::close_find(hub);
    let (draft, cursor) = hub.drafts.get(&chat).cloned().unwrap_or_default();
    hub.restore_scroll = hub.scroll_anchors.get(&chat).cloned();
    let summary = hub.chats.get(&chat);
    let group = summary.is_some_and(|c| c.kind == ChatKind::Group);
    let unread = summary.map_or(0, |c| c.unread_count);
    hub.close_viewer();
    hub.stop_voice();
    safety::close(hub);
    recording::cancel(hub);
    gif::drop_gifs(hub);
    let ops = hub.timeline.open(Some(chat.clone()), group, unread);
    super::mentions::chat_opened(hub, &chat, group);
    hub.jump_returns.clear();
    hub.sync_jump_back();
    hub.sink.messages(ops);
    hub.unseen = false;
    hub.sync_header();
    hub.sync_window();
    hub.sync_header_typing();
    hub.load_latest_of(chat);
    hub.draft_restored(draft, cursor);
}

pub(super) fn open_adjacent_chat(hub: &mut UiHub, step: i32) {
    let order = hub.chats.ids();
    if let Some(chat) = crate::shortcuts::adjacent(&order, hub.timeline.chat(), step) {
        hub.open_chat(chat.as_str().to_owned());
    }
}

pub(super) fn walk_recent_chats(hub: &mut UiHub, forward: bool) {
    let ids = hub.chats.all_ids();
    hub.recent.forget(|c| ids.contains(c));
    if let Some(chat) = hub.recent.walk(forward, Instant::now()) {
        hub.walking = true;
        hub.open_chat(chat.as_str().to_owned());
        hub.walking = false;
    }
}

pub(super) fn close_chat(hub: &mut UiHub) {
    if hub.timeline.chat().is_none() {
        return;
    }
    hub.stop_voice();
    safety::close(hub);
    recording::cancel(hub);
    gif::drop_gifs(hub);
    find::close_find(hub);
    let ops = hub.timeline.open(None, false, 0);
    hub.jump_returns.clear();
    hub.sync_jump_back();
    hub.sink.messages(ops);
    hub.unseen = false;
    hub.sync_header();
    hub.sync_window();
    hub.sync_header_typing();
    hub.draft_restored(String::new(), 0);
}

pub(super) fn set_chat_list_hovered(hub: &mut UiHub, hovered: bool) {
    let ops = hub.chats.hold(hovered);
    hub.sink.chats(ops);
}

pub(super) fn set_chat_filter(hub: &mut UiHub, text: String) {
    let ops = hub.chats.set_filter(&text);
    hub.sink.chats(ops);
    update!(hub.chat_filter = text, chat_filter_changed);
}

pub(super) fn open_first_match(hub: &mut UiHub) -> bool {
    let Some(chat) = hub.chats.ids().into_iter().next() else {
        return false;
    };
    hub.open_chat(chat.as_str().to_owned());
    true
}

impl UiHub {
    /// Whether Signal unlinked the shown account (#50).
    pub(super) fn shown_unlinked(&self) -> bool {
        self.account
            .as_ref()
            .is_some_and(|a| self.unlinked.contains(a))
    }

    /// Copies the open chat's list row into the header properties.
    pub(super) fn sync_header(&mut self) {
        let (id, title, kind, initials, tint) = match self.timeline.chat() {
            None => (
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                0,
            ),
            Some(chat) => match self.chats.get(chat) {
                Some(summary) => (
                    summary.id.as_str().to_owned(),
                    summary.title.clone(),
                    kind_name(summary.kind).to_owned(),
                    format::initials(&summary.title),
                    format::tint(summary.id.as_str()),
                ),
                None => (
                    chat.as_str().to_owned(),
                    String::new(),
                    String::new(),
                    String::from("?"),
                    format::tint(chat.as_str()),
                ),
            },
        };
        // What the ↓ button's badge shows: the open chat's unread count, as in its row.
        let summary = self.timeline.chat().and_then(|chat| self.chats.get(chat));
        let badge = summary.map_or_else(String::new, |s| format::unread_badge(s.unread_count));
        let muted = summary.is_some_and(|s| s.is_muted(self.clock.now_ms()));
        let timer_s = summary.and_then(|s| s.expire_timer_s).unwrap_or(0);
        let timer = i32::try_from(timer_s).unwrap_or(i32::MAX);
        let timer_text = if timer_s == 0 {
            String::new()
        } else {
            format::timer_words(timer_s)
        };
        let gate = match requests::gate(summary) {
            // Imported chats never send; the others can't while unlinked (#50).
            gate @ "imported" => gate,
            _ if summary.is_some() && self.shown_unlinked() => "unlinked",
            gate => gate,
        }
        .to_owned();
        let changed = self.current_chat_id != id
            || self.current_chat_title != title
            || self.current_chat_kind != kind
            || self.current_chat_initials != initials
            || self.current_chat_tint != tint
            || self.current_chat_badge != badge
            || self.current_chat_muted != muted
            || self.current_chat_timer != timer
            || self.current_chat_timer_text != timer_text
            || self.current_chat_gate != gate;
        if changed {
            self.current_chat_id = id;
            self.current_chat_title = title;
            self.current_chat_kind = kind;
            self.current_chat_initials = initials;
            self.current_chat_tint = tint;
            self.current_chat_badge = badge;
            self.current_chat_muted = muted;
            self.current_chat_timer = timer;
            self.current_chat_timer_text = timer_text;
            self.current_chat_gate = gate;
            self.current_chat_changed();
        }
        self.sync_receipts();
    }

    pub(super) fn sync_chat_count(&mut self) {
        let count = i32::try_from(self.chats.len()).unwrap_or(i32::MAX);
        update!(self.chat_count = count, chat_count_changed);
        let prefs = self.notifications.prefs();
        let (badge, muted) = (prefs.badge, prefs.muted_in_badge);
        let count = |list: &ChatList| match badge {
            BadgeCount::Messages => list.unread_total(muted),
            BadgeCount::Chats => list.unread_chats(muted),
        };
        let total = self
            .others
            .values()
            .fold(count(&self.chats), |sum, l| sum.saturating_add(count(l)));
        self.sync_accounts();
        let unread = i32::try_from(total).unwrap_or(i32::MAX);
        if self.unread_total != unread {
            self.unread_total = unread;
            self.unread_total_changed();
            self.tray_icon = crate::tray::icon_file(total);
            self.tray_icon_changed();
        }
    }
}
