//! Desktop notifications: what to show, when, and what it says.
//!
//! [`Notifications`] is plain Rust with no Qt and no D-Bus. The hub tells it what happened
//! (an incoming message, a chat's new unread count, startup reaching `ready`) and it answers
//! with [`NotifyOp`]s, which a [`Notifier`] shows on the desktop. The rules follow
//! `SPEC.md` ("Startup", "The Telegram feel"):
//!
//! - **Nothing before the queue is drained.** The phone may already have read what arrived
//!   while Lunfa was closed.
//! - **One notification per chat,** updated in place as more messages arrive, and closed
//!   when the chat's unread count reaches 0, wherever it was read (here or on the phone).
//! - **Three privacy levels** ([`Privacy`]). With [`Privacy::Nothing`] every chat shares one
//!   notification, so not even the number of chats writing to you shows.
//! - **The person's switches** ([`Prefs`]): notifications can be turned off, and an
//!   incoming message can draw attention to the window. The two are independent (unlike
//!   Signal Desktop, where attention needs notifications): with notifications off and
//!   attention on, the taskbar flashes but nothing pops up.
//!
//! - **Reactions to our messages** notify like a message in that chat ("Reacted ❤️ to:
//!   …"), unless the person turned them off ([`Prefs::reactions`]).
//! - **Muted chats** stay quiet, except a mention of us or a reply to one of our messages
//!   (each a switch, on by default as in Signal Desktop). Reactions in them never notify.
//!
//! Which messages count (not our own, not the chat being looked at) is the hub's call: it
//! knows what is on screen.

use std::collections::{BTreeSet, HashMap};

use lunfa_core::{AccountId, ChatId, ChatKind, ConnectionState, Message, Reaction};

/// The most characters of a message a notification shows.
const BODY_MAX_CHARS: usize = 200;

/// The most characters of the reacted-to message a reaction's notification quotes.
const REACTION_QUOTE_MAX_CHARS: usize = 60;

/// What a notification may say about a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub(crate) enum Privacy {
    /// The chat's name and the message (Signal Desktop's default).
    #[default]
    NameAndMessage,
    /// The chat's name, and how many messages; never their text.
    NameOnly,
    /// Only that something arrived: "Lunfa", "New message".
    Nothing,
}

impl Privacy {
    /// Every level, in the order a menu lists them.
    pub(crate) const ALL: [Self; 3] = [Self::NameAndMessage, Self::NameOnly, Self::Nothing];

    /// The name used in settings and in QML.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::NameAndMessage => "name_and_message",
            Self::NameOnly => "name_only",
            Self::Nothing => "nothing",
        }
    }

    /// The level with this name, if there is one.
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.as_str() == name)
    }
}

/// What the tray badge counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub(crate) enum BadgeCount {
    /// Every unread message (Signal Desktop's default, `unread-messages`).
    #[default]
    Messages,
    /// Chats with something unread (`unread-chats`).
    Chats,
}

impl BadgeCount {
    /// Both, in the order a menu lists them.
    pub(crate) const ALL: [Self; 2] = [Self::Messages, Self::Chats];

    /// The name used in settings and in QML.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Messages => "messages",
            Self::Chats => "chats",
        }
    }

    /// The choice with this name, if there is one.
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|b| b.as_str() == name)
    }
}

/// The person's notification settings. The defaults are Signal Desktop's
/// (`STORAGE_KEY_DEFAULTS` in its `ts/types/StorageKeys.std.ts`, checked 14/12/2026).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Prefs {
    /// Show desktop notifications at all.
    pub(crate) enabled: bool,
    /// What they say.
    pub(crate) privacy: Privacy,
    /// Also ask the desktop to draw attention to the window: the taskbar entry flashes,
    /// the Dock icon bounces, or the window manager marks the window urgent.
    pub(crate) draw_attention: bool,
    /// Ask the desktop to play its message sound with each notification. Off in Signal
    /// Desktop (`audio-notification`).
    pub(crate) sound: bool,
    /// What the tray badge counts.
    pub(crate) badge: BadgeCount,
    /// Someone reacting to one of our messages notifies too. On by default, like Telegram
    /// Desktop's "Reactions" switch; Signal Desktop notifies reactions to your messages.
    pub(crate) reactions: bool,
    /// Muted chats' unread messages count in the tray badge and the account rail. Off in
    /// Signal Desktop (`badge-count-muted-conversations`).
    pub(crate) muted_in_badge: bool,
    /// A muted chat still notifies when someone mentions us. On in Signal Desktop
    /// (`DEFAULT_NOTIFY_IF_MUTED` in `ts/util/notifyWhileMuted.std.ts`).
    pub(crate) muted_mentions: bool,
    /// A muted chat still notifies when someone replies to one of our messages. On in
    /// Signal Desktop, as above.
    pub(crate) muted_replies: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            enabled: true,
            privacy: Privacy::default(),
            // Off in Signal Desktop, on in Telegram Desktop. Off: on a tiling window
            // manager an urgent window is loud.
            draw_attention: false,
            sound: false,
            badge: BadgeCount::default(),
            reactions: true,
            muted_in_badge: false,
            muted_mentions: true,
            muted_replies: true,
        }
    }
}

/// What an incoming message does to the desktop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Alert {
    /// The notification to show, if notifications are on.
    pub(crate) show: Option<NotifyOp>,
    /// Also draw attention to the window.
    pub(crate) attention: bool,
}

/// Which notification a message goes into.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum Group {
    /// One per chat, of one account: the same contact's chat in two accounts has the
    /// same id.
    Chat(AccountId, ChatId),
    /// One for everything ([`Privacy::Nothing`]).
    All,
}

/// One notification, as the desktop shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Toast {
    /// Which notification this is; showing the same group again replaces it.
    pub(crate) group: Group,
    /// The first line: the chat's name, or "Lunfa".
    pub(crate) title: String,
    /// The rest: the newest message, or a count.
    pub(crate) body: String,
    /// Play the desktop's message sound with it (where the notifier can say so).
    pub(crate) sound: bool,
}

/// A change to the desktop's notifications.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NotifyOp {
    /// Show this notification, replacing the group's earlier one.
    Show(Toast),
    /// Take the group's notification away.
    Close(Group),
}

/// Where the hub sends its notification changes: the desktop, or a recorder in tests.
pub(crate) trait Notifier: std::fmt::Debug {
    /// Shows or closes notifications. Must not block: the hub runs on the Qt thread.
    fn apply(&self, ops: Vec<NotifyOp>);

    /// Whether this notifier can ask for a sound or for silence ([`Toast::sound`]). Only
    /// then does the window offer the sound switch.
    fn controls_sound(&self) -> bool {
        false
    }
}

/// A chat as a notification needs it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ChatInfo<'a> {
    pub(crate) title: &'a str,
    pub(crate) kind: ChatKind,
    /// Which account it's in, when there is more than one: "Account 2". Shown after the
    /// chat's name, never with [`Privacy::Nothing`].
    pub(crate) account: Option<&'a str>,
    /// Muted (on any of the account's devices): only what [`Prefs`] lets through while
    /// muted notifies.
    pub(crate) muted: bool,
}

/// What one group's notification is showing.
#[derive(Debug, Default)]
struct Shown {
    /// Messages in it since it was last closed.
    count: u32,
    /// The chats in it: one for [`Group::Chat`], any number for [`Group::All`].
    chats: BTreeSet<(AccountId, ChatId)>,
}

/// The notification state of one account.
#[derive(Debug, Default)]
pub(crate) struct Notifications {
    prefs: Prefs,
    /// The core reported the queue drained at least once.
    live: bool,
    /// The account's connection is catching up or down (#63): what arrives is backlog.
    behind: bool,
    /// The app lock covers the window (#44): notifications say only that something came,
    /// whatever the privacy setting.
    locked: bool,
    shown: HashMap<Group, Shown>,
}

impl Notifications {
    pub(crate) fn new(prefs: Prefs) -> Self {
        Self {
            prefs,
            ..Self::default()
        }
    }

    pub(crate) fn prefs(&self) -> Prefs {
        self.prefs
    }

    /// Whether incoming messages notify yet.
    #[cfg(test)]
    pub(crate) fn live(&self) -> bool {
        self.live
    }

    /// The core reported the queue drained (startup state `ready`): from now on, messages
    /// notify, while the account is connected.
    pub(crate) fn queue_drained(&mut self) {
        self.live = true;
    }

    /// The account's connection changed (#63). After a drop, what arrives while it
    /// reconnects and catches up is backlog the phone may already have read: only
    /// `connected` notifies.
    pub(crate) fn connection_changed(&mut self, state: ConnectionState) {
        self.behind = state != ConnectionState::Connected;
    }

    /// A message to notify about arrived in `chat`. `None` before the queue is drained, or
    /// when both switches are off.
    pub(crate) fn incoming(
        &mut self,
        account: &AccountId,
        chat: ChatInfo<'_>,
        message: &Message,
    ) -> Option<Alert> {
        if !self.live || self.behind || !(self.prefs.enabled || self.prefs.draw_attention) {
            return None;
        }
        if chat.muted && !self.breaks_mute(message) {
            return None;
        }
        let privacy = self.privacy();
        let show = self.prefs.enabled.then(|| {
            let group = self.group_of(account, &message.chat);
            let shown = self.shown.entry(group.clone()).or_default();
            shown.count = shown.count.saturating_add(1);
            shown.chats.insert((account.clone(), message.chat.clone()));
            let mut shown_toast = toast(privacy, group, shown, chat, message);
            shown_toast.sound = self.prefs.sound;
            NotifyOp::Show(shown_toast)
        });
        Some(Alert {
            show,
            attention: self.prefs.draw_attention,
        })
    }

    /// Someone reacted to `message`, one of ours: notifies like a message in its chat
    /// ("Reacted ❤️ to: …"). `None` when reaction notifications are off, and whenever
    /// [`Notifications::incoming`] would say `None`.
    pub(crate) fn reaction(
        &mut self,
        account: &AccountId,
        chat: ChatInfo<'_>,
        message: &Message,
        reaction: &Reaction,
    ) -> Option<Alert> {
        // Signal Desktop doesn't notify reactions in a muted chat either.
        if !self.prefs.reactions || chat.muted {
            return None;
        }
        let quoted = one_line(
            &crate::timeline::plain_text(message),
            REACTION_QUOTE_MAX_CHARS,
        );
        let text = if quoted.is_empty() {
            format!("Reacted {} to your message", reaction.emoji)
        } else {
            format!("Reacted {} to: {quoted}", reaction.emoji)
        };
        let as_message = Message {
            text,
            sender_name: reaction.sender_name.clone(),
            from_me: false,
            ..message.clone()
        };
        self.incoming(account, chat, &as_message)
    }

    /// `chat` now has `unread` unread messages. At 0 its notification closes: it was read,
    /// here or on another device. With [`Privacy::Nothing`] the shared notification closes
    /// once every chat in it is read.
    pub(crate) fn unread_changed(
        &mut self,
        account: &AccountId,
        chat: &ChatId,
        unread: u32,
    ) -> Option<NotifyOp> {
        if unread > 0 {
            return None;
        }
        let group = self.group_of(account, chat);
        let shown = self.shown.get_mut(&group)?;
        shown.chats.remove(&(account.clone(), chat.clone()));
        if !shown.chats.is_empty() {
            return None;
        }
        self.shown.remove(&group);
        Some(NotifyOp::Close(group))
    }

    /// The desktop says this notification went away (dismissed or clicked): start its count
    /// again.
    pub(crate) fn dismissed(&mut self, group: &Group) {
        self.shown.remove(group);
    }

    /// Changes the privacy level. Notifications already shown were written for the old
    /// level, so they close.
    pub(crate) fn set_privacy(&mut self, privacy: Privacy) -> Vec<NotifyOp> {
        if privacy == self.prefs.privacy {
            return Vec::new();
        }
        self.prefs.privacy = privacy;
        self.clear()
    }

    /// What notifications say now: the setting, or nothing while the app is locked.
    fn privacy(&self) -> Privacy {
        if self.locked {
            Privacy::Nothing
        } else {
            self.prefs.privacy
        }
    }

    /// The app lock covers the window, or no longer does. Locking closes what is shown,
    /// as it may name a sender or quote a message.
    pub(crate) fn set_locked(&mut self, locked: bool) -> Vec<NotifyOp> {
        if locked == self.locked {
            return Vec::new();
        }
        self.locked = locked;
        if locked { self.clear() } else { Vec::new() }
    }

    /// Turns notifications on or off. Off closes the ones shown.
    pub(crate) fn set_enabled(&mut self, enabled: bool) -> Vec<NotifyOp> {
        if enabled == self.prefs.enabled {
            return Vec::new();
        }
        self.prefs.enabled = enabled;
        if enabled { Vec::new() } else { self.clear() }
    }

    /// Whether notifications ask for the desktop's message sound.
    pub(crate) fn set_sound(&mut self, sound: bool) {
        self.prefs.sound = sound;
    }

    /// What the tray badge counts. Only the hub uses it; kept here with the other switches.
    pub(crate) fn set_badge(&mut self, badge: BadgeCount) {
        self.prefs.badge = badge;
    }

    /// Whether `message`, in a muted chat, notifies anyway: it mentions us, or replies to
    /// one of our messages, and the person kept that on.
    fn breaks_mute(&self, message: &Message) -> bool {
        let mentions_me = message.extras.mentions.iter().any(|m| m.is_me);
        let replies_to_me = message.extras.quote.as_ref().is_some_and(|q| q.from_me);
        (self.prefs.muted_mentions && mentions_me) || (self.prefs.muted_replies && replies_to_me)
    }

    /// What still notifies, and counts, while a chat is muted.
    pub(crate) fn set_muted(&mut self, in_badge: bool, mentions: bool, replies: bool) {
        self.prefs.muted_in_badge = in_badge;
        self.prefs.muted_mentions = mentions;
        self.prefs.muted_replies = replies;
    }

    /// Whether reactions to our messages notify.
    pub(crate) fn set_reactions(&mut self, reactions: bool) {
        self.prefs.reactions = reactions;
    }

    /// Whether incoming messages also draw attention to the window.
    pub(crate) fn set_draw_attention(&mut self, draw_attention: bool) {
        self.prefs.draw_attention = draw_attention;
    }

    /// Closes everything, as when the account goes away.
    pub(crate) fn clear(&mut self) -> Vec<NotifyOp> {
        let mut groups: Vec<Group> = self.shown.drain().map(|(g, _)| g).collect();
        groups.sort();
        groups.into_iter().map(NotifyOp::Close).collect()
    }

    fn group_of(&self, account: &AccountId, chat: &ChatId) -> Group {
        match self.privacy() {
            Privacy::Nothing => Group::All,
            Privacy::NameAndMessage | Privacy::NameOnly => {
                Group::Chat(account.clone(), chat.clone())
            }
        }
    }
}

/// "New message", "3 new messages".
fn count_text(count: u32) -> String {
    match count {
        0 | 1 => String::from("New message"),
        n => format!("{n} new messages"),
    }
}

/// The chat's name, with the count once there is more than one: "Martín (3)".
fn titled(title: &str, count: u32) -> String {
    if count > 1 {
        format!("{title} ({count})")
    } else {
        title.to_owned()
    }
}

fn toast(
    privacy: Privacy,
    group: Group,
    shown: &Shown,
    chat: ChatInfo<'_>,
    message: &Message,
) -> Toast {
    let (title, body) = match privacy {
        Privacy::NameAndMessage => {
            let text = one_line(&crate::timeline::plain_text(message), BODY_MAX_CHARS);
            let text = if !text.is_empty() {
                text
            } else {
                // A photo or file with no caption says what it is.
                match message.attachments.first() {
                    Some(a) if a.voice_note => String::from("Voice message"),
                    Some(a) if a.is_image() => String::from("Photo"),
                    Some(_) => String::from("File"),
                    None => String::from("Message"),
                }
            };
            let body = match (chat.kind, message.sender_name.as_deref()) {
                (ChatKind::Group, Some(sender)) => format!("{sender}: {text}"),
                _ => text,
            };
            (
                with_account(titled(chat.title, shown.count), chat.account),
                body,
            )
        }
        Privacy::NameOnly => (
            with_account(chat.title.to_owned(), chat.account),
            count_text(shown.count),
        ),
        Privacy::Nothing => (String::from("Lunfa"), count_text(shown.count)),
    };
    Toast {
        group,
        title,
        body,
        sound: false,
    }
}

/// "Martín (3) · Account 2" when there are several accounts.
fn with_account(title: String, account: Option<&str>) -> String {
    match account {
        Some(label) => format!("{title} · {label}"),
        None => title,
    }
}

/// The text on one line, cut to `max` characters with an ellipsis.
fn one_line(text: &str, max: usize) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        return flat;
    }
    let mut cut: String = flat.chars().take(max.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

#[cfg(test)]
mod tests {
    use super::*;

    fn acc() -> AccountId {
        AccountId::try_from("acc-1").unwrap()
    }

    fn id(chat: &str) -> ChatId {
        ChatId::try_from(chat).unwrap()
    }

    fn message(chat: &str, sender: Option<&str>, text: &str) -> Message {
        Message {
            id: lunfa_core::MessageId::try_from("m1").unwrap(),
            chat: id(chat),
            from_me: false,
            sender_name: sender.map(str::to_owned),
            text: text.to_owned(),
            sent_at_ms: 1,
            status: None,
            attachments: Vec::new(),
            extras: lunfa_core::MessageExtras::default(),
        }
    }

    const MARTIN: ChatInfo<'static> = ChatInfo {
        title: "Martín",
        kind: ChatKind::Direct,
        account: None,
        muted: false,
    };
    const ASADO: ChatInfo<'static> = ChatInfo {
        title: "Asado del domingo",
        kind: ChatKind::Group,
        account: None,
        muted: false,
    };

    fn live(privacy: Privacy) -> Notifications {
        let mut n = Notifications::new(Prefs {
            privacy,
            ..Prefs::default()
        });
        n.queue_drained();
        n
    }

    fn shown(alert: Option<Alert>) -> Toast {
        match alert.and_then(|a| a.show) {
            Some(NotifyOp::Show(toast)) => toast,
            other => panic!("expected a notification, got {other:?}"),
        }
    }

    #[test]
    fn a_reconnect_backlog_does_not_notify() {
        let mut n = live(Privacy::NameAndMessage);
        for state in [
            ConnectionState::Offline,
            ConnectionState::Connecting,
            ConnectionState::CatchingUp,
        ] {
            n.connection_changed(state);
            assert_eq!(
                n.incoming(&acc(), MARTIN, &message("chat-martin", None, "old")),
                None,
                "{state:?}"
            );
        }
        n.connection_changed(ConnectionState::Connected);
        assert!(
            n.incoming(&acc(), MARTIN, &message("chat-martin", None, "new"))
                .is_some()
        );
    }

    #[test]
    fn nothing_notifies_until_the_queue_is_drained() {
        let mut n = Notifications::new(Prefs::default());
        assert!(!n.live());
        assert_eq!(
            n.incoming(&acc(), MARTIN, &message("chat-martin", None, "hola")),
            None
        );
        n.queue_drained();
        let toast = shown(n.incoming(&acc(), MARTIN, &message("chat-martin", None, "hola")));
        assert_eq!(
            (toast.title.as_str(), toast.body.as_str()),
            ("Martín", "hola")
        );
        assert_eq!(
            toast.group,
            Group::Chat(acc(), id("chat-martin")),
            "the backlog was not counted"
        );
    }

    #[test]
    fn a_photo_without_a_caption_says_photo() {
        let mut n = live(Privacy::NameAndMessage);
        let mut photo = message("chat-martin", None, "");
        photo.attachments = vec![lunfa_core::AttachmentSummary {
            id: lunfa_core::AttachmentId::try_from("0").unwrap(),
            content_type: "image/jpeg".into(),
            size_bytes: 1,
            width: None,
            height: None,
            blurhash: None,
            file_name: None,
            voice_note: false,
            gif: false,
            state: lunfa_core::AttachmentState::NotDownloaded,
        }];
        let toast = shown(n.incoming(&acc(), MARTIN, &photo));
        assert_eq!(toast.body, "Photo");
    }

    #[test]
    fn while_locked_notifications_name_no_one() {
        let mut n = live(Privacy::NameAndMessage);
        let first = message("group-asado", Some("Lucía"), "uno");
        assert_eq!(
            shown(n.incoming(&acc(), ASADO, &first)).title,
            "Asado del domingo"
        );
        assert!(
            !n.set_locked(true).is_empty(),
            "locking closes what names a sender"
        );
        let second = message("group-asado", Some("Lucía"), "dos");
        let toast = shown(n.incoming(&acc(), ASADO, &second));
        assert_eq!(
            (toast.title.as_str(), toast.body.as_str()),
            ("Lunfa", "New message")
        );
        assert!(n.set_locked(false).is_empty());
        let third = message("group-asado", Some("Lucía"), "tres");
        assert_eq!(
            shown(n.incoming(&acc(), ASADO, &third)).title,
            "Asado del domingo"
        );
    }

    #[test]
    fn each_privacy_level_says_only_what_it_allows() {
        let msg = message("group-asado", Some("Lucía"), "Llevo el vino");
        let toast = shown(live(Privacy::NameAndMessage).incoming(&acc(), ASADO, &msg));
        assert_eq!(toast.title, "Asado del domingo");
        assert_eq!(toast.body, "Lucía: Llevo el vino");

        let toast = shown(live(Privacy::NameOnly).incoming(&acc(), ASADO, &msg));
        assert_eq!(toast.title, "Asado del domingo");
        assert_eq!(toast.body, "New message");
        assert!(!toast.body.contains("vino") && !toast.body.contains("Lucía"));

        let toast = shown(live(Privacy::Nothing).incoming(&acc(), ASADO, &msg));
        assert_eq!(
            (toast.title.as_str(), toast.body.as_str()),
            ("Lunfa", "New message")
        );
        assert_eq!(toast.group, Group::All);
    }

    #[test]
    fn a_chat_keeps_one_notification_that_counts_up() {
        let mut n = live(Privacy::NameAndMessage);
        shown(n.incoming(&acc(), MARTIN, &message("chat-martin", None, "uno")));
        let toast = shown(n.incoming(&acc(), MARTIN, &message("chat-martin", None, "dos")));
        assert_eq!(toast.title, "Martín (2)");
        assert_eq!(toast.body, "dos", "the newest message");
        assert_eq!(toast.group, Group::Chat(acc(), id("chat-martin")));

        let mut n = live(Privacy::NameOnly);
        for _ in 0..3 {
            n.incoming(&acc(), MARTIN, &message("chat-martin", None, "x"));
        }
        let toast = shown(n.incoming(&acc(), MARTIN, &message("chat-martin", None, "x")));
        assert_eq!(
            (toast.title.as_str(), toast.body.as_str()),
            ("Martín", "4 new messages")
        );
    }

    #[test]
    fn reading_a_chat_closes_its_notification_and_restarts_the_count() {
        let mut n = live(Privacy::NameAndMessage);
        n.incoming(&acc(), MARTIN, &message("chat-martin", None, "uno"));
        n.incoming(&acc(), MARTIN, &message("chat-martin", None, "dos"));
        assert_eq!(n.unread_changed(&acc(), &id("chat-martin"), 1), None);
        assert_eq!(
            n.unread_changed(&acc(), &id("chat-martin"), 0),
            Some(NotifyOp::Close(Group::Chat(acc(), id("chat-martin"))))
        );
        assert_eq!(
            n.unread_changed(&acc(), &id("chat-martin"), 0),
            None,
            "closed once"
        );
        let toast = shown(n.incoming(&acc(), MARTIN, &message("chat-martin", None, "tres")));
        assert_eq!(toast.title, "Martín");
    }

    #[test]
    fn the_shared_notification_closes_when_every_chat_in_it_is_read() {
        let mut n = live(Privacy::Nothing);
        n.incoming(&acc(), MARTIN, &message("chat-martin", None, "a"));
        let toast = shown(n.incoming(&acc(), ASADO, &message("group-asado", Some("Lucía"), "b")));
        assert_eq!(toast.body, "2 new messages");
        assert_eq!(n.unread_changed(&acc(), &id("chat-martin"), 0), None);
        assert_eq!(
            n.unread_changed(&acc(), &id("group-asado"), 0),
            Some(NotifyOp::Close(Group::All))
        );
    }

    #[test]
    fn changing_the_level_closes_what_was_written_for_the_old_one() {
        let mut n = live(Privacy::NameAndMessage);
        n.incoming(&acc(), MARTIN, &message("chat-martin", None, "a"));
        n.incoming(&acc(), ASADO, &message("group-asado", None, "b"));
        assert_eq!(n.set_privacy(Privacy::NameAndMessage), Vec::new());
        assert_eq!(
            n.set_privacy(Privacy::Nothing),
            vec![
                NotifyOp::Close(Group::Chat(acc(), id("chat-martin"))),
                NotifyOp::Close(Group::Chat(acc(), id("group-asado"))),
            ]
        );
        let toast = shown(n.incoming(&acc(), MARTIN, &message("chat-martin", None, "c")));
        assert_eq!(
            (toast.title.as_str(), toast.body.as_str()),
            ("Lunfa", "New message")
        );
    }

    #[test]
    fn a_dismissed_notification_starts_counting_again() {
        let mut n = live(Privacy::NameOnly);
        n.incoming(&acc(), MARTIN, &message("chat-martin", None, "a"));
        n.dismissed(&Group::Chat(acc(), id("chat-martin")));
        let toast = shown(n.incoming(&acc(), MARTIN, &message("chat-martin", None, "b")));
        assert_eq!(toast.body, "New message");
        assert_eq!(
            n.clear(),
            vec![NotifyOp::Close(Group::Chat(acc(), id("chat-martin")))]
        );
    }

    #[test]
    fn long_or_empty_messages_stay_short_and_on_one_line() {
        let mut n = live(Privacy::NameAndMessage);
        let long = "a\n".repeat(400);
        let toast = shown(n.incoming(&acc(), MARTIN, &message("chat-martin", None, &long)));
        assert_eq!(toast.body.chars().count(), BODY_MAX_CHARS);
        assert!(toast.body.ends_with('…') && !toast.body.contains('\n'));
        let toast = shown(n.incoming(&acc(), MARTIN, &message("chat-martin", None, "  ")));
        assert_eq!(toast.body, "Message");
    }

    #[test]
    fn privacy_names_round_trip() {
        for level in Privacy::ALL {
            assert_eq!(Privacy::from_name(level.as_str()), Some(level));
        }
        assert_eq!(Privacy::from_name("loud"), None);
        assert_eq!(Privacy::default(), Privacy::NameAndMessage);
    }

    #[test]
    fn turning_notifications_off_closes_them_and_stops_new_ones() {
        let mut n = live(Privacy::NameAndMessage);
        shown(n.incoming(&acc(), MARTIN, &message("chat-martin", None, "uno")));
        assert_eq!(
            n.set_enabled(false),
            vec![NotifyOp::Close(Group::Chat(acc(), id("chat-martin")))]
        );
        assert_eq!(n.set_enabled(false), Vec::new(), "already off");
        assert_eq!(
            n.incoming(&acc(), MARTIN, &message("chat-martin", None, "dos")),
            None
        );
        assert_eq!(n.set_enabled(true), Vec::new());
        let toast = shown(n.incoming(&acc(), MARTIN, &message("chat-martin", None, "tres")));
        assert_eq!(toast.title, "Martín", "the count started again");
    }

    #[test]
    fn attention_is_drawn_only_when_asked() {
        let mut n = live(Privacy::NameAndMessage);
        let alert = n.incoming(&acc(), MARTIN, &message("chat-martin", None, "uno"));
        assert_eq!(alert.map(|a| a.attention), Some(false), "off by default");
        n.set_draw_attention(true);
        let alert = n.incoming(&acc(), MARTIN, &message("chat-martin", None, "dos"));
        assert_eq!(alert.map(|a| a.attention), Some(true));
    }

    #[test]
    fn attention_works_with_notifications_off() {
        let mut n = live(Privacy::NameAndMessage);
        n.set_enabled(false);
        n.set_draw_attention(true);
        assert_eq!(
            n.incoming(&acc(), MARTIN, &message("chat-martin", None, "uno")),
            Some(Alert {
                show: None,
                attention: true
            }),
            "the window flashes, nothing pops up"
        );
        n.set_draw_attention(false);
        assert_eq!(
            n.incoming(&acc(), MARTIN, &message("chat-martin", None, "dos")),
            None,
            "both off: nothing at all"
        );
        n.set_enabled(true);
        let toast = shown(n.incoming(&acc(), MARTIN, &message("chat-martin", None, "tres")));
        assert_eq!(
            toast.body, "tres",
            "messages while off didn't count toward the notification"
        );
    }

    #[test]
    fn nothing_draws_attention_before_the_queue_is_drained() {
        let mut n = Notifications::new(Prefs {
            enabled: false,
            draw_attention: true,
            ..Prefs::default()
        });
        assert_eq!(
            n.incoming(&acc(), MARTIN, &message("chat-martin", None, "hola")),
            None
        );
    }

    #[test]
    fn notifications_ask_for_sound_only_when_it_is_on() {
        let mut n = live(Privacy::NameAndMessage);
        assert!(!n.prefs().sound, "off by default, as in Signal Desktop");
        let quiet = shown(n.incoming(&acc(), MARTIN, &message("a", None, "hola")));
        assert!(!quiet.sound);
        n.set_sound(true);
        let loud = shown(n.incoming(&acc(), MARTIN, &message("a", None, "¿estás?")));
        assert!(loud.sound);
    }

    #[test]
    fn badge_count_names_round_trip() {
        for badge in BadgeCount::ALL {
            assert_eq!(BadgeCount::from_name(badge.as_str()), Some(badge));
        }
        assert_eq!(BadgeCount::from_name("muted"), None);
        assert_eq!(Prefs::default().badge, BadgeCount::Messages);
    }

    #[test]
    fn the_same_chat_in_two_accounts_gets_two_notifications() {
        let mut n = live(Privacy::NameAndMessage);
        let other = AccountId::try_from("acc-2").unwrap();
        let a = shown(n.incoming(&acc(), MARTIN, &message("chat-martin", None, "uno")));
        let in_other = ChatInfo {
            account: Some("Account 2"),
            ..MARTIN
        };
        let b = shown(n.incoming(&other, in_other, &message("chat-martin", None, "dos")));
        assert_ne!(a.group, b.group);
        assert_eq!(b.title, "Martín · Account 2");
        assert_eq!(b.body, "dos");
        // Reading it in one account closes only that one.
        assert_eq!(
            n.unread_changed(&other, &id("chat-martin"), 0),
            Some(NotifyOp::Close(b.group))
        );
        assert_eq!(n.unread_changed(&other, &id("chat-martin"), 0), None);
        let again = shown(n.incoming(&acc(), MARTIN, &message("chat-martin", None, "tres")));
        assert_eq!(
            again.title, "Martín (2)",
            "the first account's count went on"
        );
    }

    #[test]
    fn nothing_says_no_account_either() {
        let mut n = live(Privacy::Nothing);
        let info = ChatInfo {
            account: Some("Account 2"),
            ..MARTIN
        };
        let toast = shown(n.incoming(&acc(), info, &message("chat-martin", None, "x")));
        assert_eq!(toast.title, "Lunfa");
    }
}
