//! Desktop notifications, the tray message and the notification settings.

use super::*;
use lunfa_core::Reaction;

/// How many notified reactions the hub remembers before it starts over.
const SEEN_REACTIONS_MAX: usize = 10_000;

/// How long a notification draws attention to the window, as Telegram Desktop does it
/// (`window/notifications_manager.cpp`): until the window is activated, except on macOS,
/// where that would bounce the Dock icon until then; there it bounces once.
const ATTENTION_MSEC: i32 = if cfg!(target_os = "macos") { 1000 } else { 0 };

/// Shows nothing: until the desktop's notifier is set, and where there is none.
#[derive(Debug)]
pub(super) struct NoNotifier;

impl Notifier for NoNotifier {
    fn apply(&self, ops: Vec<NotifyOp>) {
        if !ops.is_empty() {
            tracing::debug!(
                count = ops.len(),
                "no notifier: dropping notification changes"
            );
        }
    }
}

pub(super) fn set_notification_privacy(hub: &mut UiHub, name: String) {
    let Some(privacy) = Privacy::from_name(&name) else {
        tracing::warn!("unknown notification privacy level; keeping the current one");
        return;
    };
    if privacy == hub.notifications.prefs().privacy {
        return;
    }
    let ops = hub.notifications.set_privacy(privacy);
    hub.notifier.apply(ops);
    update!(
        hub.notification_privacy = privacy.as_str().to_owned(),
        notification_privacy_changed
    );
    (hub.save_settings)(Change::Prefs(hub.notifications.prefs()));
}

pub(super) fn set_notifications_enabled(hub: &mut UiHub, enabled: bool) {
    if enabled == hub.notifications.prefs().enabled {
        return;
    }
    let ops = hub.notifications.set_enabled(enabled);
    hub.notifier.apply(ops);
    update!(
        hub.notifications_enabled = enabled,
        notifications_enabled_changed
    );
    (hub.save_settings)(Change::Prefs(hub.notifications.prefs()));
}

pub(super) fn set_draw_attention(hub: &mut UiHub, draw_attention: bool) {
    if draw_attention == hub.notifications.prefs().draw_attention {
        return;
    }
    hub.notifications.set_draw_attention(draw_attention);
    update!(hub.draw_attention = draw_attention, draw_attention_changed);
    (hub.save_settings)(Change::Prefs(hub.notifications.prefs()));
}

pub(super) fn set_notification_sound(hub: &mut UiHub, sound: bool) {
    if sound == hub.notifications.prefs().sound {
        return;
    }
    hub.notifications.set_sound(sound);
    update!(hub.notification_sound = sound, notification_sound_changed);
    (hub.save_settings)(Change::Prefs(hub.notifications.prefs()));
}

pub(super) fn set_badge_count(hub: &mut UiHub, name: String) {
    let Some(badge) = BadgeCount::from_name(&name) else {
        tracing::warn!("unknown badge count; keeping the current one");
        return;
    };
    if badge == hub.notifications.prefs().badge {
        return;
    }
    hub.notifications.set_badge(badge);
    update!(
        hub.badge_count = badge.as_str().to_owned(),
        badge_count_changed
    );
    hub.sync_chat_count();
    (hub.save_settings)(Change::Prefs(hub.notifications.prefs()));
}

pub(super) fn tray_message_clicked(hub: &mut UiHub) {
    if let Some(group) = hub.tray_group.take() {
        hub.notification_activated(&group);
    }
}

pub(super) fn set_reaction_notifications(hub: &mut UiHub, on: bool) {
    if on == hub.notifications.prefs().reactions {
        return;
    }
    hub.notifications.set_reactions(on);
    update!(
        hub.reaction_notifications = on,
        reaction_notifications_changed
    );
    (hub.save_settings)(Change::Prefs(hub.notifications.prefs()));
}

pub(super) fn set_muted_pref(hub: &mut UiHub, name: &str, on: bool) {
    let prefs = hub.notifications.prefs();
    let (mut badge, mut mentions, mut replies) = (
        prefs.muted_in_badge,
        prefs.muted_mentions,
        prefs.muted_replies,
    );
    match name {
        "badge" => badge = on,
        "mentions" => mentions = on,
        "replies" => replies = on,
        other => {
            hub.report_error(None, format!("unknown muted-chat switch {other:?}"));
            return;
        }
    }
    if (badge, mentions, replies)
        == (
            prefs.muted_in_badge,
            prefs.muted_mentions,
            prefs.muted_replies,
        )
    {
        return;
    }
    hub.notifications.set_muted(badge, mentions, replies);
    hub.muted_in_badge = badge;
    hub.muted_mentions = mentions;
    hub.muted_replies = replies;
    hub.muted_prefs_changed();
    (hub.save_settings)(Change::Prefs(hub.notifications.prefs()));
    hub.sync_chat_count();
}

impl UiHub {
    /// Notifies about `message` unless it is ours or its chat is on screen. Before the
    /// queue is drained [`Notifications`] says no.
    pub(super) fn maybe_notify(&mut self, account: &AccountId, message: &Message) {
        let shown = self.account.as_ref() == Some(account);
        if message.from_me || (shown && self.viewing && self.timeline.chat() == Some(&message.chat))
        {
            return;
        }
        let fallback = message.sender_name.as_deref().unwrap_or("New chat");
        let now_ms = self.clock.now_ms();
        let label = self.account_label(account);
        let list = if shown {
            Some(&self.chats)
        } else {
            self.others.get(account)
        };
        let chat = list.and_then(|l| l.get(&message.chat));
        // A message request or a blocked chat never rings (#208).
        if chat.is_some_and(|c| c.request || c.blocked) {
            return;
        }
        let info = match chat {
            Some(chat) => ChatInfo {
                title: &chat.title,
                kind: chat.kind,
                account: label.as_deref(),
                muted: chat.is_muted(now_ms),
            },
            None => ChatInfo {
                title: fallback,
                kind: ChatKind::Direct,
                account: label.as_deref(),
                muted: false,
            },
        };
        if let Some(alert) = self.notifications.incoming(account, info, message) {
            if let Some(show) = alert.show {
                self.notifier.apply(vec![show]);
            }
            if alert.attention {
                self.attention_requested(ATTENTION_MSEC);
            }
        }
    }

    /// One of our messages changed: notifies about each reaction from someone else that
    /// is new since this run started and wasn't notified yet. Not while its chat is on
    /// screen: the person sees the reaction there.
    pub(super) fn maybe_notify_reactions(&mut self, account: &AccountId, message: &Message) {
        if !message.from_me {
            return;
        }
        let shown = self.account.as_ref() == Some(account);
        let on_screen = shown && self.viewing && self.timeline.chat() == Some(&message.chat);
        let fresh: Vec<Reaction> = message
            .extras
            .reactions
            .iter()
            .filter(|r| !r.from_me && r.sent_at_ms >= self.started_ms)
            .filter(|r| {
                self.seen_reactions.insert((
                    message.id.clone(),
                    r.sender_name.clone(),
                    r.sent_at_ms,
                ))
            })
            .cloned()
            .collect();
        if self.seen_reactions.len() > SEEN_REACTIONS_MAX {
            // Old entries only matter for messages updated again within this run.
            self.seen_reactions.clear();
        }
        if on_screen {
            return;
        }
        let now_ms = self.clock.now_ms();
        for reaction in fresh {
            let label = self.account_label(account);
            let list = if shown {
                Some(&self.chats)
            } else {
                self.others.get(account)
            };
            let fallback = reaction.sender_name.as_deref().unwrap_or("Someone");
            let info = match list.and_then(|l| l.get(&message.chat)) {
                Some(chat) => ChatInfo {
                    title: &chat.title,
                    kind: chat.kind,
                    account: label.as_deref(),
                    muted: chat.is_muted(now_ms),
                },
                None => ChatInfo {
                    title: fallback,
                    kind: ChatKind::Direct,
                    account: label.as_deref(),
                    muted: false,
                },
            };
            if let Some(alert) = self
                .notifications
                .reaction(account, info, message, &reaction)
            {
                if let Some(show) = alert.show {
                    self.notifier.apply(vec![show]);
                }
                if alert.attention {
                    self.attention_requested(ATTENTION_MSEC);
                }
            }
        }
    }

    /// A notification was clicked: close it, open its chat and bring the window up.
    pub(crate) fn notification_activated(&mut self, group: &Group) {
        tracing::info!("a notification was clicked; opening its chat");
        self.notifications.dismissed(group);
        // Some servers (dunst) leave a clicked notification up until it times out.
        self.notifier.apply(vec![NotifyOp::Close(group.clone())]);
        if let Group::Chat(account, chat) = group {
            if self.account.as_ref() != Some(account) && self.account_ids.contains(account) {
                self.use_account(Some(account.clone()));
            }
            if self.chats.get(chat).is_some() {
                self.open_chat(chat.as_str().to_owned());
            }
        }
        self.raise_requested();
    }

    /// The desktop closed a notification (dismissed, or timed out where the server
    /// removes them): its count starts again. Only the D-Bus notifier reports closes.
    #[cfg(target_os = "linux")]
    pub(crate) fn notification_closed(&mut self, group: &Group) {
        self.notifications.dismissed(group);
    }

    /// Shows a notification as the tray icon's message ([`crate::desktop::TrayNotifier`]).
    pub(crate) fn show_tray_message(&mut self, toast: Toast) {
        self.tray_group = Some(toast.group);
        self.tray_message(toast.title, toast.body);
    }
}

impl UiHub {
    /// Sends notifications here from now on (the desktop's, once the hub has a thread
    /// handle to give it).
    pub(crate) fn set_notifier(&mut self, notifier: Box<dyn Notifier>) {
        update!(
            self.sound_available = notifier.controls_sound(),
            sound_available_changed
        );
        self.notifier = notifier;
    }
}
