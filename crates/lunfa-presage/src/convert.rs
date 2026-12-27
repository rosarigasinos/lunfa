//! presage's contents → Lunfa's chats and messages. Pure functions, so the mapping is
//! tested with hand-built contents and no network.
//!
//! Followed from faro's `crates/faro-presage/src/convert.rs` (rev 80662a2): which
//! contents carry a message, sync messages only from this account, and public group ids
//! derived from the master key, never the key itself.
//!
//! Chat ids (opaque to the UI, stable, never a phone number):
//!
//! | Chat | Id |
//! |---|---|
//! | Note to Self | `note-to-self` |
//! | A person, by ACI | `aci:<uuid>` |
//! | A person, by PNI | `pni:<uuid>` |
//! | A group | `group:<64 hex digits>`: the public group identifier |

use lunfa_core::{ChatId, ChatKind, MessageId, MessageKind, MessageStatus};
use presage::libsignal_service::content::{Content, ContentBody};
use presage::libsignal_service::protocol::{Aci, Pni, ServiceId};
use presage::libsignal_service::utils::parse_aci_with_fallback;
use presage::libsignal_service::zkgroup::GroupMasterKeyBytes;
use presage::libsignal_service::zkgroup::groups::{GroupMasterKey, GroupSecretParams};
use presage::proto::body_range::AssociatedValue;
use presage::proto::{AttachmentPointer, BodyRange, DataMessage, GroupContextV2, SyncMessage};
use presage::proto::{
    addressable_message, call_message, receipt_message, sync_message, typing_message,
};
use presage::store::Thread;

/// The id of Note to Self in every account.
pub(crate) const NOTE_TO_SELF: &str = "note-to-self";
/// The most characters of a message shown in the chat list.
pub(crate) const PREVIEW_MAX_CHARS: usize = 100;

/// Where a message belongs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Chat {
    /// This account's own Note to Self.
    NoteToSelf,
    /// A one-to-one chat with someone else.
    Direct(ServiceId),
    /// A group, by its master key (a secret: never put it in an id or a log).
    Group(GroupMasterKeyBytes),
}

impl Chat {
    /// The chat's Lunfa id. Every shape is ASCII letters, digits, '-' and ':', at most
    /// 70 characters, so `None` would be a bug; callers skip the message and log it.
    pub(crate) fn id(&self) -> Option<ChatId> {
        let text = match self {
            Self::NoteToSelf => NOTE_TO_SELF.to_owned(),
            Self::Direct(ServiceId::Aci(aci)) => {
                format!("aci:{}", uuid_of(aci.service_id_string()))
            }
            Self::Direct(ServiceId::Pni(pni)) => {
                format!("pni:{}", uuid_of(pni.service_id_string()))
            }
            Self::Group(key) => format!("group:{}", hex(&group_identifier(*key))),
        };
        ChatId::try_from(text).ok()
    }

    /// What kind of chat.
    /// The store thread holding this chat's messages. `me` is this account's ACI.
    pub(crate) fn thread(&self, me: Aci) -> Thread {
        match self {
            Self::NoteToSelf => Thread::Contact(me.into()),
            Self::Direct(person) => Thread::Contact(*person),
            Self::Group(key) => Thread::Group(*key),
        }
    }

    pub(crate) fn kind(&self) -> ChatKind {
        match self {
            Self::NoteToSelf => ChatKind::NoteToSelf,
            Self::Direct(_) => ChatKind::Direct,
            Self::Group(_) => ChatKind::Group,
        }
    }
}

/// `service_id_string` prefixes PNIs with `PNI:`; the id has its own prefix.
fn uuid_of(service_id_string: String) -> String {
    match service_id_string.strip_prefix("PNI:") {
        Some(uuid) => uuid.to_owned(),
        None => service_id_string,
    }
}

/// What a chat id says to send to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Target {
    /// Note to Self.
    NoteToSelf,
    /// A person.
    Direct(ServiceId),
    /// A group, by its public identifier; the master key must be looked up.
    Group([u8; 32]),
}

/// Reads a chat id made by [`Chat::id`]. Only the exact form [`Chat::id`] writes is
/// accepted (lower-case UUIDs and hex), so one chat never has two ids: the allow-list
/// compares ids as text.
pub(crate) fn parse_chat(id: &ChatId) -> Option<Target> {
    let text = id.as_str();
    let target = if text == NOTE_TO_SELF {
        Target::NoteToSelf
    } else if let Some(uuid) = text.strip_prefix("aci:") {
        Target::Direct(ServiceId::Aci(Aci::parse_from_service_id_string(uuid)?))
    } else if let Some(uuid) = text.strip_prefix("pni:") {
        Target::Direct(ServiceId::Pni(Pni::parse_from_service_id_string(
            &format!("PNI:{uuid}"),
        )?))
    } else {
        Target::Group(unhex32(text.strip_prefix("group:")?)?)
    };
    let canonical = match target {
        Target::NoteToSelf => NOTE_TO_SELF.to_owned(),
        Target::Direct(service_id) => Chat::Direct(service_id).id()?.to_string(),
        Target::Group(identifier) => format!("group:{}", hex(&identifier)),
    };
    (canonical == text).then_some(target)
}

/// A group's public identifier, derived from its master key as Signal does.
pub(crate) fn group_identifier(master_key: GroupMasterKeyBytes) -> [u8; 32] {
    GroupSecretParams::derive_from_master_key(GroupMasterKey::new(master_key))
        .get_group_identifier()
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut out, b| {
            let _ = write!(out, "{b:02x}");
            out
        })
}

fn unhex32(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 || !text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let mut out = [0_u8; 32];
    let (pairs, _) = text.as_bytes().as_chunks::<2>();
    for (byte, pair) in out.iter_mut().zip(pairs) {
        let pair = std::str::from_utf8(pair).ok()?;
        *byte = u8::from_str_radix(pair, 16).ok()?;
    }
    Some(out)
}

/// A text message found in a content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Text {
    /// Where it belongs.
    pub(crate) chat: Chat,
    /// Who wrote it.
    pub(crate) author: ServiceId,
    /// Whether we wrote it (on any of our devices).
    pub(crate) from_me: bool,
    /// The text.
    pub(crate) body: String,
    /// When the author sent it (ms since the epoch, their clock). This is the envelope's
    /// timestamp, which is also the key presage's store files the message under, so a
    /// message has the same id whether it arrives live or is read back from history.
    pub(crate) sent_at_ms: u64,
    /// What kind of message (#32). For a sticker `body` is its emoji; for a group change
    /// it is [`GROUP_UPDATED`].
    pub(crate) kind: MessageKind,
    /// The message it replies to.
    pub(crate) quote: Option<RawQuote>,
    /// The @mentions in `body`.
    pub(crate) mentions: Vec<RawMention>,
    /// Its attachments, in the sender's order (#166). View-once media keeps its one
    /// photo or video, or none when it's ours (we can't open our own, #38) or was opened
    /// on another device before it came: no attachment means opened.
    pub(crate) attachments: Vec<RawAttachment>,
    /// A disappearing message's timer, in seconds (#38).
    pub(crate) expire_timer_s: Option<u32>,
    /// For a group call's row, the call's era id. Everyone who joins a group call sends
    /// the group an update naming its era; only the first one seen makes a row
    /// ([`AppDb::claim_group_call`](lunfa_core::db::AppDb::claim_group_call)).
    pub(crate) group_call: Option<String>,
    /// View-once media (#38).
    pub(crate) view_once: bool,
}

/// An attachment as a message carries it: what the timeline shows, and where to fetch
/// it from.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct RawAttachment {
    /// Its MIME type as the sender gave it.
    pub(crate) content_type: String,
    /// Its size in bytes.
    pub(crate) size_bytes: u64,
    pub(crate) width: Option<u32>,
    pub(crate) height: Option<u32>,
    pub(crate) blurhash: Option<String>,
    /// For files only: phones can put metadata in media file names (#61).
    pub(crate) file_name: Option<String>,
    pub(crate) voice_note: bool,
    pub(crate) gif: bool,
    /// A [`crate::attachments::StoredPointer`], encoded. Holds the key.
    pub(crate) pointer: Vec<u8>,
}

impl std::fmt::Debug for RawAttachment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never the pointer: it holds the attachment's key.
        f.debug_struct("RawAttachment")
            .field("content_type", &self.content_type)
            .field("size_bytes", &self.size_bytes)
            .finish_non_exhaustive()
    }
}

/// What a message's attachment pointer gives the timeline; `None` for one Lunfa can't
/// fetch (no CDN location or no key).
pub(crate) fn raw_attachment(pointer: &AttachmentPointer) -> Option<RawAttachment> {
    /// `AttachmentPointer.Flags.VOICE_MESSAGE`.
    const VOICE_MESSAGE: u32 = 1;
    /// `AttachmentPointer.Flags.GIF`: Android sends a GIF as an MP4 with this flag.
    const GIF: u32 = 8;
    pointer.attachment_identifier.as_ref()?;
    pointer.key.as_ref().filter(|k| k.len() == 64)?;
    let content_type = pointer
        .content_type
        .clone()
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| "application/octet-stream".to_owned());
    let voice_note = pointer.flags() & VOICE_MESSAGE != 0;
    let is_media = voice_note
        || ["image/", "video/", "audio/"]
            .iter()
            .any(|p| content_type.starts_with(p));
    let stored = crate::attachments::StoredPointer {
        pointer: Some(pointer.clone()),
        ..crate::attachments::StoredPointer::default()
    };
    Some(RawAttachment {
        size_bytes: u64::from(pointer.size()),
        width: pointer.width.filter(|w| *w > 0),
        height: pointer.height.filter(|h| *h > 0),
        blurhash: pointer.blur_hash.clone().filter(|b| !b.is_empty()),
        file_name: if is_media {
            None
        } else {
            pointer.file_name.clone().filter(|n| !n.is_empty())
        },
        voice_note,
        gif: pointer.flags() & GIF != 0,
        content_type,
        pointer: stored.to_bytes(),
    })
}

/// What a group change says until group changes are decrypted (they need the group's
/// secret params and a server round trip).
pub(crate) const GROUP_UPDATED: &str = "The group was updated";

/// What a call says. Lunfa can't take calls: an incoming call's row says who called, and
/// changes to "Missed" or "Declined" once the caller or our phone says how it ended
/// ([`CallSignal`]). One answered on another device keeps "Incoming".
pub(crate) const INCOMING_VOICE_CALL: &str = "Incoming voice call";
/// See [`INCOMING_VOICE_CALL`].
pub(crate) const INCOMING_VIDEO_CALL: &str = "Incoming video call";
/// See [`INCOMING_VOICE_CALL`].
pub(crate) const OUTGOING_VOICE_CALL: &str = "Outgoing voice call";
/// See [`INCOMING_VOICE_CALL`].
pub(crate) const OUTGOING_VIDEO_CALL: &str = "Outgoing video call";
/// See [`INCOMING_VOICE_CALL`].
pub(crate) const MISSED_VOICE_CALL: &str = "Missed voice call";
/// See [`INCOMING_VOICE_CALL`].
pub(crate) const MISSED_VIDEO_CALL: &str = "Missed video call";
/// See [`INCOMING_VOICE_CALL`].
pub(crate) const DECLINED_VOICE_CALL: &str = "Declined voice call";
/// See [`INCOMING_VOICE_CALL`].
pub(crate) const DECLINED_VIDEO_CALL: &str = "Declined video call";
/// A group call we started, as Link & Sync history says (it names who started it).
pub(crate) const GROUP_CALL_WE_STARTED: &str = "You started a group call";
/// A group call whose first update we saw came from us: we joined it, here or on another
/// of our devices. Maybe we started it too, but someone else's update may not have reached
/// us (linked after it began, say), so the line says only what we know.
pub(crate) const GROUP_CALL_WE_JOINED: &str = "You joined a group call";
/// A group call that rang us and we missed (Link & Sync only: live, Lunfa can't tell).
pub(crate) const MISSED_GROUP_CALL: &str = "Missed group call";
/// A group call that rang us and we declined (Link & Sync only).
pub(crate) const DECLINED_GROUP_CALL: &str = "Declined group call";

/// The id our phone's call events give a group call: RingRTC's `RingId::from_era_id`
/// (ringrtc `src/rust/src/core/group_call.rs`), as Signal Desktop's `getCallIdFromEra`
/// uses it. Era ids are 16 hex digits; anything else is hashed.
pub(crate) fn group_call_id(era: &str) -> u64 {
    if era.len() == 16
        && let Ok(id) = u64::from_str_radix(era, 16)
    {
        // RingRTC keeps 0 for "no id" and uses -1 for it.
        return if id == 0 { u64::MAX } else { id };
    }
    use sha2::Digest as _;
    let hash: [u8; 32] = sha2::Sha256::digest(era.as_bytes()).into();
    let [a, b, c, d, e, f, g, h, ..] = hash;
    u64::from_le_bytes([a, b, c, d, e, f, g, h])
}

/// What our phone's call event says about a group call (#32): we declined its ring, or
/// deleted it from the call history, which takes its row out of the chat too (as
/// Signal-Desktop `ts/util/callDisposition.ts` `saveCallHistory` does). Group calls have
/// no other ending we can see (their end is read from the call server).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GroupCallSynced {
    /// The group's chat.
    pub(crate) chat: ChatId,
    /// The call, as [`group_call_id`] names it.
    pub(crate) call_id: u64,
    /// Deleted, not declined.
    pub(crate) deleted: bool,
}

/// What our phone did with a group call, from its call event.
pub(crate) fn group_call_synced(content: &Content, me: Aci) -> Option<GroupCallSynced> {
    use sync_message::call_event::{Direction, Event, Type};
    let ContentBody::SynchronizeMessage(sync) = &content.body else {
        return None;
    };
    if content.metadata.sender != ServiceId::Aci(me) {
        return None;
    }
    let Some(sync_message::Content::CallEvent(event)) = &sync.content else {
        return None;
    };
    if event.r#type() != Type::GroupCall {
        return None;
    }
    let deleted = match (event.direction(), event.event()) {
        (_, Event::Delete) => true,
        (Direction::Incoming, Event::NotAccepted) => false,
        _ => return None,
    };
    let group = event
        .conversation_id
        .as_deref()
        .filter(|id| id.len() == 32)?;
    Some(GroupCallSynced {
        chat: ChatId::try_from(format!("group:{}", hex(group))).ok()?,
        call_id: event.call_id?,
        deleted,
    })
}

/// The line for a group call someone else started (#32): "Ana started a group call", or
/// "Someone …" when their name isn't known. A centred line shows no author, so the name
/// is in the text, filled in where names are known ([`crate::history::line_text`]).
pub(crate) fn group_call_started(name: Option<&str>) -> String {
    format!("{} started a group call", name.unwrap_or("Someone"))
}

/// What a content says about a 1:1 call someone placed to us (#32): that it rings, or
/// how it ended. Signal names a call by its caller and a call id, which the offer, the
/// caller's hangup and our phone's call event all carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CallSignal {
    /// Who called.
    pub(crate) caller: ServiceId,
    /// The caller's id for the call.
    pub(crate) call_id: u64,
    /// What happened.
    pub(crate) what: CallNews,
}

/// See [`CallSignal`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CallNews {
    /// The offer, filed at `sent_at_ms` like the row it made.
    Ringing { video: bool, sent_at_ms: u64 },
    /// One of our devices answered it.
    Answered,
    /// One of our devices declined it.
    Declined,
    /// The caller hung up first, or another of our devices was busy or not allowed to
    /// ring.
    Missed,
}

impl CallNews {
    /// The row's new text for an incoming call that ended so, if it changes.
    pub(crate) fn text(self, video: bool) -> Option<&'static str> {
        Some(match (self, video) {
            (Self::Ringing { .. } | Self::Answered, _) => return None,
            (Self::Declined, false) => DECLINED_VOICE_CALL,
            (Self::Declined, true) => DECLINED_VIDEO_CALL,
            (Self::Missed, false) => MISSED_VOICE_CALL,
            (Self::Missed, true) => MISSED_VIDEO_CALL,
        })
    }
}

/// The call news in `content`: a caller's offer or hangup, or the call event our phone
/// syncs for an incoming 1:1 call. Group calls are not in the timeline yet. Like [`text`],
/// it drops sync messages that don't come from our own devices.
pub(crate) fn call_signal(content: &Content, me: Aci) -> Option<CallSignal> {
    use call_message::hangup::Type as Hangup;
    use sync_message::call_event::{Direction, Event, Type};
    let sender = content.metadata.sender;
    let me = ServiceId::Aci(me);
    match &content.body {
        ContentBody::CallMessage(call) if sender != me => {
            if let Some(offer) = &call.offer {
                return Some(CallSignal {
                    caller: sender,
                    call_id: offer.id?,
                    what: CallNews::Ringing {
                        video: offer.r#type() == call_message::offer::Type::OfferVideoCall,
                        sent_at_ms: store_time(content)?,
                    },
                });
            }
            let hangup = call.hangup.as_ref()?;
            let what = match hangup.r#type() {
                Hangup::HangupAccepted => CallNews::Answered,
                Hangup::HangupDeclined => CallNews::Declined,
                Hangup::HangupNormal | Hangup::HangupBusy | Hangup::HangupNeedPermission => {
                    CallNews::Missed
                }
            };
            Some(CallSignal {
                caller: sender,
                call_id: hangup.id?,
                what,
            })
        }
        ContentBody::SynchronizeMessage(sync) if sender == me => {
            let Some(sync_message::Content::CallEvent(event)) = &sync.content else {
                return None;
            };
            if event.direction() != Direction::Incoming
                || !matches!(event.r#type(), Type::AudioCall | Type::VideoCall)
            {
                return None;
            }
            let what = match event.event() {
                Event::Accepted => CallNews::Answered,
                Event::NotAccepted => CallNews::Declined,
                Event::UnknownEvent | Event::Delete | Event::Observed => return None,
            };
            let caller =
                ServiceId::parse_from_service_id_binary(event.conversation_id.as_deref()?)?;
            (caller != me).then_some(CallSignal {
                caller,
                call_id: event.call_id?,
                what,
            })
        }
        _ => None,
    }
}

/// A reply's quote, as the reply carries it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RawQuote {
    /// The quoted message's sent time: with `author`, its id.
    pub(crate) sent_at_ms: u64,
    /// Who wrote it, if the quote says.
    pub(crate) author: Option<Aci>,
    /// Whether we wrote it.
    pub(crate) from_me: bool,
    /// Its text as quoted.
    pub(crate) text: String,
    /// Whether it had attachments.
    pub(crate) has_attachments: bool,
}

/// An @mention, by UTF-16 range (as Signal sends it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RawMention {
    pub(crate) start: u32,
    pub(crate) length: u32,
    pub(crate) who: Aci,
    /// Whether it mentions us.
    pub(crate) is_me: bool,
}

impl Text {
    /// The message's Lunfa id: Signal names a message by its author and sent time.
    pub(crate) fn id(&self) -> Option<MessageId> {
        message_id(self.sent_at_ms, &self.author)
    }
}

/// A message id from its author and sent time: digits, ':' and a service id string (a
/// UUID, maybe after "PNI:"), so `None` would be a bug.
pub(crate) fn message_id(sent_at_ms: u64, author: &ServiceId) -> Option<MessageId> {
    MessageId::try_from(format!("{sent_at_ms}:{}", author.service_id_string())).ok()
}

/// The sent time in a message id made by [`message_id`].
pub(crate) fn message_time(id: &MessageId) -> Option<u64> {
    let (time, _author) = id.as_str().split_once(':')?;
    if time.is_empty() || !time.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    time.parse().ok()
}

/// The author in a message id made by [`message_id`].
pub(crate) fn message_author(id: &MessageId) -> Option<ServiceId> {
    let (_time, author) = id.as_str().split_once(':')?;
    ServiceId::parse_from_service_id_string(author)
}

/// The key presage's store files a content under: its envelope timestamp, in ms.
pub(crate) fn store_time(content: &Content) -> Option<u64> {
    u64::try_from(content.metadata.client_timestamp.timestamp_millis()).ok()
}

/// The chat a presage thread is. `me` is this account's ACI: the thread with ourselves
/// is Note to Self.
pub(crate) fn chat_of_thread(thread: &Thread, me: Aci) -> Chat {
    match thread {
        Thread::Contact(person) if *person == ServiceId::Aci(me) => Chat::NoteToSelf,
        Thread::Contact(person) => Chat::Direct(*person),
        Thread::Group(key) => Chat::Group(*key),
    }
}

/// The presage thread for a chat id, or `None` if there is none. A group is found among
/// `group_keys` (the master keys this account knows) by its public identifier.
pub(crate) fn thread_of(
    target: Target,
    me: Aci,
    group_keys: impl IntoIterator<Item = GroupMasterKeyBytes>,
) -> Option<Thread> {
    match target {
        Target::NoteToSelf => Some(Thread::Contact(me.into())),
        Target::Direct(person) => Some(Thread::Contact(person)),
        Target::Group(identifier) => group_keys
            .into_iter()
            .find(|key| group_identifier(*key) == identifier)
            .map(Thread::Group),
    }
}

/// The text message in `content`, if it holds one. `me` is this account's ACI.
///
/// It reads both what arrives and what presage's store keeps. The store keeps a text this
/// device sent as a plain data message from us, addressed to `metadata.destination`.
///
/// Texts, stickers, story replies and group changes are messages, with their quotes and
/// mentions; a story reply quotes the story, and a reaction to a story is a story reply
/// whose body is the emoji. So are calls: a 1:1 offer someone sends us, the call event our
/// other device syncs for a 1:1 call it placed, and each group call update (one row per
/// call: see [`Text::group_call`]). Reactions, deletions, edits, receipts, typing and
/// stories themselves give `None`: the first three change another message (see
/// [`change`]). A message with only attachments is a text with an empty body.
/// `DataMessage.Flags.EXPIRATION_TIMER_UPDATE`: the message sets the chat's timer.
pub(crate) const EXPIRATION_TIMER_UPDATE: u32 = 2;

pub(crate) fn text(content: &Content, me: Aci) -> Option<Text> {
    let sender = content.metadata.sender;
    let me = ServiceId::Aci(me);
    let sent_at_ms = store_time(content)?;
    match &content.body {
        ContentBody::DataMessage(data) => {
            let to = content.metadata.destination;
            let direct = match sender == me {
                false => Chat::Direct(sender),
                true if to == me => Chat::NoteToSelf,
                true => Chat::Direct(to),
            };
            from_data(data, direct, sender, me, sent_at_ms)
        }
        // Sync messages come only from this account's own devices; one from anyone else
        // is forged (faro's convert.rs notes GHSA-wjhx-4prr-c426), so it is dropped.
        ContentBody::SynchronizeMessage(sync) if sender == me => match &sync.content {
            Some(sync_message::Content::Sent(sent)) => {
                let data = sent.message.as_ref()?;
                let direct = match sent.parse_destination_service_id() {
                    None => Chat::NoteToSelf,
                    Some(to) if to == me => Chat::NoteToSelf,
                    Some(to) => Chat::Direct(to),
                };
                from_data(data, direct, me, me, sent_at_ms)
            }
            Some(sync_message::Content::CallEvent(event)) => outgoing_call(event, me, sent_at_ms),
            _ => None,
        },
        ContentBody::CallMessage(call) if sender != me => {
            let offer = call.offer.as_ref()?;
            let video = offer.r#type() == call_message::offer::Type::OfferVideoCall;
            Some(call_row(
                Chat::Direct(sender),
                sender,
                me,
                sent_at_ms,
                video,
            ))
        }
        _ => None,
    }
}

/// A call we made on another of our devices, from the call event it syncs (#32). Only
/// 1:1 voice and video calls we placed make a row: an incoming call already made one from
/// its offer, and a group call's row comes from the update our device sent the group. Like every message, it is filed
/// at its envelope's time, so history pages by the same key.
fn outgoing_call(event: &sync_message::CallEvent, me: ServiceId, sent_at_ms: u64) -> Option<Text> {
    use sync_message::call_event::{Direction, Event, Type};
    if event.direction() != Direction::Outgoing || event.event() == Event::Delete {
        return None;
    }
    let video = match event.r#type() {
        Type::AudioCall => false,
        Type::VideoCall => true,
        Type::UnknownType | Type::GroupCall | Type::AdHocCall => return None,
    };
    let peer = ServiceId::parse_from_service_id_binary(event.conversation_id.as_deref()?)?;
    if peer == me {
        return None;
    }
    Some(call_row(Chat::Direct(peer), me, me, sent_at_ms, video))
}

/// A call's row: a centred line saying who called and how.
fn call_row(chat: Chat, author: ServiceId, me: ServiceId, sent_at_ms: u64, video: bool) -> Text {
    let from_me = author == me;
    let body = match (from_me, video) {
        (false, false) => INCOMING_VOICE_CALL,
        (false, true) => INCOMING_VIDEO_CALL,
        (true, false) => OUTGOING_VOICE_CALL,
        (true, true) => OUTGOING_VIDEO_CALL,
    };
    Text {
        chat,
        author,
        from_me,
        body: body.to_owned(),
        sent_at_ms,
        kind: MessageKind::Call,
        quote: None,
        mentions: Vec::new(),
        attachments: Vec::new(),
        expire_timer_s: None,
        group_call: None,
        view_once: false,
    }
}

fn from_data(
    data: &DataMessage,
    direct: Chat,
    author: ServiceId,
    me: ServiceId,
    sent_at_ms: u64,
) -> Option<Text> {
    if data.delete.is_some() {
        return None;
    }
    let chat = master_key(data.group_v2.as_ref()).map_or(direct, Chat::Group);
    // A reaction to a story is a reply to it: stories are not in the timeline, so it has
    // no message to sit on (Signal shows it the same way). Taking one back changes nothing.
    let story_reaction = match (&data.reaction, &data.story_context) {
        (None, _) => None,
        (Some(reaction), Some(_)) if !reaction.remove() => {
            Some(reaction.emoji.clone().filter(|e| !e.is_empty())?)
        }
        (Some(_), _) => return None,
    };
    if data.group_call_update.is_some() {
        return group_call(data, chat, author, me, sent_at_ms);
    }
    let body = story_reaction
        .as_deref()
        .or(data.body.as_deref())
        .filter(|body| !body.is_empty());
    let group_change = data
        .group_v2
        .as_ref()
        .is_some_and(|group| group.group_change.as_ref().is_some_and(|c| !c.is_empty()));
    let attachments: Vec<RawAttachment> =
        data.attachments.iter().filter_map(raw_attachment).collect();
    let timer_change = data.flags() & EXPIRATION_TIMER_UPDATE != 0;
    let (kind, body) = if timer_change {
        // A group's timer changes with the group (a group change); only 1:1 here (#38).
        if data.group_v2.is_some() {
            return None;
        }
        let timer = data.expire_timer.filter(|t| *t > 0);
        (
            MessageKind::TimerChange,
            lunfa_core::chat::timer_summary(timer),
        )
    } else if let Some(sticker) = &data.sticker {
        (
            MessageKind::Sticker,
            sticker.emoji.clone().unwrap_or_default(),
        )
    } else if let Some(body) = body {
        let kind = match data.story_context {
            Some(_) => MessageKind::StoryReply,
            None => MessageKind::Text,
        };
        (kind, body.to_owned())
    } else if group_change {
        (MessageKind::GroupUpdate, GROUP_UPDATED.to_owned())
    } else if !attachments.is_empty() {
        // A photo or file with no caption.
        let kind = match data.story_context {
            Some(_) => MessageKind::StoryReply,
            None => MessageKind::Text,
        };
        (kind, String::new())
    } else {
        return None;
    };
    // View-once media (#38): its one photo or video, opened once. Ours can't be opened.
    let view_once = data.is_view_once() && kind == MessageKind::Text;
    let attachments = match kind {
        MessageKind::Text if view_once && author == me => Vec::new(),
        MessageKind::Text if view_once => attachments.into_iter().take(1).collect(),
        MessageKind::Text | MessageKind::StoryReply => attachments,
        // Its image, fetched and shown as a photo is (#32).
        MessageKind::Sticker => data
            .sticker
            .as_ref()
            .and_then(|sticker| sticker.data.as_ref())
            .and_then(raw_attachment)
            .into_iter()
            .collect(),
        _ => Vec::new(),
    };
    let quote = match &data.story_context {
        // A story reply quotes the story, which Lunfa doesn't keep: who posted it, and
        // when.
        Some(story) => story.sent_timestamp.map(|sent_at_ms| {
            let author = story.parse_author_aci();
            RawQuote {
                sent_at_ms,
                author,
                from_me: author.is_some_and(|a| ServiceId::Aci(a) == me),
                text: String::new(),
                has_attachments: false,
            }
        }),
        None => data.quote.as_ref().and_then(|quote| {
            let author = quote.parse_author_aci();
            Some(RawQuote {
                sent_at_ms: quote.id?,
                author,
                from_me: author.is_some_and(|a| ServiceId::Aci(a) == me),
                text: quote.text.clone().unwrap_or_default(),
                has_attachments: !quote.attachments.is_empty(),
            })
        }),
    };
    let mentions = match kind {
        MessageKind::Text | MessageKind::StoryReply => mentions(&data.body_ranges, me),
        _ => Vec::new(),
    };
    Some(Text {
        chat,
        author,
        from_me: author == me,
        body,
        sent_at_ms,
        kind,
        quote,
        mentions,
        attachments,
        // Group-change notices carry the group's timer too, but Signal keeps them. A
        // timer notice's is the new timer.
        expire_timer_s: data
            .expire_timer
            .filter(|t| *t > 0 && kind != MessageKind::GroupUpdate && kind != MessageKind::Call),
        group_call: None,
        view_once,
    })
}

/// A group call's row (#32), from the update someone who joined it sent the group. Every
/// joiner sends one, so all of them carry the call's era: the first one seen keeps the
/// row, and its sender is who started the call. One with no era, or outside a group, is
/// dropped.
fn group_call(
    data: &DataMessage,
    chat: Chat,
    author: ServiceId,
    me: ServiceId,
    sent_at_ms: u64,
) -> Option<Text> {
    if !matches!(chat, Chat::Group(_)) {
        return None;
    }
    let era = data
        .group_call_update
        .as_ref()?
        .era_id
        .clone()
        .filter(|era| !era.is_empty())?;
    let from_me = author == me;
    Some(Text {
        chat,
        author,
        from_me,
        body: match from_me {
            true => GROUP_CALL_WE_JOINED.to_owned(),
            false => group_call_started(None),
        },
        sent_at_ms,
        kind: MessageKind::Call,
        quote: None,
        mentions: Vec::new(),
        attachments: Vec::new(),
        expire_timer_s: None,
        group_call: Some(era),
        view_once: false,
    })
}

/// The mentions among a message's body ranges (the rest are styles), in order.
fn mentions(ranges: &[BodyRange], me: ServiceId) -> Vec<RawMention> {
    let mut found: Vec<RawMention> = ranges
        .iter()
        .filter_map(|range| {
            let who = match range.associated_value.as_ref()? {
                AssociatedValue::MentionAci(text) => parse_aci_with_fallback(None, Some(text)),
                AssociatedValue::MentionAciBinary(bytes) => {
                    parse_aci_with_fallback(Some(bytes), None)
                }
                AssociatedValue::Style(_) => None,
            }?;
            Some(RawMention {
                start: range.start?,
                length: range.length?,
                who,
                is_me: ServiceId::Aci(who) == me,
            })
        })
        .collect();
    found.sort_by_key(|mention| mention.start);
    found
}

/// Someone's typing indicator: in which chat, who, and whether they started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Typing {
    pub(crate) chat: ChatId,
    pub(crate) person: ServiceId,
    pub(crate) started: bool,
}

/// The typing indicator in `content`, if it holds one from someone else. In a group,
/// Signal names the group by its identifier: the same one the group's chat id holds.
pub(crate) fn typing(content: &Content, me: Aci) -> Option<Typing> {
    let ContentBody::TypingMessage(typing) = &content.body else {
        return None;
    };
    let person = content.metadata.sender;
    if person == ServiceId::Aci(me) {
        return None;
    }
    let chat = match &typing.group_id {
        Some(group) => ChatId::try_from(format!("group:{}", hex(group))).ok()?,
        None => Chat::Direct(person).id()?,
    };
    Some(Typing {
        chat,
        person,
        started: typing.action() == typing_message::Action::Started,
    })
}

/// What a receipt says about our messages: delivered or read (a "viewed" receipt, for a
/// voice note say, counts as read), who sent it (their direct chat), and which messages,
/// by Lunfa id. Signal names them by their sent time only, so the mirror applies it only
/// to messages in the sender's chat: a receipt from Bob never ticks a message to Ana.
pub(crate) fn receipt(
    content: &Content,
    me: Aci,
) -> Option<(MessageStatus, ChatId, Vec<MessageId>)> {
    let ContentBody::ReceiptMessage(receipt) = &content.body else {
        return None;
    };
    let status = match receipt.r#type() {
        receipt_message::Type::Delivery => MessageStatus::Delivered,
        receipt_message::Type::Read | receipt_message::Type::Viewed => MessageStatus::Read,
    };
    let from = Chat::Direct(content.metadata.sender).id()?;
    let ids = receipt
        .timestamp
        .iter()
        .filter_map(|&sent_at_ms| message_id(sent_at_ms, &me.into()))
        .collect();
    Some((status, from, ids))
}

/// A whole chat another of our devices deleted for us (a `DeleteForMe` sync's
/// conversation delete). It names the chat's newest messages as that device saw them:
/// everything up to the newest of those we have goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ChatDeletedForMe {
    pub(crate) chat: ChatId,
    /// The newest messages it named, by Lunfa id.
    pub(crate) newest: Vec<MessageId>,
    /// The whole chat goes, not only its messages.
    pub(crate) full: bool,
}

/// The whole chats another of our devices deleted for us. Only our own devices may send
/// them; chats named by phone number are skipped.
pub(crate) fn chats_deleted_for_me(content: &Content, me: Aci) -> Vec<ChatDeletedForMe> {
    use presage::proto::conversation_identifier::Identifier;
    let ContentBody::SynchronizeMessage(SyncMessage {
        content: Some(sync_message::Content::DeleteForMe(delete)),
        ..
    }) = &content.body
    else {
        return Vec::new();
    };
    if content.metadata.sender != ServiceId::Aci(me) {
        return Vec::new();
    }
    delete
        .conversation_deletes
        .iter()
        .filter_map(|c| {
            let chat = match c.conversation.as_ref()?.identifier.as_ref()? {
                Identifier::ThreadServiceId(text) => {
                    direct(ServiceId::parse_from_service_id_string(text)?, me)
                }
                Identifier::ThreadServiceIdBinary(bytes) => {
                    direct(ServiceId::parse_from_service_id_binary(bytes)?, me)
                }
                Identifier::ThreadGroupId(id) => {
                    ChatId::try_from(format!("group:{}", hex(id))).ok()
                }
                Identifier::ThreadE164(_) => None,
            }?;
            let newest = c
                .most_recent_messages
                .iter()
                .chain(&c.most_recent_non_expiring_messages)
                .filter_map(addressed)
                .collect();
            Some(ChatDeletedForMe {
                chat,
                newest,
                full: c.is_full_delete.unwrap_or(false),
            })
        })
        .collect()
}

/// A person's chat id, Note to Self for ourselves.
fn direct(person: ServiceId, me: Aci) -> Option<ChatId> {
    if person == ServiceId::Aci(me) {
        Chat::NoteToSelf.id()
    } else {
        Chat::Direct(person).id()
    }
}

/// The Lunfa id of a message named by author and sent time; `None` for phone numbers.
fn addressed(m: &presage::proto::AddressableMessage) -> Option<MessageId> {
    let author = match m.author.as_ref()? {
        addressable_message::Author::AuthorServiceId(text) => {
            ServiceId::parse_from_service_id_string(text)
        }
        addressable_message::Author::AuthorServiceIdBinary(bytes) => {
            ServiceId::parse_from_service_id_binary(bytes)
        }
        addressable_message::Author::AuthorE164(_) => None,
    }?;
    message_id(m.sent_timestamp?, &author)
}

/// The messages another of our devices deleted for us only (Signal's `DeleteForMe`
/// sync), by Lunfa id. Whole chats are [`chats_deleted_for_me`]; attachment deletes are
/// not read yet. Only our own devices may send it: anything else is dropped.
pub(crate) fn deleted_for_me(content: &Content, me: Aci) -> Vec<MessageId> {
    let ContentBody::SynchronizeMessage(SyncMessage {
        content: Some(sync_message::Content::DeleteForMe(delete)),
        ..
    }) = &content.body
    else {
        return Vec::new();
    };
    if content.metadata.sender != ServiceId::Aci(me) {
        return Vec::new();
    }
    delete
        .message_deletes
        .iter()
        .flat_map(|deletes| &deletes.messages)
        .filter_map(addressed)
        .collect()
}

/// A change to a message already sent: a reaction, an edit or a delete for everyone
/// (#32). The target is named by its author and sent time, as Signal names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Changed {
    /// Someone reacted, or took their reaction back (`emoji` is `None`).
    Reaction {
        chat: Chat,
        target_author: ServiceId,
        target_sent_at_ms: u64,
        author: ServiceId,
        emoji: Option<String>,
        sent_at_ms: u64,
    },
    /// The author edited their message: `text` is the new version (body, mentions).
    Edit { target_sent_at_ms: u64, text: Text },
    /// The author deleted their message for everyone.
    Delete {
        chat: Chat,
        target_sent_at_ms: u64,
        author: ServiceId,
        sent_at_ms: u64,
    },
}

impl Changed {
    /// The Lunfa id of the message this changes.
    pub(crate) fn target(&self) -> Option<MessageId> {
        match self {
            Self::Reaction {
                target_author,
                target_sent_at_ms,
                ..
            } => message_id(*target_sent_at_ms, target_author),
            Self::Edit {
                target_sent_at_ms,
                text,
            } => message_id(*target_sent_at_ms, &text.author),
            Self::Delete {
                target_sent_at_ms,
                author,
                ..
            } => message_id(*target_sent_at_ms, author),
        }
    }
}

/// The change in `content`, if it holds a reaction, an edit or a delete. Like [`text`],
/// it reads what arrives and our own devices' sent syncs, and drops forged syncs.
pub(crate) fn change(content: &Content, me: Aci) -> Option<Changed> {
    let sender = content.metadata.sender;
    let me = ServiceId::Aci(me);
    let sent_at_ms = store_time(content)?;
    let to = content.metadata.destination;
    let direct_from = |author: ServiceId, to: ServiceId| match author == me {
        false => Chat::Direct(author),
        true if to == me => Chat::NoteToSelf,
        true => Chat::Direct(to),
    };
    match &content.body {
        ContentBody::DataMessage(data) => {
            data_change(data, direct_from(sender, to), sender, sent_at_ms)
        }
        ContentBody::EditMessage(edit) => {
            let data = edit.data_message.as_ref()?;
            let direct = direct_from(sender, to);
            let text = from_data(data, direct, sender, me, sent_at_ms)?;
            Some(Changed::Edit {
                target_sent_at_ms: edit.target_sent_timestamp?,
                text,
            })
        }
        ContentBody::SynchronizeMessage(sync) if sender == me => {
            let Some(sync_message::Content::Sent(sent)) = &sync.content else {
                return None;
            };
            let direct = match sent.parse_destination_service_id() {
                None => Chat::NoteToSelf,
                Some(to) if to == me => Chat::NoteToSelf,
                Some(to) => Chat::Direct(to),
            };
            if let Some(edit) = &sent.edit_message {
                let data = edit.data_message.as_ref()?;
                let text = from_data(data, direct, me, me, sent_at_ms)?;
                return Some(Changed::Edit {
                    target_sent_at_ms: edit.target_sent_timestamp?,
                    text,
                });
            }
            data_change(sent.message.as_ref()?, direct, me, sent_at_ms)
        }
        _ => None,
    }
}

fn data_change(
    data: &DataMessage,
    direct: Chat,
    author: ServiceId,
    sent_at_ms: u64,
) -> Option<Changed> {
    let chat = master_key(data.group_v2.as_ref()).map_or(direct, Chat::Group);
    if let Some(reaction) = &data.reaction {
        // A reaction to a story is a message of its own ([`from_data`]).
        if data.story_context.is_some() {
            return None;
        }
        let removed = reaction.remove.unwrap_or(false);
        return Some(Changed::Reaction {
            chat,
            target_author: ServiceId::Aci(reaction.parse_target_author_aci()?),
            target_sent_at_ms: reaction.target_sent_timestamp?,
            author,
            emoji: match removed {
                true => None,
                false => Some(reaction.emoji.clone().filter(|e| !e.is_empty())?),
            },
            sent_at_ms,
        });
    }
    let delete = data.delete.as_ref()?;
    Some(Changed::Delete {
        chat,
        target_sent_at_ms: delete.target_sent_timestamp?,
        author,
        sent_at_ms,
    })
}

/// The group a message changes, if it does: one carrying a group change, or setting a
/// group's timer. From anyone in the group, or our own devices' sent copies (#38).
pub(crate) fn changed_group(content: &Content, me: Aci) -> Option<GroupMasterKeyBytes> {
    let data = match &content.body {
        ContentBody::DataMessage(data) => data,
        ContentBody::SynchronizeMessage(sync) if content.metadata.sender == ServiceId::Aci(me) => {
            match &sync.content {
                Some(sync_message::Content::Sent(sent)) => sent.message.as_ref()?,
                _ => return None,
            }
        }
        _ => return None,
    };
    let group = data.group_v2.as_ref()?;
    let changes = group.group_change.as_ref().is_some_and(|c| !c.is_empty())
        || data.flags() & EXPIRATION_TIMER_UPDATE != 0;
    changes.then(|| master_key(Some(group))).flatten()
}

fn master_key(group: Option<&GroupContextV2>) -> Option<GroupMasterKeyBytes> {
    group?.master_key.as_deref()?.try_into().ok()
}

/// The text shortened to one line for the chat list.
pub(crate) fn preview(text: &str) -> String {
    let line: String = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(PREVIEW_MAX_CHARS + 1)
        .collect();
    if line.chars().count() > PREVIEW_MAX_CHARS {
        let mut short: String = line.chars().take(PREVIEW_MAX_CHARS - 1).collect();
        short.push('…');
        short
    } else {
        line
    }
}

/// A contact's name as Lunfa may show it: `None` if it is empty or looks like a phone
/// number (some address books store the number as the name).
pub(crate) fn display_name(name: &str) -> Option<String> {
    let name = name.trim();
    let digits = name.chars().filter(char::is_ascii_digit).count();
    let phone_like = name
        .chars()
        .all(|c| c.is_ascii_digit() || matches!(c, '+' | ' ' | '-' | '(' | ')' | '.'))
        && digits >= 5;
    (!name.is_empty() && !phone_like).then(|| name.to_owned())
}

#[cfg(test)]
pub(crate) mod tests {
    use presage::libsignal_service::content::Metadata;
    use presage::libsignal_service::protocol::DeviceId;
    use presage::proto::SyncMessage;
    use presage::proto::data_message::Reaction;

    use prost::Message as _;

    use super::*;

    #[test]
    fn a_gif_is_told_apart_from_a_video() {
        let pointer = |flags| AttachmentPointer {
            content_type: Some("video/mp4".into()),
            key: Some(vec![1; 64]),
            attachment_identifier: Some(
                presage::proto::attachment_pointer::AttachmentIdentifier::CdnKey("k".into()),
            ),
            size: Some(174_000),
            flags: Some(flags),
            ..AttachmentPointer::default()
        };
        let gif = raw_attachment(&pointer(8)).unwrap();
        assert!(gif.gif && !gif.voice_note);
        let video = raw_attachment(&pointer(0)).unwrap();
        assert!(!video.gif);
        assert!(
            crate::history::summaries(&[gif])[0].gif,
            "and the timeline row says so"
        );
    }

    pub(crate) const ME: &str = "1b3c5f2e-0a6d-4c55-9f0e-7d2a1c9b8e44";
    pub(crate) const THEM: &str = "6f0c4b2e-8d1a-4c3b-9e5f-0a1b2c3d4e5f";

    pub(crate) fn aci(uuid: &str) -> Aci {
        Aci::parse_from_service_id_string(uuid).unwrap()
    }

    /// A content as the envelope brings it: its timestamp is the message's (as Signal's
    /// clients send them).
    pub(crate) fn content(sender: Aci, body: ContentBody) -> Content {
        content_to(sender, aci(ME), body)
    }

    pub(crate) fn content_to(sender: Aci, to: Aci, body: ContentBody) -> Content {
        let ms = match &body {
            ContentBody::DataMessage(d) => d.timestamp,
            ContentBody::EditMessage(e) => e.data_message.as_ref().and_then(|d| d.timestamp),
            ContentBody::SynchronizeMessage(SyncMessage {
                content: Some(sync_message::Content::Sent(sent)),
                ..
            }) => sent.timestamp,
            _ => None,
        }
        .unwrap_or(0);
        // From SystemTime, so the tests need no direct chrono dependency (unmaintained,
        // RUSTSEC-2026-0543).
        let at = (std::time::UNIX_EPOCH + std::time::Duration::from_millis(ms)).into();
        Content {
            metadata: Metadata {
                sender: sender.into(),
                destination: to.into(),
                sender_device: DeviceId::new(1).unwrap(),
                pni_verified: None,
                client_timestamp: at,
                server_timestamp: at,
                needs_receipt: false,
                unidentified_sender: false,
                was_plaintext: false,
                server_guid: None,
            },
            body,
        }
    }

    pub(crate) fn data(body: &str, timestamp: u64) -> DataMessage {
        DataMessage {
            body: Some(body.to_owned()),
            timestamp: Some(timestamp),
            ..Default::default()
        }
    }

    pub(crate) fn sent_sync(to: Option<Aci>, message: DataMessage) -> ContentBody {
        ContentBody::SynchronizeMessage(SyncMessage {
            content: Some(sync_message::Content::Sent(sync_message::Sent {
                destination_service_id: to.map(|a| a.service_id_string()),
                timestamp: message.timestamp,
                message: Some(message),
                ..Default::default()
            })),
            ..Default::default()
        })
    }

    #[test]
    fn an_incoming_text_belongs_to_the_senders_chat() {
        let c = content(aci(THEM), ContentBody::DataMessage(data("hola", 5)));
        let text = text(&c, aci(ME)).unwrap();
        assert_eq!(text.chat, Chat::Direct(aci(THEM).into()));
        assert!(!text.from_me);
        assert_eq!(text.body, "hola");
        assert_eq!(text.sent_at_ms, 5);
        assert_eq!(text.chat.id().unwrap().as_str(), format!("aci:{THEM}"));
        assert_eq!(text.id().unwrap().as_str(), format!("5:{THEM}"));
    }

    #[test]
    fn group_changes_and_group_timers_name_their_group() {
        let in_group = |data: &mut DataMessage, change: Option<Vec<u8>>| {
            data.group_v2 = Some(GroupContextV2 {
                master_key: Some(vec![7; 32]),
                revision: Some(2),
                group_change: change,
            });
        };
        let mut change = data("", 7);
        in_group(&mut change, Some(vec![1, 2, 3]));
        let c = content(aci(THEM), ContentBody::DataMessage(change));
        assert_eq!(changed_group(&c, aci(ME)), Some([7; 32]));
        let mut timer = data("", 8);
        timer.flags = Some(EXPIRATION_TIMER_UPDATE);
        timer.expire_timer = Some(60);
        in_group(&mut timer, None);
        let c = content(aci(THEM), ContentBody::DataMessage(timer));
        assert_eq!(changed_group(&c, aci(ME)), Some([7; 32]));
        // A plain group message, or a 1:1 timer, changes no group.
        let mut plain = data("hola", 9);
        in_group(&mut plain, None);
        let c = content(aci(THEM), ContentBody::DataMessage(plain));
        assert_eq!(changed_group(&c, aci(ME)), None);
        let mut direct = data("", 10);
        direct.flags = Some(EXPIRATION_TIMER_UPDATE);
        let c = content(aci(THEM), ContentBody::DataMessage(direct));
        assert_eq!(changed_group(&c, aci(ME)), None);
    }

    #[test]
    fn a_disappearing_text_carries_its_timer() {
        let mut d = data("se borra", 5);
        d.expire_timer = Some(3600);
        let c = content(aci(THEM), ContentBody::DataMessage(d.clone()));
        assert_eq!(text(&c, aci(ME)).unwrap().expire_timer_s, Some(3600));
        // Zero means the chat's timer is off.
        d.expire_timer = Some(0);
        let c = content(aci(THEM), ContentBody::DataMessage(d));
        assert_eq!(text(&c, aci(ME)).unwrap().expire_timer_s, None);
        let plain = content(aci(THEM), ContentBody::DataMessage(data("hola", 6)));
        assert_eq!(text(&plain, aci(ME)).unwrap().expire_timer_s, None);
        // A group change carries the group's timer, but its notice stays, as in Signal.
        let mut change = data("", 7);
        change.body = None;
        change.expire_timer = Some(3600);
        change.group_v2 = Some(GroupContextV2 {
            master_key: Some(vec![7; 32]),
            revision: Some(2),
            group_change: Some(vec![1, 2, 3]),
        });
        let notice = text(
            &content(aci(THEM), ContentBody::DataMessage(change)),
            aci(ME),
        )
        .unwrap();
        assert_eq!(notice.kind, MessageKind::GroupUpdate);
        assert_eq!(notice.expire_timer_s, None);
    }

    pub(crate) fn photo_pointer() -> AttachmentPointer {
        AttachmentPointer {
            attachment_identifier: Some(
                presage::proto::attachment_pointer::AttachmentIdentifier::CdnKey("k".into()),
            ),
            cdn_number: Some(3),
            content_type: Some("image/jpeg".into()),
            key: Some(vec![4; 64]),
            digest: Some(vec![5; 32]),
            size: Some(1234),
            width: Some(800),
            height: Some(600),
            file_name: Some("IMG_0042.jpg".into()),
            ..AttachmentPointer::default()
        }
    }

    #[test]
    fn a_photo_without_a_caption_is_a_message_with_its_attachment() {
        let mut d = data("", 5);
        d.body = None;
        d.attachments = vec![
            photo_pointer(),
            // No key: can't be fetched, so left out.
            AttachmentPointer {
                key: None,
                ..photo_pointer()
            },
        ];
        let c = content(aci(THEM), ContentBody::DataMessage(d.clone()));
        let text = text(&c, aci(ME)).unwrap();
        assert_eq!((text.kind, text.body.as_str()), (MessageKind::Text, ""));
        let [a] = text.attachments.as_slice() else {
            panic!("expected one attachment, got {:?}", text.attachments);
        };
        assert_eq!(
            (a.content_type.as_str(), a.size_bytes, a.width, a.height),
            ("image/jpeg", 1234, Some(800), Some(600))
        );
        // Media keeps no file name (#61), and the key never reaches a log.
        assert_eq!(a.file_name, None);
        let stored = crate::attachments::StoredPointer::decode(a.pointer.as_slice()).unwrap();
        assert_eq!(stored.pointer, Some(photo_pointer()));
        assert!(!format!("{text:?}").contains("[4, 4"));

        // View-once media keeps its one photo (#38); ours keeps none.
        d.is_view_once = Some(true);
        let once = content(aci(THEM), ContentBody::DataMessage(d.clone()));
        let once = super::text(&once, aci(ME)).unwrap();
        assert!(once.view_once);
        assert_eq!(once.attachments.len(), 1);
        let ours = content(aci(ME), sent_sync(Some(aci(THEM)), d));
        let ours = super::text(&ours, aci(ME)).unwrap();
        assert!(ours.view_once && ours.attachments.is_empty());
    }

    #[test]
    fn a_note_to_self_from_another_of_our_devices_arrives_as_a_sent_sync() {
        for to in [Some(aci(ME)), None] {
            let c = content(aci(ME), sent_sync(to, data("nota", 7)));
            let text = text(&c, aci(ME)).unwrap();
            assert_eq!(text.chat, Chat::NoteToSelf);
            assert_eq!(text.chat.id().unwrap().as_str(), NOTE_TO_SELF);
            assert!(text.from_me);
            assert_eq!(text.sent_at_ms, 7);
        }
    }

    #[test]
    fn a_text_we_sent_to_someone_from_the_phone_lands_in_their_chat() {
        let c = content(aci(ME), sent_sync(Some(aci(THEM)), data("hi", 9)));
        let text = text(&c, aci(ME)).unwrap();
        assert_eq!(text.chat, Chat::Direct(aci(THEM).into()));
        assert!(text.from_me);
    }

    #[test]
    fn a_sync_from_someone_else_is_forged_and_dropped() {
        let c = content(aci(THEM), sent_sync(Some(aci(ME)), data("x", 1)));
        assert_eq!(text(&c, aci(ME)), None);
    }

    #[test]
    fn group_texts_belong_to_the_group_and_its_id_hides_the_key() {
        let key = [7_u8; 32];
        let mut message = data("grupo", 3);
        message.group_v2 = Some(GroupContextV2 {
            master_key: Some(key.to_vec()),
            revision: Some(1),
            ..Default::default()
        });
        let c = content(aci(THEM), ContentBody::DataMessage(message));
        let text = text(&c, aci(ME)).unwrap();
        assert_eq!(text.chat, Chat::Group(key));
        let id = text.chat.id().unwrap();
        assert!(id.as_str().starts_with("group:"));
        assert!(
            !id.as_str().contains(&hex(&key)),
            "the id must not hold the key"
        );
        assert_eq!(parse_chat(&id), Some(Target::Group(group_identifier(key))));
    }

    #[test]
    fn a_reply_carries_its_quote_and_knows_when_it_quotes_us() {
        let mut reply = data("sí, dale", 20);
        reply.quote = Some(presage::proto::data_message::Quote {
            id: Some(10),
            author_aci: Some(aci(ME).service_id_string()),
            text: Some("¿vamos?".to_owned()),
            ..Default::default()
        });
        let c = content(aci(THEM), ContentBody::DataMessage(reply));
        let quote = text(&c, aci(ME)).unwrap().quote.unwrap();
        assert_eq!(quote.sent_at_ms, 10);
        assert_eq!(quote.author, Some(aci(ME)));
        assert!(quote.from_me);
        assert_eq!(quote.text, "¿vamos?");
        assert!(!quote.has_attachments);
    }

    #[test]
    fn mentions_are_read_from_body_ranges_in_order_and_styles_are_skipped() {
        use presage::proto::body_range::Style;
        let mut message = data("\u{FFFC} y \u{FFFC}, ¿vienen?", 30);
        message.body_ranges = vec![
            BodyRange {
                start: Some(4),
                length: Some(1),
                associated_value: Some(AssociatedValue::MentionAciBinary(
                    aci(ME).service_id_binary()[..16].to_vec(),
                )),
            },
            BodyRange {
                start: Some(0),
                length: Some(1),
                associated_value: Some(AssociatedValue::MentionAci(aci(THEM).service_id_string())),
            },
            BodyRange {
                start: Some(0),
                length: Some(3),
                associated_value: Some(AssociatedValue::Style(Style::Bold.into())),
            },
        ];
        let c = content(aci(THEM), ContentBody::DataMessage(message));
        let mentions = text(&c, aci(ME)).unwrap().mentions;
        assert_eq!(
            mentions,
            [
                RawMention {
                    start: 0,
                    length: 1,
                    who: aci(THEM),
                    is_me: false
                },
                RawMention {
                    start: 4,
                    length: 1,
                    who: aci(ME),
                    is_me: true
                },
            ]
        );
    }

    #[test]
    fn stickers_story_replies_and_group_changes_are_messages_of_their_kind() {
        let mut sticker = data("", 40);
        sticker.body = None;
        sticker.sticker = Some(presage::proto::data_message::Sticker {
            emoji: Some("😂".to_owned()),
            ..Default::default()
        });
        let mut story_reply = data("¡qué lindo!", 41);
        story_reply.story_context = Some(presage::proto::data_message::StoryContext::default());
        let mut change = data("", 42);
        change.body = None;
        change.group_v2 = Some(GroupContextV2 {
            master_key: Some(vec![7; 32]),
            revision: Some(2),
            group_change: Some(vec![1, 2, 3]),
        });
        let kinds: Vec<_> = [sticker, story_reply, change]
            .into_iter()
            .map(|d| {
                let t = text(&content(aci(THEM), ContentBody::DataMessage(d)), aci(ME)).unwrap();
                (t.kind, t.body)
            })
            .collect();
        assert_eq!(
            kinds,
            [
                (MessageKind::Sticker, "😂".to_owned()),
                (MessageKind::StoryReply, "¡qué lindo!".to_owned()),
                (MessageKind::GroupUpdate, GROUP_UPDATED.to_owned()),
            ]
        );
    }

    /// A group call update for era `era` in the test group.
    fn group_call_update(era: Option<&str>, timestamp: u64) -> DataMessage {
        let mut d = data("", timestamp);
        d.body = None;
        d.group_v2 = Some(GroupContextV2 {
            master_key: Some(vec![7; 32]),
            revision: Some(2),
            group_change: None,
        });
        d.group_call_update = Some(presage::proto::data_message::GroupCallUpdate {
            era_id: era.map(str::to_owned),
        });
        d
    }

    #[test]
    fn a_group_call_update_is_a_call_line_carrying_its_era() {
        let theirs = text(
            &content(
                aci(THEM),
                ContentBody::DataMessage(group_call_update(Some("era-1"), 50)),
            ),
            aci(ME),
        )
        .unwrap();
        assert_eq!(theirs.kind, MessageKind::Call);
        assert_eq!(theirs.body, "Someone started a group call");
        assert_eq!(theirs.group_call.as_deref(), Some("era-1"));
        assert!(matches!(theirs.chat, Chat::Group(_)));
        assert!(!theirs.from_me);

        // Ours, synced from the phone that joined.
        let sent = sent_sync(None, group_call_update(Some("era-2"), 51));
        let ours = text(&content(aci(ME), sent), aci(ME)).unwrap();
        assert_eq!(ours.body, GROUP_CALL_WE_JOINED);
        assert!(ours.from_me);

        // No era, or outside a group: nothing to keep it to one row by.
        let no_era = group_call_update(None, 52);
        assert!(
            text(
                &content(aci(THEM), ContentBody::DataMessage(no_era)),
                aci(ME)
            )
            .is_none()
        );
        let mut direct = group_call_update(Some("era-3"), 53);
        direct.group_v2 = None;
        assert!(
            text(
                &content(aci(THEM), ContentBody::DataMessage(direct)),
                aci(ME)
            )
            .is_none()
        );
    }

    #[test]
    fn a_group_calls_id_is_ringrtcs_from_its_era() {
        assert_eq!(group_call_id("0123456789abcdef"), 0x0123_4567_89ab_cdef);
        assert_eq!(group_call_id("0000000000000000"), u64::MAX);
        // Not 16 hex digits: the first 8 bytes of its SHA-256, little-endian.
        use sha2::Digest as _;
        let hash = sha2::Sha256::digest(b"era-1");
        let mut first = [0u8; 8];
        first.copy_from_slice(&hash[..8]);
        assert_eq!(group_call_id("era-1"), u64::from_le_bytes(first));
    }

    #[test]
    fn our_phone_declining_a_group_ring_names_the_group_and_call() {
        use sync_message::call_event::{Direction, Event, Type};
        let event = |r#type: Type, direction: Direction, what: Event| {
            let mut e = sync_message::CallEvent {
                conversation_id: Some(vec![0xab; 32]),
                call_id: Some(77),
                ..Default::default()
            };
            e.set_type(r#type);
            e.set_direction(direction);
            e.set_event(what);
            content(
                aci(ME),
                ContentBody::SynchronizeMessage(SyncMessage {
                    content: Some(sync_message::Content::CallEvent(e)),
                    ..Default::default()
                }),
            )
        };
        let declined = group_call_synced(
            &event(Type::GroupCall, Direction::Incoming, Event::NotAccepted),
            aci(ME),
        )
        .unwrap();
        assert_eq!(declined.call_id, 77);
        assert_eq!(declined.chat.as_str(), format!("group:{}", "ab".repeat(32)));
        assert!(!declined.deleted);
        for direction in [Direction::Incoming, Direction::Outgoing] {
            let deleted =
                group_call_synced(&event(Type::GroupCall, direction, Event::Delete), aci(ME))
                    .unwrap();
            assert!(deleted.deleted);
        }
        for other in [
            event(Type::GroupCall, Direction::Incoming, Event::Accepted),
            event(Type::GroupCall, Direction::Outgoing, Event::NotAccepted),
            event(Type::AudioCall, Direction::Incoming, Event::NotAccepted),
            event(Type::AudioCall, Direction::Incoming, Event::Delete),
        ] {
            assert!(group_call_synced(&other, aci(ME)).is_none());
        }
    }

    #[test]
    fn story_replies_and_reactions_quote_the_story() {
        let story = presage::proto::data_message::StoryContext {
            author_aci: Some(aci(ME).service_id_string()),
            sent_timestamp: Some(30),
            ..Default::default()
        };
        let mut reply = data("¡qué lindo!", 60);
        reply.story_context = Some(story.clone());
        let t = text(
            &content(aci(THEM), ContentBody::DataMessage(reply)),
            aci(ME),
        )
        .unwrap();
        assert_eq!(t.kind, MessageKind::StoryReply);
        let quote = t.quote.unwrap();
        assert_eq!((quote.sent_at_ms, quote.from_me), (30, true));
        assert!(quote.text.is_empty());

        // A reaction to the story is a reply whose text is the emoji, not a reaction
        // waiting for a message that never comes.
        let mut reaction = data("", 61);
        reaction.body = None;
        reaction.story_context = Some(story.clone());
        reaction.reaction = Some(presage::proto::data_message::Reaction {
            emoji: Some("❤️".to_owned()),
            remove: Some(false),
            target_author_aci: Some(aci(ME).service_id_string()),
            target_sent_timestamp: Some(30),
            ..Default::default()
        });
        let reacted = content(aci(THEM), ContentBody::DataMessage(reaction.clone()));
        let t = text(&reacted, aci(ME)).unwrap();
        assert_eq!((t.kind, t.body.as_str()), (MessageKind::StoryReply, "❤️"));
        assert!(t.quote.is_some());
        assert!(change(&reacted, aci(ME)).is_none());

        // Taking it back changes nothing.
        reaction.reaction.as_mut().unwrap().remove = Some(true);
        let removed = content(aci(THEM), ContentBody::DataMessage(reaction));
        assert!(text(&removed, aci(ME)).is_none());
        assert!(change(&removed, aci(ME)).is_none());
    }

    #[test]
    fn a_sticker_carries_its_image_as_its_one_attachment() {
        let mut d = data("", 43);
        d.body = None;
        // A stray attachment beside a sticker is not the sticker's.
        d.attachments = vec![photo_pointer()];
        d.sticker = Some(presage::proto::data_message::Sticker {
            emoji: Some("🧉".to_owned()),
            data: Some(AttachmentPointer {
                content_type: Some("image/webp".to_owned()),
                ..photo_pointer()
            }),
            ..Default::default()
        });
        let t = text(&content(aci(THEM), ContentBody::DataMessage(d)), aci(ME)).unwrap();
        assert_eq!((t.kind, t.body.as_str()), (MessageKind::Sticker, "🧉"));
        let [image] = t.attachments.as_slice() else {
            panic!("expected the sticker's image, got {:?}", t.attachments);
        };
        assert_eq!(image.content_type, "image/webp");
    }

    #[test]
    fn typing_names_the_chat_and_the_person() {
        use presage::proto::TypingMessage;
        let typing = |action: typing_message::Action, group_id: Option<Vec<u8>>| {
            ContentBody::TypingMessage(TypingMessage {
                timestamp: Some(5),
                action: Some(action.into()),
                group_id,
            })
        };
        let started = typing_message::Action::Started;
        let direct = super::typing(&content(aci(THEM), typing(started, None)), aci(ME)).unwrap();
        assert_eq!(direct.chat, Chat::Direct(aci(THEM).into()).id().unwrap());
        assert_eq!(direct.person, ServiceId::Aci(aci(THEM)));
        assert!(direct.started);

        let group = super::typing(
            &content(
                aci(THEM),
                typing(typing_message::Action::Stopped, Some(vec![0xab; 32])),
            ),
            aci(ME),
        )
        .unwrap();
        assert_eq!(group.chat.as_str(), format!("group:{}", "ab".repeat(32)));
        assert!(!group.started);

        assert_eq!(
            super::typing(&content(aci(ME), typing(started, None)), aci(ME)),
            None,
            "our own devices"
        );
    }

    #[test]
    fn receipts_name_our_messages_by_sent_time() {
        use presage::proto::ReceiptMessage;
        let from_them = |kind: receipt_message::Type| {
            let body = ContentBody::ReceiptMessage(ReceiptMessage {
                r#type: Some(kind.into()),
                timestamp: vec![10, 20],
            });
            receipt(&content(aci(THEM), body), aci(ME))
        };
        let ours = |status| {
            let id = |t| message_id(t, &aci(ME).into()).unwrap();
            let from = Chat::Direct(aci(THEM).into()).id().unwrap();
            Some((status, from, vec![id(10), id(20)]))
        };
        let delivered = from_them(receipt_message::Type::Delivery);
        assert_eq!(delivered, ours(MessageStatus::Delivered));
        let read = from_them(receipt_message::Type::Read);
        assert_eq!(read, ours(MessageStatus::Read));
        let viewed = from_them(receipt_message::Type::Viewed);
        assert_eq!(viewed, ours(MessageStatus::Read), "viewed counts as read");
        let text = ContentBody::DataMessage(data("hola", 5));
        assert_eq!(receipt(&content(aci(THEM), text), aci(ME)), None);
    }

    #[test]
    fn deletes_for_us_come_only_from_our_own_devices() {
        use presage::proto::sync_message::{DeleteForMe, delete_for_me};
        use presage::proto::{AddressableMessage, addressable_message};
        let sync = ContentBody::SynchronizeMessage(SyncMessage {
            content: Some(sync_message::Content::DeleteForMe(DeleteForMe {
                message_deletes: vec![delete_for_me::MessageDeletes {
                    conversation: None,
                    messages: vec![
                        AddressableMessage {
                            author: Some(addressable_message::Author::AuthorServiceId(
                                aci(THEM).service_id_string(),
                            )),
                            sent_timestamp: Some(10),
                        },
                        AddressableMessage {
                            author: Some(addressable_message::Author::AuthorServiceIdBinary(
                                aci(ME).service_id_binary(),
                            )),
                            sent_timestamp: Some(20),
                        },
                        AddressableMessage {
                            author: Some(addressable_message::Author::AuthorE164(
                                "+31600000000".into(),
                            )),
                            sent_timestamp: Some(30),
                        },
                    ],
                }],
                ..Default::default()
            })),
            ..Default::default()
        });
        let ids: Vec<String> = deleted_for_me(&content(aci(ME), sync.clone()), aci(ME))
            .iter()
            .map(|id| id.as_str().to_owned())
            .collect();
        assert_eq!(
            ids,
            [format!("10:{THEM}"), format!("20:{ME}")],
            "no phone numbers"
        );
        assert!(
            deleted_for_me(&content(aci(THEM), sync), aci(ME)).is_empty(),
            "forged"
        );
    }

    #[test]
    fn reactions_and_removals_name_their_target() {
        let mut liked = data("", 50);
        liked.body = None;
        liked.reaction = Some(Reaction {
            emoji: Some("👍".to_owned()),
            target_author_aci: Some(aci(ME).service_id_string()),
            target_sent_timestamp: Some(10),
            ..Default::default()
        });
        let c = content(aci(THEM), ContentBody::DataMessage(liked.clone()));
        let changed = change(&c, aci(ME)).unwrap();
        assert_eq!(
            changed.target().unwrap().as_str(),
            format!("10:{ME}"),
            "our message"
        );
        let Changed::Reaction {
            emoji,
            author,
            chat,
            ..
        } = &changed
        else {
            panic!("{changed:?}");
        };
        assert_eq!(emoji.as_deref(), Some("👍"));
        assert_eq!(*author, ServiceId::Aci(aci(THEM)));
        assert_eq!(*chat, Chat::Direct(aci(THEM).into()));
        assert_eq!(text(&c, aci(ME)), None, "not a message of its own");

        let mut removed = liked;
        if let Some(r) = removed.reaction.as_mut() {
            r.remove = Some(true);
        }
        let c = content(aci(THEM), ContentBody::DataMessage(removed));
        assert!(matches!(
            change(&c, aci(ME)),
            Some(Changed::Reaction { emoji: None, .. })
        ));
    }

    #[test]
    fn edits_and_deletes_belong_to_their_sender() {
        use presage::proto::EditMessage;
        use presage::proto::data_message::Delete;
        let edit = EditMessage {
            target_sent_timestamp: Some(10),
            data_message: Some(data("corregido", 60)),
        };
        let c = content(aci(THEM), ContentBody::EditMessage(edit.clone()));
        let Some(Changed::Edit { text: new, .. }) = change(&c, aci(ME)) else {
            panic!("an edit");
        };
        assert_eq!(new.body, "corregido");
        assert_eq!(
            change(&c, aci(ME)).unwrap().target().unwrap().as_str(),
            format!("10:{THEM}")
        );

        let synced = ContentBody::SynchronizeMessage(SyncMessage {
            content: Some(sync_message::Content::Sent(sync_message::Sent {
                destination_service_id: Some(aci(THEM).service_id_string()),
                timestamp: Some(60),
                edit_message: Some(edit),
                ..Default::default()
            })),
            ..Default::default()
        });
        let ours = change(&content(aci(ME), synced.clone()), aci(ME)).unwrap();
        assert_eq!(ours.target().unwrap().as_str(), format!("10:{ME}"));
        assert_eq!(change(&content(aci(THEM), synced), aci(ME)), None, "forged");

        let mut gone = data("", 70);
        gone.body = None;
        gone.delete = Some(Delete {
            target_sent_timestamp: Some(10),
        });
        let c = content(aci(THEM), ContentBody::DataMessage(gone));
        let deleted = change(&c, aci(ME)).unwrap();
        assert!(matches!(deleted, Changed::Delete { sent_at_ms: 70, .. }));
        assert_eq!(deleted.target().unwrap().as_str(), format!("10:{THEM}"));
    }

    pub(crate) fn at(mut content: Content, ms: u64) -> Content {
        let at = (std::time::UNIX_EPOCH + std::time::Duration::from_millis(ms)).into();
        content.metadata.client_timestamp = at;
        content.metadata.server_timestamp = at;
        content
    }

    pub(crate) fn offer(video: bool) -> ContentBody {
        use call_message::offer::Type;
        let mut offer = call_message::Offer {
            id: Some(7),
            ..Default::default()
        };
        offer.set_type(if video {
            Type::OfferVideoCall
        } else {
            Type::OfferAudioCall
        });
        ContentBody::CallMessage(presage::proto::CallMessage {
            offer: Some(offer),
            ..Default::default()
        })
    }

    fn call_event(
        peer: ServiceId,
        kind: sync_message::call_event::Type,
        direction: sync_message::call_event::Direction,
        event: sync_message::call_event::Event,
    ) -> ContentBody {
        let mut call = sync_message::CallEvent {
            conversation_id: Some(peer.service_id_binary()),
            call_id: Some(7),
            timestamp: Some(30),
            ..Default::default()
        };
        call.set_type(kind);
        call.set_direction(direction);
        call.set_event(event);
        ContentBody::SynchronizeMessage(SyncMessage {
            content: Some(sync_message::Content::CallEvent(call)),
            ..Default::default()
        })
    }

    #[test]
    fn a_call_offer_to_us_is_an_incoming_call_in_the_callers_chat() {
        let voice = text(&at(content(aci(THEM), offer(false)), 40), aci(ME)).unwrap();
        assert_eq!(voice.chat, Chat::Direct(aci(THEM).into()));
        assert_eq!(voice.kind, MessageKind::Call);
        assert_eq!(voice.body, INCOMING_VOICE_CALL);
        assert!(!voice.from_me);
        assert_eq!(voice.id().unwrap().as_str(), format!("40:{THEM}"));
        assert!(!voice.kind.counts_as_unread());
        let video = text(&at(content(aci(THEM), offer(true)), 41), aci(ME)).unwrap();
        assert_eq!(video.body, INCOMING_VIDEO_CALL);

        // Hangups and the rest of the signalling make no row.
        let hangup = ContentBody::CallMessage(presage::proto::CallMessage {
            hangup: Some(call_message::Hangup::default()),
            ..Default::default()
        });
        assert_eq!(text(&content(aci(THEM), hangup), aci(ME)), None);
    }

    #[test]
    fn a_call_we_placed_on_the_phone_is_an_outgoing_call_in_the_peers_chat() {
        use sync_message::call_event::{Direction, Event, Type};
        let them = ServiceId::from(aci(THEM));
        let synced = |body| text(&at(content(aci(ME), body), 50), aci(ME));

        let video = synced(call_event(
            them,
            Type::VideoCall,
            Direction::Outgoing,
            Event::Accepted,
        ))
        .unwrap();
        assert_eq!(video.chat, Chat::Direct(them));
        assert_eq!(video.kind, MessageKind::Call);
        assert_eq!(video.body, OUTGOING_VIDEO_CALL);
        assert!(video.from_me);
        assert_eq!(video.id().unwrap().as_str(), format!("50:{ME}"));
        let voice = synced(call_event(
            them,
            Type::AudioCall,
            Direction::Outgoing,
            Event::NotAccepted,
        ))
        .unwrap();
        assert_eq!(voice.body, OUTGOING_VOICE_CALL);

        // Incoming calls came as offers; group calls, deleted entries and calls with
        // ourselves make no row.
        for body in [
            call_event(them, Type::AudioCall, Direction::Incoming, Event::Accepted),
            call_event(them, Type::GroupCall, Direction::Outgoing, Event::Accepted),
            call_event(them, Type::AudioCall, Direction::Outgoing, Event::Delete),
            call_event(
                aci(ME).into(),
                Type::AudioCall,
                Direction::Outgoing,
                Event::Accepted,
            ),
        ] {
            assert_eq!(synced(body), None);
        }
        // A call event synced by someone else is forged.
        let forged = call_event(them, Type::AudioCall, Direction::Outgoing, Event::Accepted);
        assert_eq!(text(&content(aci(THEM), forged), aci(ME)), None);
    }

    pub(crate) fn hangup(kind: call_message::hangup::Type) -> ContentBody {
        let mut hangup = call_message::Hangup {
            id: Some(7),
            ..Default::default()
        };
        hangup.set_type(kind);
        ContentBody::CallMessage(presage::proto::CallMessage {
            hangup: Some(hangup),
            ..Default::default()
        })
    }

    #[test]
    fn a_callers_offer_and_hangup_and_our_phone_say_how_a_call_went() {
        use call_message::hangup::Type as Hangup;
        use sync_message::call_event::{Direction, Event, Type};
        let them = ServiceId::from(aci(THEM));
        let news = |from, body| call_signal(&at(content(from, body), 40), aci(ME)).map(|s| s.what);
        let signal = call_signal(&at(content(aci(THEM), offer(true)), 40), aci(ME)).unwrap();
        assert_eq!(signal.caller, them);
        assert_eq!(signal.call_id, 7);
        assert_eq!(
            signal.what,
            CallNews::Ringing {
                video: true,
                sent_at_ms: 40
            }
        );

        let hung_up = |kind| news(aci(THEM), hangup(kind));
        assert_eq!(hung_up(Hangup::HangupAccepted), Some(CallNews::Answered));
        assert_eq!(hung_up(Hangup::HangupDeclined), Some(CallNews::Declined));
        assert_eq!(hung_up(Hangup::HangupNormal), Some(CallNews::Missed));
        assert_eq!(hung_up(Hangup::HangupBusy), Some(CallNews::Missed));
        assert_eq!(
            news(aci(ME), hangup(Hangup::HangupNormal)),
            None,
            "our own hangups are about calls we made"
        );

        let phone =
            |kind, direction, event| news(aci(ME), call_event(them, kind, direction, event));
        assert_eq!(
            phone(Type::AudioCall, Direction::Incoming, Event::Accepted),
            Some(CallNews::Answered)
        );
        assert_eq!(
            phone(Type::VideoCall, Direction::Incoming, Event::NotAccepted),
            Some(CallNews::Declined)
        );
        assert_eq!(
            phone(Type::AudioCall, Direction::Outgoing, Event::Accepted),
            None
        );
        assert_eq!(
            phone(Type::GroupCall, Direction::Incoming, Event::Accepted),
            None
        );
        assert_eq!(
            phone(Type::AudioCall, Direction::Incoming, Event::Delete),
            None
        );
        assert_eq!(
            news(
                aci(THEM),
                call_event(them, Type::AudioCall, Direction::Incoming, Event::Accepted)
            ),
            None,
            "a call event from anyone else is forged"
        );

        assert_eq!(CallNews::Missed.text(false), Some(MISSED_VOICE_CALL));
        assert_eq!(CallNews::Declined.text(true), Some(DECLINED_VIDEO_CALL));
        assert_eq!(CallNews::Answered.text(false), None);
    }

    #[test]
    fn non_text_contents_carry_no_message() {
        let mut reaction = data("", 1);
        reaction.body = None;
        reaction.reaction = Some(Reaction::default());
        let empty = data("", 1);
        for body in [
            ContentBody::DataMessage(reaction),
            ContentBody::DataMessage(empty),
            ContentBody::SynchronizeMessage(SyncMessage::default()),
        ] {
            assert_eq!(text(&content(aci(THEM), body), aci(ME)), None);
        }
    }

    #[test]
    fn chat_ids_round_trip_and_only_the_canonical_form_parses() {
        let them = Chat::Direct(aci(THEM).into());
        assert_eq!(
            parse_chat(&them.id().unwrap()),
            Some(Target::Direct(aci(THEM).into()))
        );
        let pni = Pni::parse_from_service_id_string(&format!("PNI:{THEM}")).unwrap();
        let by_pni = Chat::Direct(pni.into());
        assert_eq!(by_pni.id().unwrap().as_str(), format!("pni:{THEM}"));
        assert_eq!(
            parse_chat(&by_pni.id().unwrap()),
            Some(Target::Direct(pni.into()))
        );
        assert_eq!(
            parse_chat(&ChatId::try_from(NOTE_TO_SELF).unwrap()),
            Some(Target::NoteToSelf)
        );
        let upper = ChatId::try_from(format!("aci:{}", THEM.to_uppercase())).unwrap();
        for bad in [upper.as_str(), "aci:nope", "group:00", "chat-1", "self"] {
            assert_eq!(parse_chat(&ChatId::try_from(bad).unwrap()), None, "{bad}");
        }
    }

    #[test]
    fn a_text_this_device_sent_is_stored_from_us_to_the_recipient() {
        let to_them = content_to(aci(ME), aci(THEM), ContentBody::DataMessage(data("yo", 4)));
        let text = text(&to_them, aci(ME)).unwrap();
        assert_eq!(text.chat, Chat::Direct(aci(THEM).into()));
        assert!(text.from_me);
        let to_me = content_to(aci(ME), aci(ME), ContentBody::DataMessage(data("nota", 6)));
        assert_eq!(text_chat(&to_me), Chat::NoteToSelf);
    }

    fn text_chat(c: &Content) -> Chat {
        text(c, aci(ME)).unwrap().chat
    }

    #[test]
    fn the_id_uses_the_envelope_time_the_store_keys_on() {
        let mut c = content(aci(THEM), ContentBody::DataMessage(data("x", 5)));
        c.metadata.client_timestamp =
            (std::time::UNIX_EPOCH + std::time::Duration::from_millis(9)).into();
        let id = text(&c, aci(ME)).unwrap().id().unwrap();
        assert_eq!(message_time(&id), Some(9));
        assert_eq!(store_time(&c), Some(9));
    }

    #[test]
    fn message_times_parse_only_from_our_ids() {
        let id = |s: &str| MessageId::try_from(s).unwrap();
        assert_eq!(message_time(&id(&format!("12:{THEM}"))), Some(12));
        assert_eq!(message_time(&id("m1")), None);
        assert_eq!(message_time(&id(":x")), None);
        assert_eq!(message_time(&id("-1:x")), None);
        assert_eq!(message_time(&id("99999999999999999999999:x")), None);
    }

    #[test]
    fn threads_and_chats_map_both_ways() {
        let key = [3_u8; 32];
        let me = aci(ME);
        assert_eq!(
            chat_of_thread(&Thread::Contact(me.into()), me),
            Chat::NoteToSelf
        );
        assert_eq!(
            chat_of_thread(&Thread::Contact(aci(THEM).into()), me),
            Chat::Direct(aci(THEM).into())
        );
        assert_eq!(chat_of_thread(&Thread::Group(key), me), Chat::Group(key));
        assert_eq!(
            thread_of(Target::NoteToSelf, me, []),
            Some(Thread::Contact(me.into()))
        );
        let group = Target::Group(group_identifier(key));
        assert_eq!(
            thread_of(group, me, [[1; 32], key]),
            Some(Thread::Group(key))
        );
        assert_eq!(thread_of(group, me, [[1; 32]]), None);
    }

    #[test]
    fn previews_are_one_short_line() {
        assert_eq!(preview("a\n  b\tc"), "a b c");
        let long = "x".repeat(PREVIEW_MAX_CHARS + 10);
        let short = preview(&long);
        assert_eq!(short.chars().count(), PREVIEW_MAX_CHARS);
        assert!(short.ends_with('…'));
        assert_eq!(
            preview(&"y".repeat(PREVIEW_MAX_CHARS)).chars().count(),
            PREVIEW_MAX_CHARS
        );
    }

    #[test]
    fn names_that_look_like_phone_numbers_are_not_shown() {
        assert_eq!(display_name("Ana"), Some("Ana".into()));
        assert_eq!(display_name("  "), None);
        assert_eq!(display_name("+31 6 1234 5678"), None);
        assert_eq!(display_name("(020) 123-4567"), None);
        assert_eq!(display_name("R2-D2"), Some("R2-D2".into()));
    }
}
