//! Chats and messages, as the UI sees them.
//!
//! These types are the contract between the core team and the UI team (`AGENTS.md`,
//! "Teams"). They say what the UI can show, not how Signal or presage store it: ids are
//! opaque strings made by the backend, and times are milliseconds since the Unix epoch.

use std::fmt;

use serde::{Deserialize, Serialize};

/// The longest chat or message id accepted.
pub const OPAQUE_ID_MAX_LEN: usize = 128;

/// Why a string is not a valid chat or message id.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "id must be 1 to {OPAQUE_ID_MAX_LEN} characters of A-Z, a-z, 0-9, '-', '_', '.', ':' and '='"
)]
pub struct InvalidId;

pub(crate) fn check_opaque(value: &str) -> Result<(), InvalidId> {
    let valid_char =
        |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':' | '=');
    if value.is_empty() || value.len() > OPAQUE_ID_MAX_LEN || !value.chars().all(valid_char) {
        return Err(InvalidId);
    }
    Ok(())
}

macro_rules! opaque_id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl $name {
            /// The id as text.
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }

            /// For ids written in Lunfa's own source (demo data, examples). A test
            /// checks every such constant; a bad one trips the debug assertion.
            pub(crate) fn new_unchecked(value: &str) -> Self {
                debug_assert!(check_opaque(value).is_ok(), "bad built-in id {value:?}");
                Self(value.to_owned())
            }
        }

        impl TryFrom<&str> for $name {
            type Error = InvalidId;

            fn try_from(value: &str) -> Result<Self, Self::Error> {
                check_opaque(value)?;
                Ok(Self(value.to_owned()))
            }
        }

        impl TryFrom<String> for $name {
            type Error = InvalidId;

            fn try_from(value: String) -> Result<Self, Self::Error> {
                check_opaque(&value)?;
                Ok(Self(value))
            }
        }

        impl From<$name> for String {
            fn from(id: $name) -> Self {
                id.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

opaque_id!(
    /// One chat (a person, a group, or Note to Self) within one account. Opaque: made by
    /// the backend, never a phone number (`+` is not allowed), stable across restarts.
    ChatId
);
opaque_id!(
    /// One message within one chat. Opaque and stable; the UI only compares and echoes it.
    MessageId
);
opaque_id!(
    /// One scheduled send within one account
    /// ([`Command::ScheduleSend`](crate::Command::ScheduleSend)). Opaque; the UI only
    /// echoes it back.
    ScheduleId
);
opaque_id!(
    /// One attachment within one message. Opaque and stable; the UI only echoes it back
    /// in [`Command::LoadAttachment`](crate::Command::LoadAttachment).
    AttachmentId
);

/// What kind of chat it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatKind {
    /// A one-to-one chat with another person.
    Direct,
    /// A group chat.
    Group,
    /// The account's own Note to Self.
    NoteToSelf,
}

/// One row of the chat list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatSummary {
    /// The chat.
    pub id: ChatId,
    /// What kind of chat.
    pub kind: ChatKind,
    /// The name to show: the contact's or group's name, or "Note to Self".
    pub title: String,
    /// The last message, shortened for the list; `None` for an empty chat.
    pub last_message_preview: Option<String>,
    /// When something last happened in the chat (ms since the epoch); sorts the list.
    pub last_activity_ms: u64,
    /// Messages not read yet.
    pub unread_count: u32,
    /// Until when the chat is muted (ms since the epoch), as set on any of the account's
    /// devices; [`MUTED_FOREVER_MS`] for "always". `None`, or a time in the past: not
    /// muted. Left out of the JSON when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub muted_until_ms: Option<u64>,
    /// The text typed and not sent yet, kept on this device only
    /// ([`Command::SetDraft`](crate::Command::SetDraft)). Left out of the JSON when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft: Option<String>,
    /// Where the timeline was left: a message and an offset
    /// ([`Command::SetScrollAnchor`](crate::Command::SetScrollAnchor)). The offset is an
    /// opaque number the UI owns, kept as given. This device only; `None` means at the
    /// newest message. Left out of the JSON when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scroll_anchor: Option<(MessageId, i32)>,
    /// A message request (#208): someone we never accepted wrote first. Until it is
    /// accepted ([`Command::AcceptChat`](crate::Command::AcceptChat)), here or on another
    /// of our devices, they get no read receipts, typing or profile from us, and sends to
    /// it answer `not_allowed`. Left out of the JSON when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub request: bool,
    /// We blocked them ([`Command::BlockChat`](crate::Command::BlockChat)): nothing is
    /// sent to them, and sends answer `not_allowed`. Left out of the JSON when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub blocked: bool,
    /// The chat's disappearing-message timer, in seconds, if on (#38): new messages in
    /// it disappear this long after being sent (ours) or read (theirs). Set with
    /// [`Command::SetChatTimer`](crate::Command::SetChatTimer). Left out when off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expire_timer_s: Option<u32>,
    /// Why we can't write in this group now (#255), if so: show the composer off with
    /// the reason. Left out of the JSON when `None`, which every 1:1 chat is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send_blocked: Option<SendBlocked>,
    /// A Lunfa-only chat (#81): history brought in by an import (a Telegram group, or a
    /// person with no Signal chat). Read-only: nothing can be sent to it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub local_only: bool,
}

/// Why a group takes no messages from us ([`ChatSummary::send_blocked`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SendBlocked {
    /// We aren't a member: we left or were removed, or the group ended. Also a group we
    /// were only invited to.
    NotMember,
    /// Only admins may send, and we aren't one.
    AdminsOnly,
}

impl SendBlocked {
    /// The name in the database and on the wire.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotMember => "not_member",
            Self::AdminsOnly => "admins_only",
        }
    }

    /// From [`SendBlocked::as_str`].
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "not_member" => Some(Self::NotMember),
            "admins_only" => Some(Self::AdminsOnly),
            _ => None,
        }
    }
}

impl ChatSummary {
    /// Why nothing may be sent to this chat now, if so: it is Lunfa-only (#81), a
    /// message request not yet accepted (#208), its person is blocked, or a group that
    /// takes no messages from us (#255).
    #[must_use]
    pub fn closed_to_sends(&self) -> Option<&'static str> {
        if self.local_only {
            Some("this chat holds imported history only: nothing can be sent to it")
        } else if self.blocked {
            Some("this person is blocked: unblock them to send")
        } else if self.request {
            Some("this is a message request: accept it to send")
        } else {
            match self.send_blocked {
                Some(SendBlocked::NotMember) => Some("you're not a member of this group"),
                Some(SendBlocked::AdminsOnly) => {
                    Some("only admins can send messages to this group")
                }
                None => None,
            }
        }
    }
}

/// [`ChatSummary::muted_until_ms`] for a chat muted until it's unmuted: Signal's
/// `i64::MAX`.
pub const MUTED_FOREVER_MS: u64 = 9_223_372_036_854_775_807;

impl ChatSummary {
    /// Whether the chat is muted at `now_ms`.
    #[must_use]
    pub fn is_muted(&self, now_ms: u64) -> bool {
        self.muted_until_ms.is_some_and(|until| until > now_ms)
    }
}

/// Where one of our own messages is on its way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageStatus {
    /// Not yet accepted by Signal's server.
    Sending,
    /// Accepted by the server.
    Sent,
    /// Delivered to at least one of the recipient's devices.
    Delivered,
    /// Read by the recipient.
    Read,
    /// Could not be sent.
    Failed,
}

/// One message, as the timeline shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    /// The message.
    pub id: MessageId,
    /// The chat it belongs to.
    pub chat: ChatId,
    /// True if we sent it (from this device or another of ours).
    pub from_me: bool,
    /// The sender's name, for messages from others; `None` for ours.
    pub sender_name: Option<String>,
    /// The text, or the caption of its attachments. Plain text only for now. Empty for a
    /// message with only attachments.
    pub text: String,
    /// When it was sent (ms since the epoch, the sender's clock).
    pub sent_at_ms: u64,
    /// For our own messages: how far it got. `None` for messages from others.
    pub status: Option<MessageStatus>,
    /// Its attachments, in the sender's order. Left out of the JSON when empty. For
    /// view-once media see [`MessageExtras::view_once`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<AttachmentSummary>,
    /// Everything beyond text and attachments (#32): what kind of message it is,
    /// reactions, the quoted message, edits, deletes and mentions. On the wire its fields
    /// sit beside the others, and each is left out when empty, so a plain text message
    /// looks as it did before.
    #[serde(flatten)]
    pub extras: MessageExtras,
}

/// What a [`Message`] carries beyond its text and attachments (#32). The default is a
/// plain message with none of it.
///
/// Reactions, edits and deletes change a message that already exists: they arrive as
/// [`Event::MessageUpdated`](crate::Event::MessageUpdated) with the whole message as it is
/// now, never as events of their own.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageExtras {
    /// What to draw. For anything but [`MessageKind::Text`] the core writes `text` itself,
    /// in plain words, such as "Ana added Martín" or "Missed voice call".
    #[serde(default, skip_serializing_if = "MessageKind::is_text")]
    pub kind: MessageKind,
    /// One per person, oldest first. A new reaction from the same person replaces theirs;
    /// a removed one disappears.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reactions: Vec<Reaction>,
    /// The message this one replies to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote: Option<Quote>,
    /// Set once the sender edited it: when the newest edit was sent. `text` is already the
    /// newest version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edited_at_ms: Option<u64>,
    /// The sender deleted it for everyone. `text`, the attachments, the quote and the
    /// mentions are emptied; draw "This message was deleted".
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deleted: bool,
    /// The @mentions in `text`, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mentions: Vec<Mention>,
    /// A disappearing message: the sender's timer, in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expire_timer_s: Option<u32>,
    /// When it disappears, once its timer runs: from when we sent it, or from when we read
    /// it (someone else's). The core deletes it then and pushes
    /// [`Event::MessageRemoved`](crate::Event::MessageRemoved).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<u64>,
    /// View-once media (#38): its one photo or video is in `attachments` (for its kind and
    /// size), but only [`Command::OpenViewOnce`](crate::Command::OpenViewOnce) shows it,
    /// once; [`Command::LoadAttachment`](crate::Command::LoadAttachment) answers
    /// `not_allowed`, thumbnails too. Draw it as a "View photo" button.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub view_once: bool,
    /// View-once media that was opened, here or on another of our devices, or that we
    /// sent: `attachments` is empty and its bytes are gone. Draw "Viewed".
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub viewed: bool,
    /// Where an imported message came from, so the timeline can mark it: `"telegram"`
    /// for a Telegram import (#81). `None` for Signal's own messages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imported_from: Option<String>,
    /// For our own message in a group, sent from this device (#255): how many members it
    /// reached and who it missed. Show "Sent to 4 of 5" with a retry when `failed` isn't
    /// empty ([`Command::RetrySend`](crate::Command::RetrySend)). Absent for everything
    /// else, our messages sent from the phone too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_delivery: Option<GroupDelivery>,
    /// A group call's row (#32) while the call is still running, as Signal's calling
    /// server last said: show it as in progress. Lunfa has no calls, so there is
    /// nothing to join.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub call_active: bool,
    /// When a group call ended, if we saw it end (to within about a minute). Its row's
    /// `text` then says how long it lasted, as "Group call, 12 min".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_ended_at_ms: Option<u64>,
}

/// A group call's row once it ended (#32): "Group call, 12 min", at least a minute,
/// and "Group call, 1 h 5 min" from an hour.
#[must_use]
pub fn group_call_ended_text(started_at_ms: u64, ended_at_ms: u64) -> String {
    let minutes = ended_at_ms
        .saturating_sub(started_at_ms)
        .div_ceil(60_000)
        .max(1);
    match (minutes / 60, minutes % 60) {
        (0, m) => format!("Group call, {m} min"),
        (h, 0) => format!("Group call, {h} h"),
        (h, m) => format!("Group call, {h} h {m} min"),
    }
}

/// How far our message in a group got ([`MessageExtras::group_delivery`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupDelivery {
    /// Members it reached.
    pub sent: u32,
    /// Members it was for (not us).
    pub total: u32,
    /// Members it missed, to name in the retry line.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed: Vec<DeliveryMiss>,
}

/// A member a group message missed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryMiss {
    /// Who, as the id of their one-to-one chat (whether or not it has messages).
    pub recipient: ChatId,
    /// Their name as the UI shows it.
    pub name: String,
}

/// What kind of message a [`Message`] is, so the timeline knows how to draw it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageKind {
    /// A normal message: text, attachments, or both.
    #[default]
    Text,
    /// A sticker: one image attachment, drawn without a bubble. `text` is its emoji, if
    /// any.
    Sticker,
    /// A change to a group (members, title, photo, settings), drawn as a centred line.
    GroupUpdate,
    /// A voice or video call, answered or missed, drawn as a centred line.
    Call,
    /// A reply to a story. `quote` names the story, without a message id (stories are not
    /// in the timeline).
    StoryReply,
    /// Someone changed the chat's disappearing-message timer, drawn as a centred line.
    /// `extras.expire_timer_s` is the new timer (absent: turned off) and `from_me` says
    /// who; `text` is a plain wording to fall back on. It has no timer of its own.
    TimerChange,
    /// A contact's safety number changed (their identity key: a new phone, a reinstall,
    /// or someone else), drawn as a centred line. `text` says whose ("Your safety number
    /// with Ana changed"); `sender_name` is that contact. Never unread, no timer.
    SafetyNumberChange,
    /// A message from this contact arrived but couldn't be read (it didn't decrypt), drawn
    /// as a centred line so it doesn't go missing without a word. `text` says whose and
    /// what to do ([`delivery_issue_text`]); `sender_name` is that contact. Never
    /// unread, no timer.
    DeliveryIssue,
}

/// A delivery issue notice's wording ([`MessageKind::DeliveryIssue`]).
#[must_use]
pub fn delivery_issue_text(name: &str) -> String {
    format!("A message from {name} couldn't be read. Ask them to send it again.")
}

impl MessageKind {
    /// True for [`MessageKind::Text`], the default.
    #[must_use]
    pub fn is_text(&self) -> bool {
        *self == Self::Text
    }

    /// Whether an incoming message of this kind counts toward a chat's unread count.
    /// Group changes, timer changes and calls don't: they are centred lines, and Lunfa can't tell a
    /// missed call from an answered one yet.
    #[must_use]
    pub fn counts_as_unread(&self) -> bool {
        !matches!(
            self,
            Self::GroupUpdate
                | Self::Call
                | Self::TimerChange
                | Self::SafetyNumberChange
                | Self::DeliveryIssue
        )
    }
}

/// A timer notice's plain wording ([`MessageKind::TimerChange`]): "You set
/// disappearing messages to 1 week", "Ana turned off disappearing messages". `who` is
/// `None` for us.
#[must_use]
pub fn timer_change_text(who: Option<&str>, seconds: Option<u32>) -> String {
    let who = who.unwrap_or("You");
    match seconds.filter(|s| *s > 0) {
        None => format!("{who} turned off disappearing messages"),
        Some(s) => format!("{who} set disappearing messages to {}", timer_words(s)),
    }
}

/// A timer notice's wording when who changed it isn't known (chat-list previews):
/// "Disappearing messages set to 1 week", "Disappearing messages turned off".
#[must_use]
pub fn timer_summary(seconds: Option<u32>) -> String {
    match seconds.filter(|s| *s > 0) {
        None => "Disappearing messages turned off".to_owned(),
        Some(s) => format!("Disappearing messages set to {}", timer_words(s)),
    }
}

/// A timer in words, in its largest whole unit: "1 week", "8 hours", "90 seconds".
fn timer_words(seconds: u32) -> String {
    const UNITS: [(u32, &str); 5] = [
        (7 * 24 * 60 * 60, "week"),
        (24 * 60 * 60, "day"),
        (60 * 60, "hour"),
        (60, "minute"),
        (1, "second"),
    ];
    let (size, unit) = UNITS
        .into_iter()
        .find(|(size, _)| seconds.is_multiple_of(*size))
        .unwrap_or((1, "second"));
    let n = seconds / size;
    format!("{n} {unit}{}", if n == 1 { "" } else { "s" })
}

/// Someone's reaction to a message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reaction {
    /// The emoji.
    pub emoji: String,
    /// True for our own reaction (from any of our devices).
    pub from_me: bool,
    /// Who reacted, for showing in a list; `None` for us.
    pub sender_name: Option<String>,
    /// When they reacted.
    pub sent_at_ms: u64,
}

/// The message a reply quotes, as the reply carries it: the quoted text may be gone, or
/// may never have been on this device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Quote {
    /// The quoted message in the same chat, to jump to it; `None` when it is not on this
    /// device (older than our history, or a story).
    pub message: Option<MessageId>,
    /// True when we wrote the quoted message.
    pub from_me: bool,
    /// Who wrote it; `None` for us.
    pub sender_name: Option<String>,
    /// Its text as the reply quotes it, possibly shortened. Empty for an attachment only.
    pub text: String,
    /// True when the quoted message had attachments.
    pub has_attachments: bool,
}

/// An @mention inside a message's text.
///
/// The range counts **UTF-16 code units**, as Signal and QML strings both do, so the UI
/// can style `text.substring(start, start + length)` directly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mention {
    /// Where the mention starts in `text`, in UTF-16 code units.
    pub start: u32,
    /// How long the mention's placeholder is, in UTF-16 code units.
    pub length: u32,
    /// Who is mentioned, as the UI should show it (without the @).
    pub name: String,
    /// True when it mentions us: highlight it, and it may notify in a muted chat.
    pub is_me: bool,
    /// Who, as the id of their one-to-one chat (#255), the same id
    /// [`OutgoingMention::recipient`] takes. Absent when unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipient: Option<ChatId>,
}

/// A chat a forward went to ([`crate::Event::Forwarded`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForwardSent {
    /// The chat.
    pub chat: ChatId,
    /// The new message there.
    pub message: MessageId,
    /// The comment sent after it, if one was asked and it went.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<MessageId>,
    /// Why the comment asked didn't go, if it didn't: the forward itself stands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment_failed: Option<CommentFailed>,
}

/// Why a forward's comment didn't go to a chat the forward went to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommentFailed {
    /// Why, for code to match on.
    pub code: crate::api::ErrorCode,
    /// Why, for people.
    pub message: String,
}

/// A chat a forward didn't go to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForwardFailed {
    /// The chat.
    pub chat: ChatId,
    /// Why, for code to match on.
    pub code: crate::api::ErrorCode,
    /// Why, for people.
    pub message: String,
}

/// Someone we can start a one-to-one chat with, as `list_contacts` gives them: the
/// contacts the phone synced, by name. Never a phone number.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Contact {
    /// Their one-to-one chat's id, whether it exists yet or not: what
    /// `open_direct_chat` takes.
    pub recipient: ChatId,
    /// Their name as the UI shows it.
    pub name: String,
    /// Whether that chat is in the chat list already.
    pub has_chat: bool,
}

/// A member of a group, as `list_group_members` gives them (#255): to pick whom to
/// mention.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupMember {
    /// The id of their one-to-one chat: what [`OutgoingMention::recipient`] takes.
    pub recipient: ChatId,
    /// Their name as the UI shows it.
    pub name: String,
}

/// Checks `mentions` against `text`: each range inside it and covering U+FFFC, sorted
/// and apart (#255).
///
/// # Errors
///
/// What is wrong, for an `invalid` answer.
pub fn check_mentions(text: &str, mentions: &[OutgoingMention]) -> Result<(), &'static str> {
    let units: Vec<u16> = text.encode_utf16().collect();
    let mut end = 0u32;
    for mention in mentions {
        if mention.start < end {
            return Err("mentions must be in order and must not overlap");
        }
        let start = usize::try_from(mention.start).unwrap_or(usize::MAX);
        let stop = start.saturating_add(usize::try_from(mention.length).unwrap_or(usize::MAX));
        match units.get(start..stop) {
            Some(range) if !range.is_empty() && range.contains(&0xFFFC) => {}
            _ => return Err("each mention must cover a U+FFFC inside the text"),
        }
        end = mention.start.saturating_add(mention.length);
    }
    Ok(())
}

/// An @mention in a text we send (#255), as [`Command::SendText`](crate::Command::SendText)
/// takes it. The text holds one U+FFFC (`\u{FFFC}`) where each mention goes, as Signal
/// sends it; the range covers it, in UTF-16 code units like [`Mention`]'s.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutgoingMention {
    /// Where it starts in the text, in UTF-16 code units.
    pub start: u32,
    /// How long it is, in UTF-16 code units (1, for its U+FFFC).
    pub length: u32,
    /// Who: the id of their one-to-one chat, as [`Mention::recipient`] and
    /// `list_group_members` give it.
    pub recipient: ChatId,
}

/// Whether an attachment's bytes are on this device yet.
///
/// Signal keeps attachments on its CDN; a backend fetches them when asked
/// ([`Command::LoadAttachment`](crate::Command::LoadAttachment)) and keeps them encrypted.
/// Every change is pushed as [`Event::MessageUpdated`](crate::Event::MessageUpdated).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentState {
    /// Only its description is here: draw a placeholder from the size and blurhash.
    NotDownloaded,
    /// Being fetched.
    Downloading,
    /// On this device (encrypted): loading it is quick.
    Ready,
    /// The last fetch failed. Loading it again retries.
    Failed,
}

/// One attachment, described before its bytes arrive, so the timeline can lay it out at
/// once. The bytes come from [`Command::LoadAttachment`](crate::Command::LoadAttachment).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentSummary {
    /// The attachment, unique within its message.
    pub id: AttachmentId,
    /// Its MIME type as the sender gave it, such as `image/jpeg` or `audio/aac`.
    pub content_type: String,
    /// The size of the whole file, in bytes.
    pub size_bytes: u64,
    /// For images and videos: the size in pixels, if the sender gave it.
    pub width: Option<u32>,
    /// For images and videos: the size in pixels, if the sender gave it.
    pub height: Option<u32>,
    /// A [blurhash](https://blurha.sh) to draw while the image loads, if the sender gave
    /// one.
    pub blurhash: Option<String>,
    /// The file name, for files only. Never set for images, videos or voice notes: phones
    /// can put metadata in it, and the UI does not show it there.
    pub file_name: Option<String>,
    /// True for a voice note (recorded in the chat), not an audio file someone attached.
    pub voice_note: bool,
    /// True for a GIF: a short silent video (Signal sends GIFs as MP4) that plays muted
    /// and looped in the bubble.
    #[serde(default)]
    pub gif: bool,
    /// Whether the bytes are here yet.
    pub state: AttachmentState,
}

impl AttachmentSummary {
    /// True for an `image/*` attachment: the only kind with a
    /// [`AttachmentVariant::Thumbnail`] for now.
    #[must_use]
    pub fn is_image(&self) -> bool {
        self.content_type.starts_with("image/")
    }
}

/// Which bytes of an attachment [`Command::LoadAttachment`](crate::Command::LoadAttachment)
/// asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentVariant {
    /// A small image for the timeline: at most [`THUMBNAIL_MAX_PX`] on its longest side,
    /// PNG or JPEG. Images only.
    Thumbnail,
    /// The whole file as sent, up to [`ATTACHMENT_DATA_MAX_BYTES`].
    Full,
}

/// The chat-list preview of view-once media (#38), by its attachment's type; plain
/// "View-once media" once viewed (the attachment is gone).
#[must_use]
pub fn view_once_preview(content_type: Option<&str>) -> &'static str {
    match content_type {
        Some(kind) if kind.starts_with("image/") => "View-once photo",
        Some(kind) if kind.starts_with("video/") => "View-once video",
        _ => "View-once media",
    }
}

/// The MIME type to send a file under, from its name's extension; unknown ones are
/// `application/octet-stream`, which receivers show as a file.
#[must_use]
pub fn content_type_for(file_name: &str) -> &'static str {
    let extension = file_name
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .unwrap_or_default();
    match extension.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "heic" => "image/heic",
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "m4a" | "aac" => "audio/aac",
        "ogg" | "oga" | "opus" => "audio/ogg",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "pdf" => "application/pdf",
        "txt" | "md" => "text/plain",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}

/// The longest side of a [`AttachmentVariant::Thumbnail`], in pixels.
pub const THUMBNAIL_MAX_PX: u32 = 512;
/// The most bytes one answer to [`Command::LoadAttachment`](crate::Command::LoadAttachment)
/// carries (before base64). Anything larger answers
/// [`ErrorCode::TooLarge`](crate::ErrorCode::TooLarge): large videos and files get their
/// own design later.
pub const ATTACHMENT_DATA_MAX_BYTES: u64 = 16 * 1024 * 1024;

/// The largest video [`Command::OpenVideo`](crate::Command::OpenVideo) plays: above
/// Signal's 100 MiB attachment limit, so any video someone could send.
pub const VIDEO_MAX_BYTES: u64 = 128 * 1024 * 1024;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_types_come_from_the_extension_in_any_case() {
        assert_eq!(content_type_for("asado.JPG"), "image/jpeg");
        assert_eq!(content_type_for("notas.tar.gz"), "application/octet-stream");
        assert_eq!(content_type_for("README"), "application/octet-stream");
        assert_eq!(content_type_for("plano.pdf"), "application/pdf");
    }

    #[test]
    fn ids_accept_backend_shapes() {
        for ok in [
            "chat-1",
            "aci:1b3c5f2e-0a6d-4c55-9f0e-7d2a1c9b8e44",
            "group:dGVzdA==",
            "1700000000000",
        ] {
            assert!(ChatId::try_from(ok).is_ok(), "{ok:?}");
            assert!(MessageId::try_from(ok).is_ok(), "{ok:?}");
        }
    }

    #[test]
    fn ids_reject_phone_numbers_and_junk() {
        let long = "a".repeat(OPAQUE_ID_MAX_LEN + 1);
        for bad in ["", "+31612345678", "a b", "chat/1", "ñ", long.as_str()] {
            assert_eq!(ChatId::try_from(bad), Err(InvalidId), "{bad:?}");
        }
        assert!(serde_json::from_str::<ChatId>(r#""+316""#).is_err());
    }

    #[test]
    fn message_json_shape() {
        let msg = Message {
            id: MessageId::try_from("m1").unwrap(),
            chat: ChatId::try_from("chat-1").unwrap(),
            from_me: true,
            sender_name: None,
            text: "hola".into(),
            sent_at_ms: 1,
            status: Some(MessageStatus::Delivered),
            attachments: Vec::new(),
            extras: MessageExtras::default(),
        };
        let json = serde_json::to_value(&msg).unwrap();
        assert_eq!(json["status"], "delivered");
        assert!(json.get("attachments").is_none(), "left out when empty");
        for extra in [
            "kind",
            "reactions",
            "quote",
            "edited_at_ms",
            "deleted",
            "mentions",
        ] {
            assert!(json.get(extra).is_none(), "{extra} left out when empty");
        }
        assert_eq!(serde_json::from_value::<Message>(json).unwrap(), msg);
    }

    #[test]
    fn attachment_json_shape() {
        let msg = Message {
            id: MessageId::try_from("m1").unwrap(),
            chat: ChatId::try_from("chat-1").unwrap(),
            from_me: false,
            sender_name: Some("Ana".into()),
            text: String::new(),
            sent_at_ms: 1,
            status: None,
            attachments: vec![AttachmentSummary {
                id: AttachmentId::try_from("a0").unwrap(),
                content_type: "image/jpeg".into(),
                size_bytes: 1234,
                width: Some(4),
                height: Some(3),
                blurhash: Some("LEHV6nWB2yk8pyo0adR*.7kCMdnj".into()),
                file_name: None,
                voice_note: false,
                gif: false,
                state: AttachmentState::NotDownloaded,
            }],
            extras: MessageExtras::default(),
        };
        let json = serde_json::to_value(&msg).unwrap();
        assert_eq!(json["attachments"][0]["state"], "not_downloaded");
        assert_eq!(json["attachments"][0]["width"], 4);
        assert!(msg.attachments[0].is_image());
        assert_eq!(serde_json::from_value::<Message>(json).unwrap(), msg);
        let variant: AttachmentVariant = serde_json::from_str(r#""thumbnail""#).unwrap();
        assert_eq!(variant, AttachmentVariant::Thumbnail);
    }

    #[test]
    fn extras_sit_beside_the_other_fields_and_round_trip() {
        let msg = Message {
            id: MessageId::try_from("m2").unwrap(),
            chat: ChatId::try_from("chat-1").unwrap(),
            from_me: false,
            sender_name: Some("Ana".into()),
            text: "\u{FFFC} mirá esto".into(),
            sent_at_ms: 10,
            status: None,
            attachments: Vec::new(),
            extras: MessageExtras {
                kind: MessageKind::Text,
                reactions: vec![Reaction {
                    emoji: "❤️".into(),
                    from_me: true,
                    sender_name: None,
                    sent_at_ms: 12,
                }],
                quote: Some(Quote {
                    message: Some(MessageId::try_from("m1").unwrap()),
                    from_me: true,
                    sender_name: None,
                    text: "hola".into(),
                    has_attachments: false,
                }),
                edited_at_ms: Some(11),
                deleted: false,
                mentions: vec![Mention {
                    start: 0,
                    length: 1,
                    name: "Martín".into(),
                    is_me: false,
                    recipient: None,
                }],
                ..MessageExtras::default()
            },
        };
        let json = serde_json::to_value(&msg).unwrap();
        assert!(json.get("extras").is_none(), "flattened");
        assert!(json.get("kind").is_none(), "text is the default");
        assert_eq!(json["reactions"][0]["emoji"], "❤️");
        assert_eq!(json["quote"]["message"], "m1");
        assert_eq!(json["edited_at_ms"], 11);
        assert!(json.get("deleted").is_none());
        assert_eq!(json["mentions"][0]["name"], "Martín");
        assert_eq!(serde_json::from_value::<Message>(json).unwrap(), msg);

        let call: Message = serde_json::from_value(serde_json::json!({
            "id": "m3", "chat": "chat-1", "from_me": false, "sender_name": null,
            "text": "Missed voice call", "sent_at_ms": 1, "status": null,
            "kind": "call", "deleted": true,
        }))
        .unwrap();
        assert_eq!(call.extras.kind, MessageKind::Call);
        assert!(call.extras.deleted);
    }
}

#[cfg(test)]
mod timer_text_tests {
    use super::timer_change_text;

    #[test]
    fn timer_notices_read_in_their_largest_unit() {
        assert_eq!(
            timer_change_text(None, Some(7 * 24 * 3600)),
            "You set disappearing messages to 1 week"
        );
        assert_eq!(
            timer_change_text(Some("Ana"), Some(8 * 3600)),
            "Ana set disappearing messages to 8 hours"
        );
        assert_eq!(
            timer_change_text(None, Some(90)),
            "You set disappearing messages to 90 seconds"
        );
        assert_eq!(
            timer_change_text(Some("Ana"), None),
            "Ana turned off disappearing messages"
        );
    }
}

/// `text` with each mention's placeholder (U+FFFC, where Signal puts it) written as
/// "@Name", for places that show plain text: the chat list, a quote. A placeholder no
/// mention covers is dropped.
#[must_use]
pub fn with_mention_names(text: &str, mentions: &[Mention]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut at: u32 = 0;
    let mut skip_to: u32 = 0;
    for c in text.chars() {
        let here = at;
        let width = u32::try_from(c.len_utf16()).unwrap_or(1);
        at = at.saturating_add(width);
        if here < skip_to {
            continue;
        }
        if let Some(m) = mentions.iter().find(|m| m.start == here && m.length > 0) {
            out.push('@');
            out.push_str(&m.name);
            skip_to = here.saturating_add(m.length);
            continue;
        }
        if c != '\u{FFFC}' {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod mention_name_tests {
    use super::*;

    fn m(start: u32, length: u32, name: &str) -> Mention {
        Mention {
            start,
            length,
            name: name.to_owned(),
            is_me: false,
            recipient: None,
        }
    }

    #[test]
    fn placeholders_become_names_counted_in_utf16() {
        assert_eq!(
            with_mention_names("Che \u{FFFC} traé hielo", &[m(4, 1, "Beto")]),
            "Che @Beto traé hielo"
        );
        // An emoji is two UTF-16 units: the mention after it starts at 3.
        assert_eq!(
            with_mention_names("😬 \u{FFFC}!", &[m(3, 1, "Ana")]),
            "😬 @Ana!"
        );
        assert_eq!(with_mention_names("\u{FFFC} hola", &[]), " hola");
        assert_eq!(with_mention_names("sin marcas", &[]), "sin marcas");
    }
}
