//! Link & Sync import (#31): turns a decrypted archive's frames into chats, messages,
//! attachments, reactions and read marks in the app database (D5, #26).
//!
//! Frames are read one at a time ([`FrameReader`]), so the decompressed archive is never
//! held whole. Writes go in batches of [`BATCH_MESSAGES`] messages, one transaction each
//! ([`Batch`]). Each message goes through `save_message`, which merges rather
//! than duplicates: running an import twice, or after the same messages arrived live,
//! changes nothing (`SPEC.md`, "Merge, never duplicate").
//!
//! Ids are the ones the presage backend gives the same chats and messages live
//! ([`Chat::id`], [`convert::message_id`]), so imported and live history are one.
//!
//! What this first slice imports, and what it leaves out on purpose:
//!
//! - **Imported:** one-to-one chats, groups and Note to Self; text messages with their
//!   attachments' descriptions; replies' quotes; @mentions; reactions; delivery status
//!   of our messages; read state. Stickers, as the live path saves them: their emoji,
//!   no image yet (#32). Messages deleted for everyone, as "deleted" rows, as a live
//!   delete leaves them. 1:1 and group calls as call lines, and replies to stories in
//!   1:1 chats as story replies (quoting a story that isn't kept).
//! - **Skipped, and counted:** disappearing messages (their timers are enforced in #38,
//!   and a message must not outlive its timer), view-once media, other chat updates,
//!   payments, polls and the rest of `ChatItem.item`; SMS history; frames that don't
//!   decode (one bad frame costs only itself).
//! - **Attachments** are described (type, size, dimensions, blurhash), and those the
//!   phone put on Signal's transit CDN (about the last 45 days of media) keep where they
//!   are and their key, so they load when shown (#166, `src/attachments.rs`). Older ones
//!   stay descriptions only: they need Signal's paid media backups.
//! - **Nothing identifying is kept from contacts but a display name.** Phone numbers in
//!   the archive are never read (`Contact.e164` is not decoded).

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use lunfa_core::db::{
    AppDb, Batch, Consent, DbError, NewAttachment, NewChat, NewExtras, NewMention, NewMessage,
    NewQuote, RecipientId, Saved,
};
use lunfa_core::{AttachmentState, ChatId, ChatKind, MessageKind, MessageStatus};
use presage::libsignal_service::protocol::{Aci, Pni, ServiceId};
use prost::Message as _;

use presage::proto::AttachmentPointer;
use presage::proto::attachment_pointer::AttachmentIdentifier;

use crate::archive::{ArchiveError, FrameReader};
use crate::attachments::StoredPointer;
use crate::convert::{self, Chat};

/// The title of an imported group without one.
const UNNAMED_GROUP: &str = "Unnamed group";
/// The name of a contact the archive gives no name for. Never their number.
const UNKNOWN_CONTACT: &str = "Unknown";
/// The title of Note to Self.
const NOTE_TO_SELF_TITLE: &str = "Note to Self";
/// Messages saved per transaction. One commit per message made a big import slow; a
/// batch holds the database's only connection, so it stays small enough that the chat
/// list and live messages wait only a moment.
const BATCH_MESSAGES: usize = 500;

/// Why an import stopped. Saved chats and messages stay: importing again fills the rest.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ImportError {
    /// The archive could not be read.
    #[error(transparent)]
    Archive(#[from] ArchiveError),
    /// The app database refused a write.
    #[error("could not save imported history: {0}")]
    Db(#[from] DbError),
}

/// What an import did. Only counts: nothing here names a person or quotes a message.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportReport {
    /// Chats saved (new or updated).
    pub chats: u64,
    /// Messages that were new.
    pub messages_inserted: u64,
    /// Messages that were already there (only their gaps were filled).
    pub messages_merged: u64,
    /// Reactions saved.
    pub reactions: u64,
    /// Messages that were edited: saved with their newest text and marked edited.
    pub edited: u64,
    /// Chat items not imported, by why (`disappearing`, `view_once`, `update`, …).
    pub skipped: BTreeMap<&'static str, u64>,
}

impl ImportReport {
    fn skip(&mut self, why: &'static str) {
        let count = self.skipped.entry(why).or_default();
        *count = count.saturating_add(1);
    }
}

/// Who an archive recipient id stands for.
#[derive(Debug, Clone)]
enum Who {
    /// This account.
    Me,
    /// Someone else, with the name to show.
    Person(ServiceId, String),
    /// A group, by master key, with its title.
    Group([u8; 32], String),
    /// Something this importer does not import (distribution lists, call links, …).
    Other,
}

/// Imports a decrypted, still compressed archive into `db`. `me` is this account's ACI.
/// `files` is an on-device backup's media folder; `None` for Link & Sync.
///
/// # Errors
///
/// [`ImportError::Archive`] if the frames can't be read, [`ImportError::Db`] if a write
/// fails. What was saved before the error stays.
pub(crate) async fn import(
    compressed: impl std::io::Read,
    me: Aci,
    db: &AppDb,
    files: Option<&Path>,
) -> Result<ImportReport, ImportError> {
    let mut frames = FrameReader::new(compressed)?;
    // Who "me" is, so quotes of our messages and mentions of us read back as ours.
    if let Some(me) = recipient_id(me.into()) {
        db.set_me(&me).await?;
    }
    let mut importer = Importer {
        me,
        db,
        files,
        batch: None,
        in_batch: 0,
        recipients: HashMap::new(),
        chats: HashMap::new(),
        read_up_to: HashMap::new(),
        report: ImportReport::default(),
    };
    let read = importer.all_frames(&mut frames).await;
    // What was saved before an error stays, the open batch included: importing again
    // fills the rest.
    let committed = importer.commit().await;
    read?;
    committed?;
    for (chat, up_to) in &importer.read_up_to {
        db.mark_read(chat, *up_to).await?;
    }
    Ok(importer.report)
}

struct Importer<'a> {
    me: Aci,
    db: &'a AppDb,
    /// An on-device backup's media folder.
    files: Option<&'a Path>,
    /// The open transaction, if any ([`BATCH_MESSAGES`]). Dropped on an error, which
    /// takes back only this batch: earlier ones are committed.
    batch: Option<Batch>,
    /// Messages saved in `batch`.
    in_batch: usize,
    recipients: HashMap<u64, Who>,
    /// Archive chat id to the chat, and our id for it.
    chats: HashMap<u64, (Chat, ChatId)>,
    /// The newest read message from others, per chat.
    read_up_to: HashMap<ChatId, u64>,
    report: ImportReport,
}

impl Importer<'_> {
    /// The open batch, opening one if needed.
    async fn batch(&mut self) -> Result<&mut Batch, DbError> {
        if self.batch.is_none() {
            self.batch = Some(self.db.batch().await?);
        }
        // Just set when it was empty.
        self.batch.as_mut().ok_or(DbError::Invalid("batch"))
    }

    /// Commits the open batch, if any.
    async fn commit(&mut self) -> Result<(), DbError> {
        self.in_batch = 0;
        match self.batch.take() {
            Some(batch) => batch.commit().await,
            None => Ok(()),
        }
    }

    async fn all_frames(
        &mut self,
        frames: &mut FrameReader<impl std::io::Read>,
    ) -> Result<(), ImportError> {
        while let Some(frame) = frames.next_frame()? {
            // One frame this reader can't decode (a field from a newer phone with another
            // wire type, say) costs that frame, not the history after it. Only a broken
            // stream (gzip, or frame lengths) stops the import.
            match proto::Frame::decode(frame.as_slice()) {
                Ok(frame) => self.frame(frame).await?,
                Err(_) => self.report.skip("bad_frame"),
            }
        }
        Ok(())
    }

    async fn frame(&mut self, frame: proto::Frame) -> Result<(), ImportError> {
        use proto::frame::Item;
        match frame.item {
            Some(Item::Recipient(recipient)) => self.recipient(recipient).await,
            Some(Item::Chat(chat)) => self.chat(&chat).await,
            Some(Item::ChatItem(item)) => self.item(item).await,
            // Account settings, sticker packs, calls and the rest: not imported.
            _ => Ok(()),
        }
    }

    /// Keeps whether the phone had accepted (shared its profile with, or has in its
    /// address book) or blocked this person (#208). Neither is kept as nothing: a request unless we wrote to them.
    async fn consent(
        &mut self,
        id: ServiceId,
        contact: &proto::Contact,
    ) -> Result<(), ImportError> {
        // Someone in the phone's address book counts as accepted, as on Android.
        let in_contacts = [
            &contact.system_given_name,
            &contact.system_family_name,
            &contact.system_nickname,
        ]
        .iter()
        .any(|name| !name.trim().is_empty());
        let consent = Consent {
            accepted: contact.profile_sharing || in_contacts,
            blocked: contact.blocked,
        };
        if consent == Consent::default() {
            return Ok(());
        }
        if let Some(chat) = Chat::Direct(id).id() {
            self.batch().await?.set_consent(&chat, consent).await?;
        }
        Ok(())
    }

    async fn recipient(&mut self, recipient: proto::Recipient) -> Result<(), ImportError> {
        use proto::recipient::Destination;
        let who = match recipient.destination {
            Some(Destination::SelfRecipient(_)) => Who::Me,
            Some(Destination::Contact(contact)) => match service_id(&contact) {
                Some(id) => {
                    self.consent(id, &contact).await?;
                    Who::Person(id, contact_name(&contact))
                }
                None => Who::Other,
            },
            Some(Destination::Group(group)) => match <[u8; 32]>::try_from(group.master_key) {
                Ok(key) => Who::Group(key, group_title(group.snapshot.as_ref())),
                Err(_) => Who::Other,
            },
            None => Who::Other,
        };
        if let Who::Person(id, name) = &who
            && let Some(recipient_id) = recipient_id(*id)
        {
            self.batch()
                .await?
                .save_recipient(&recipient_id, name)
                .await?;
        }
        self.recipients.insert(recipient.id, who);
        Ok(())
    }

    async fn chat(&mut self, chat: &proto::Chat) -> Result<(), ImportError> {
        let (target, title) = match self.recipients.get(&chat.recipient_id) {
            Some(Who::Me) => (Chat::NoteToSelf, NOTE_TO_SELF_TITLE.to_owned()),
            Some(Who::Person(id, name)) => (Chat::Direct(*id), name.clone()),
            Some(Who::Group(key, title)) => (Chat::Group(*key), title.clone()),
            Some(Who::Other) | None => return Ok(()),
        };
        let Some(id) = target.id() else {
            return Ok(());
        };
        let kind: ChatKind = target.kind();
        self.batch()
            .await?
            .save_chat(&NewChat {
                id: id.clone(),
                kind,
                title,
            })
            .await?;
        // Muted on the phone: kept as Signal keeps it (#70). Not set means not muted
        // there, which leaves whatever this device knows.
        if let Some(until) = chat.mute_until_ms.filter(|ms| *ms > 0) {
            self.batch().await?.set_muted(&id, Some(until)).await?;
        }
        // The timer at its version (#38), so our first sends keep it: presage's store
        // takes it from here before each send ([`crate::timers::reconcile`]). Only 1:1
        // chats' timers are kept yet.
        if matches!(target, Chat::Direct(_)) {
            let timer = chat
                .expiration_timer_ms
                .map(|ms| u32::try_from(ms / 1000).unwrap_or(u32::MAX))
                .filter(|s| *s > 0);
            self.batch()
                .await?
                .set_chat_timer(&id, timer, chat.expire_timer_version)
                .await?;
        }
        self.report.chats = self.report.chats.saturating_add(1);
        self.chats.insert(chat.id, (target, id));
        Ok(())
    }

    async fn item(&mut self, item: proto::ChatItem) -> Result<(), ImportError> {
        use proto::chat_item::{Direction, Item};
        let Some((target, chat)) = self.chats.get(&item.chat_id).cloned() else {
            self.report.skip("no_chat");
            return Ok(());
        };
        let content = match item.item {
            Some(Item::StandardMessage(message)) => Content::Standard(message),
            Some(Item::StickerMessage(sticker)) => Content::Sticker(sticker),
            Some(Item::RemoteDeletedMessage(_) | Item::AdminDeletedMessage(_)) => Content::Deleted,
            Some(Item::UpdateMessage(proto::ChatUpdateMessage {
                individual_call: Some(call),
                ..
            })) => Content::Call(call),
            Some(Item::UpdateMessage(proto::ChatUpdateMessage {
                group_call: Some(call),
                ..
            })) => Content::GroupCall(call),
            Some(Item::DirectStoryReplyMessage(reply)) => Content::StoryReply(reply),
            other => {
                self.report.skip(match other {
                    Some(Item::ViewOnceMessage(_)) => "view_once",
                    Some(Item::UpdateMessage(_)) => "update",
                    _ => "other",
                });
                return Ok(());
            }
        };
        if item.sms {
            // Android's SMS history: not Signal messages.
            self.report.skip("sms");
            return Ok(());
        }
        if item.expires_in_ms.is_some_and(|ms| ms > 0) {
            self.report.skip("disappearing");
            return Ok(());
        }
        let (author, from_me) = match (
            &content,
            self.recipients.get(&item.author_id),
            &item.direction,
        ) {
            // A call's row is directionless; the call says which way it went, and a
            // 1:1 call is always between us and the chat's person.
            (Content::Call(call), _, _) => match (call.outgoing(), &target) {
                (true, Chat::Direct(_)) => (ServiceId::from(self.me), true),
                (false, Chat::Direct(person)) => (*person, false),
                _ => {
                    self.report.skip("call_not_direct");
                    return Ok(());
                }
            },
            // Also directionless: its row is by whoever started it (or rang us).
            (Content::GroupCall(call), _, _) => {
                let starter = [
                    call.started_call_recipient_id,
                    call.ringer_recipient_id,
                    Some(item.author_id),
                ]
                .into_iter()
                .flatten()
                .find_map(|id| match self.recipients.get(&id) {
                    Some(Who::Me) => Some((ServiceId::from(self.me), true)),
                    Some(Who::Person(person, _)) => Some((*person, false)),
                    _ => None,
                });
                match (starter, &target) {
                    (Some(starter), Chat::Group(_)) => starter,
                    (None, _) => {
                        self.report.skip("no_author");
                        return Ok(());
                    }
                    (Some(_), _) => {
                        self.report.skip("group_call_not_group");
                        return Ok(());
                    }
                }
            }
            (Content::StoryReply(_), _, _) if !matches!(target, Chat::Direct(_)) => {
                self.report.skip("story_reply_not_direct");
                return Ok(());
            }
            (_, Some(Who::Me), Some(Direction::Outgoing(_))) => (ServiceId::from(self.me), true),
            (_, Some(Who::Person(id, _)), Some(Direction::Incoming(_))) => (*id, false),
            _ => {
                self.report.skip("no_author");
                return Ok(());
            }
        };
        // An edited message keeps the time its first version was sent as its identity
        // (replies, reactions and deletes point at it); its newest edit's time marks it
        // edited.
        let sent_at_ms = item
            .revisions
            .first()
            .map(|first| first.date_sent)
            .filter(|ms| *ms > 0)
            .unwrap_or(item.date_sent);
        let edited_at_ms = Some(item.date_sent).filter(|ms| *ms > sent_at_ms);
        let (received_at_ms, status, read) = match &item.direction {
            Some(Direction::Incoming(details)) => (details.date_received, None, details.read),
            Some(Direction::Outgoing(details)) => (
                details.date_received,
                send_status(&details.send_status),
                false,
            ),
            _ => (sent_at_ms, None, false),
        };
        let deleted = matches!(content, Content::Deleted);
        let (kind, body, mentions, quote, attachments, reactions) = match content {
            Content::Standard(message) => {
                let (body, mentions) = match message.text {
                    Some(text) if !text.body.trim().is_empty() => {
                        let mentions = mentions(&text.body_ranges);
                        (Some(text.body), mentions)
                    }
                    _ => (None, Vec::new()),
                };
                let quote = message.quote.as_ref().and_then(|quote| self.quote(quote));
                let attachments: Vec<NewAttachment> = message
                    .attachments
                    .iter()
                    .filter_map(|a| attachment(a, self.files))
                    .collect();
                if body.is_none() && attachments.is_empty() {
                    self.report.skip("empty");
                    return Ok(());
                }
                (
                    MessageKind::Text,
                    body,
                    mentions,
                    quote,
                    attachments,
                    message.reactions,
                )
            }
            // Its emoji as the body and its image as its one attachment, as `convert`
            // does for a live sticker.
            Content::Sticker(message) => {
                let sticker = message.sticker.unwrap_or_default();
                let image = sticker
                    .data
                    .as_ref()
                    .and_then(|data| file_attachment(data, false, self.files));
                (
                    MessageKind::Sticker,
                    Some(sticker.emoji.unwrap_or_default()),
                    Vec::new(),
                    None,
                    image.into_iter().collect(),
                    message.reactions,
                )
            }
            Content::Call(call) => (
                MessageKind::Call,
                Some(call.text().to_owned()),
                Vec::new(),
                None,
                Vec::new(),
                Vec::new(),
            ),
            Content::GroupCall(call) => {
                let name = self.recipients.values().find_map(|who| match who {
                    Who::Person(person, name) if *person == author => Some(name.as_str()),
                    _ => None,
                });
                (
                    MessageKind::Call,
                    Some(call.text(from_me, name)),
                    Vec::new(),
                    None,
                    Vec::new(),
                    Vec::new(),
                )
            }
            Content::StoryReply(reply) => {
                use proto::direct_story_reply_message::Reply;
                let (body, mentions) = match reply.reply {
                    Some(Reply::TextReply(proto::TextReply { text: Some(text) })) => {
                        let mentions = mentions(&text.body_ranges);
                        (text.body, mentions)
                    }
                    Some(Reply::Emoji(emoji)) => (emoji, Vec::new()),
                    _ => (String::new(), Vec::new()),
                };
                if body.trim().is_empty() {
                    self.report.skip("empty");
                    return Ok(());
                }
                // It quotes the story: ours if they replied, theirs if we did. Which
                // story isn't kept, so its time is 0 (the quote links nowhere anyway).
                let story_author = match (&target, from_me) {
                    (Chat::Direct(person), true) => recipient_id(*person),
                    _ => recipient_id(ServiceId::from(self.me)),
                };
                (
                    MessageKind::StoryReply,
                    Some(body),
                    mentions,
                    Some(NewQuote {
                        author: story_author,
                        sent_at_ms: 0,
                        text: String::new(),
                        has_attachments: false,
                    }),
                    Vec::new(),
                    reply.reactions,
                )
            }
            Content::Deleted => (
                MessageKind::Text,
                None,
                Vec::new(),
                None,
                Vec::new(),
                Vec::new(),
            ),
        };
        let (Some(id), Some(author_id)) = (
            convert::message_id(sent_at_ms, &author),
            recipient_id(author),
        ) else {
            self.report.skip("bad_id");
            return Ok(());
        };
        let saved = self
            .batch()
            .await?
            .save_message(&NewMessage {
                id: id.clone(),
                chat: chat.clone(),
                author: author_id.clone(),
                from_me,
                sent_at_ms,
                received_at_ms: if received_at_ms == 0 {
                    sent_at_ms
                } else {
                    received_at_ms
                },
                body: body.clone(),
                status,
                attachments,
                extras: NewExtras {
                    kind,
                    quote,
                    mentions: mentions.clone(),
                    // Disappearing messages are left out of imports (as Signal does).
                    expire_timer_s: None,
                    // And view-once media (`ViewOnceMessage` items are skipped).
                    view_once: false,
                    viewed: false,
                },
            })
            .await?;
        if deleted {
            self.batch().await?.mark_deleted(&id, &author_id).await?;
        } else if let Some(edited_at_ms) = edited_at_ms {
            // Saved with its newest text already; this marks it edited, and brings a
            // copy seen live before the edit up to date.
            self.batch()
                .await?
                .mark_edited(
                    &id,
                    &author_id,
                    body.as_deref().unwrap_or_default(),
                    &mentions,
                    edited_at_ms,
                )
                .await?;
            self.report.edited = self.report.edited.saturating_add(1);
        }
        match saved {
            Saved::Inserted => {
                self.report.messages_inserted = self.report.messages_inserted.saturating_add(1);
            }
            Saved::Merged => {
                self.report.messages_merged = self.report.messages_merged.saturating_add(1);
            }
        }
        self.in_batch += 1;
        if read {
            let mark = self.read_up_to.entry(chat).or_default();
            *mark = (*mark).max(sent_at_ms);
        }
        for reaction in &reactions {
            let author = match self.recipients.get(&reaction.author_id) {
                Some(Who::Me) => recipient_id(ServiceId::from(self.me)),
                Some(Who::Person(id, _)) => recipient_id(*id),
                _ => None,
            };
            let Some(author) = author.filter(|_| !reaction.emoji.is_empty()) else {
                continue;
            };
            if self
                .batch()
                .await?
                .save_reaction(&id, &author, &reaction.emoji, reaction.sent_timestamp)
                .await?
            {
                self.report.reactions = self.report.reactions.saturating_add(1);
            }
        }
        if self.in_batch >= BATCH_MESSAGES {
            self.commit().await?;
        }
        Ok(())
    }
}

impl Importer<'_> {
    /// A reply's quote, as the live path saves it: only one that names the quoted
    /// message's sent time (the archive leaves it out when the phone never found the
    /// target). An author this importer doesn't know is left out, as a live quote
    /// without one is.
    fn quote(&self, quote: &proto::Quote) -> Option<NewQuote> {
        let sent_at_ms = quote.target_sent_timestamp.filter(|ms| *ms > 0)?;
        let author = match self.recipients.get(&quote.author_id) {
            Some(Who::Me) => recipient_id(ServiceId::from(self.me)),
            Some(Who::Person(id, _)) => recipient_id(*id),
            _ => None,
        };
        Some(NewQuote {
            author,
            sent_at_ms,
            text: quote
                .text
                .as_ref()
                .map(|text| text.body.clone())
                .unwrap_or_default(),
            has_attachments: !quote.attachments.is_empty(),
        })
    }
}

/// What an imported chat item holds, among the kinds Lunfa imports.
enum Content {
    Standard(proto::StandardMessage),
    Sticker(proto::StickerMessage),
    /// Deleted for everyone, by its author or a group admin.
    Deleted,
    /// A 1:1 voice or video call.
    Call(proto::IndividualCall),
    /// A group call.
    GroupCall(proto::GroupCall),
    /// A reply to a story, in a 1:1 chat.
    StoryReply(proto::DirectStoryReplyMessage),
}

impl proto::GroupCall {
    /// Its row's text, as the live path words it (`convert`): `State.DECLINED` (5) is
    /// "Declined", `MISSED` and `MISSED_NOTIFICATION_PROFILE` (6, 7) "Missed"; otherwise
    /// who started it. `name` is the starter's, when not us.
    fn text(&self, from_me: bool, name: Option<&str>) -> String {
        match (self.state, from_me) {
            (5, _) => convert::DECLINED_GROUP_CALL.to_owned(),
            (6 | 7, _) => convert::MISSED_GROUP_CALL.to_owned(),
            (_, true) => convert::GROUP_CALL_WE_STARTED.to_owned(),
            (_, false) => convert::group_call_started(name),
        }
    }
}

impl proto::IndividualCall {
    /// `Direction.OUTGOING`; anything else counts as incoming, as Backups.proto says.
    fn outgoing(&self) -> bool {
        self.direction == 2
    }

    /// Its row's text, as the live path words it (`convert`): `State.NOT_ACCEPTED`
    /// of an incoming call is "Declined", `MISSED` and `MISSED_NOTIFICATION_PROFILE`
    /// "Missed"; accepted and unknown keep "Incoming". `Type.VIDEO_CALL` is video,
    /// anything else voice.
    fn text(&self) -> &'static str {
        let video = self.r#type == 2;
        match (self.outgoing(), self.state, video) {
            (true, _, false) => convert::OUTGOING_VOICE_CALL,
            (true, _, true) => convert::OUTGOING_VIDEO_CALL,
            (false, 2, false) => convert::DECLINED_VOICE_CALL,
            (false, 2, true) => convert::DECLINED_VIDEO_CALL,
            (false, 3 | 4, false) => convert::MISSED_VOICE_CALL,
            (false, 3 | 4, true) => convert::MISSED_VIDEO_CALL,
            (false, _, false) => convert::INCOMING_VOICE_CALL,
            (false, _, true) => convert::INCOMING_VIDEO_CALL,
        }
    }
}

/// The @mentions among a body's ranges (the rest are styles), in order. A mention
/// whose ACI doesn't parse is dropped.
fn mentions(ranges: &[proto::BodyRange]) -> Vec<NewMention> {
    use proto::body_range::AssociatedValue;
    let mut found: Vec<NewMention> = ranges
        .iter()
        .filter_map(|range| {
            let Some(AssociatedValue::MentionAci(bytes)) = &range.associated_value else {
                return None;
            };
            let aci = Aci::from_uuid_bytes(<[u8; 16]>::try_from(bytes.as_slice()).ok()?);
            Some(NewMention {
                start: range.start,
                length: range.length,
                recipient: recipient_id(aci.into())?,
            })
        })
        .collect();
    found.sort_by_key(|mention| mention.start);
    found
}

/// The recipient id the app database uses for a person: the same text as their chat id.
fn recipient_id(id: ServiceId) -> Option<RecipientId> {
    let chat = Chat::Direct(id).id()?;
    RecipientId::try_from(chat.as_str()).ok()
}

fn service_id(contact: &proto::Contact) -> Option<ServiceId> {
    if let Some(aci) = contact
        .aci
        .as_deref()
        .and_then(|b| <[u8; 16]>::try_from(b).ok())
    {
        return Some(Aci::from_uuid_bytes(aci).into());
    }
    let pni = contact
        .pni
        .as_deref()
        .and_then(|b| <[u8; 16]>::try_from(b).ok())?;
    Some(Pni::from_uuid_bytes(pni).into())
}

/// The name Signal shows: the nickname we gave, the phone's contact name, the name they
/// set in their profile, their username. Never their number.
fn contact_name(contact: &proto::Contact) -> String {
    let join = |given: &str, family: &str| {
        let name = format!("{} {}", given.trim(), family.trim());
        Some(name.trim().to_owned()).filter(|n| !n.is_empty())
    };
    contact
        .nickname
        .as_ref()
        .and_then(|n| join(&n.given, &n.family))
        .or_else(|| join(&contact.system_given_name, &contact.system_family_name))
        .or_else(|| join(&contact.system_nickname, ""))
        .or_else(|| {
            join(
                contact.profile_given_name.as_deref().unwrap_or_default(),
                contact.profile_family_name.as_deref().unwrap_or_default(),
            )
        })
        .or_else(|| contact.username.as_deref().and_then(|u| join(u, "")))
        .unwrap_or_else(|| UNKNOWN_CONTACT.to_owned())
}

fn group_title(snapshot: Option<&proto::GroupSnapshot>) -> String {
    use proto::group_attribute_blob::Content;
    snapshot
        .and_then(|s| s.title.as_ref())
        .and_then(|t| match &t.content {
            Some(Content::Title(title)) => Some(title.trim().to_owned()),
            _ => None,
        })
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| UNNAMED_GROUP.to_owned())
}

/// The furthest any recipient got, as the timeline shows one tick state for a message.
fn send_status(statuses: &[proto::SendStatus]) -> Option<MessageStatus> {
    use proto::send_status::Delivery;
    let rank = |status: MessageStatus| match status {
        MessageStatus::Failed => 0,
        MessageStatus::Sending => 1,
        MessageStatus::Sent => 2,
        MessageStatus::Delivered => 3,
        MessageStatus::Read => 4,
    };
    statuses
        .iter()
        .filter_map(|s| match s.delivery {
            None | Some(Delivery::Pending(_)) => Some(MessageStatus::Sending),
            Some(Delivery::Sent(_)) => Some(MessageStatus::Sent),
            Some(Delivery::Delivered(_)) => Some(MessageStatus::Delivered),
            Some(Delivery::Read(_) | Delivery::Viewed(_)) => Some(MessageStatus::Read),
            Some(Delivery::Failed(_)) => Some(MessageStatus::Failed),
            Some(Delivery::Skipped(_)) => None,
        })
        .max_by_key(|s| rank(*s))
}

fn attachment(
    attachment: &proto::MessageAttachment,
    files: Option<&Path>,
) -> Option<NewAttachment> {
    /// `MessageAttachment.Flag.VOICE_MESSAGE` and `GIF` (not the pointer's bit values).
    const VOICE_MESSAGE: i32 = 1;
    const GIF: i32 = 3;
    let mut found = file_attachment(
        attachment.pointer.as_ref()?,
        attachment.flag == VOICE_MESSAGE,
        files,
    )?;
    found.gif = attachment.flag == GIF;
    Some(found)
}

/// A `FilePointer` as an attachment to save: a message's, or a sticker's image. `files`
/// is an on-device backup's media folder, when importing one.
fn file_attachment(
    pointer: &proto::FilePointer,
    voice_note: bool,
    files: Option<&Path>,
) -> Option<NewAttachment> {
    let content_type = pointer
        .content_type
        .clone()
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| "application/octet-stream".to_owned());
    // File names only for files: phones can put metadata in them (#61).
    let is_media = voice_note
        || ["image/", "video/", "audio/"]
            .iter()
            .any(|p| content_type.starts_with(p));
    let stored = pointer
        .locator_info
        .as_ref()
        .and_then(|l| stored_pointer(l, pointer, &content_type, files))
        .map(|p| p.to_bytes());
    Some(NewAttachment {
        size_bytes: pointer
            .locator_info
            .as_ref()
            .map_or(0, |l| u64::from(l.size)),
        width: pointer.width.filter(|w| *w > 0),
        height: pointer.height.filter(|h| *h > 0),
        blurhash: pointer.blur_hash.clone().filter(|b| !b.is_empty()),
        file_name: if is_media {
            None
        } else {
            pointer.file_name.clone().filter(|n| !n.is_empty())
        },
        voice_note,
        gif: false,
        content_type,
        state: AttachmentState::NotDownloaded,
        pointer: stored,
    })
}

/// Where copies of the attachment are and how to check and decrypt them: a transit-CDN
/// copy, and (from an on-device backup) a file in its media folder. `None` if there is
/// neither, no key, or nothing to check the bytes against.
fn stored_pointer(
    locator: &proto::LocatorInfo,
    file: &proto::FilePointer,
    content_type: &str,
    files: Option<&Path>,
) -> Option<StoredPointer> {
    let local = files.and_then(|files| local_copy(locator, files));
    let cdn = cdn_pointer(locator, file, content_type);
    if cdn.is_none() && local.is_none() {
        return None;
    }
    let (local_file, local_key) = local.unzip();
    Some(StoredPointer {
        local_file,
        local_key,
        ..cdn.unwrap_or_else(|| StoredPointer {
            pointer: None,
            plaintext_hash: match &locator.integrity_check {
                Some(proto::IntegrityCheck::PlaintextHash(hash)) => Some(hash.clone()),
                _ => None,
            },
            ..StoredPointer::default()
        })
    })
}

/// An on-device backup's copy of the attachment, if the backup has it: the file in
/// `files` named `hex(sha256(plaintextHash || localKey))` (Signal-Desktop
/// `getLocalBackupFileName`), in a folder named by its first two characters, and its
/// key. Its plaintext hash checks it when it is read.
fn local_copy(locator: &proto::LocatorInfo, files: &Path) -> Option<(String, Vec<u8>)> {
    use sha2::Digest as _;
    let key = locator.local_key.as_ref().filter(|k| k.len() == 64)?;
    let Some(proto::IntegrityCheck::PlaintextHash(hash)) = &locator.integrity_check else {
        return None;
    };
    if hash.is_empty() {
        return None;
    }
    let mut digest = sha2::Sha256::new();
    digest.update(hash);
    digest.update(key);
    let name: String = digest
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let path = files.join(name.get(..2)?).join(&name);
    // Only one the backup has: one it left out would show as downloadable, then fail.
    std::fs::metadata(&path)
        .is_ok_and(|m| m.is_file())
        .then(|| (path.display().to_string(), key.clone()))
}

/// Where a transit-CDN copy of the attachment is; `None` without one, a key, or
/// something to check the bytes against.
fn cdn_pointer(
    locator: &proto::LocatorInfo,
    file: &proto::FilePointer,
    content_type: &str,
) -> Option<StoredPointer> {
    let cdn_key = locator.transit_cdn_key.clone().filter(|k| !k.is_empty())?;
    let cdn_number = locator.transit_cdn_number?;
    if locator.key.len() != 64 {
        return None;
    }
    let (digest, plaintext_hash) = match &locator.integrity_check {
        Some(proto::IntegrityCheck::PlaintextHash(hash)) if !hash.is_empty() => {
            (None, Some(hash.clone()))
        }
        Some(proto::IntegrityCheck::EncryptedDigest(digest)) if !digest.is_empty() => {
            (Some(digest.clone()), None)
        }
        _ => return None,
    };
    Some(StoredPointer {
        pointer: Some(AttachmentPointer {
            attachment_identifier: Some(AttachmentIdentifier::CdnKey(cdn_key)),
            cdn_number: Some(cdn_number),
            content_type: Some(content_type.to_owned()),
            key: Some(locator.key.clone()),
            size: Some(locator.size),
            digest,
            // Kept as a live message keeps them, so a video imported now can stream once
            // Lunfa can (#238). Both or neither: one is no use without the other.
            incremental_mac: file.incremental_mac.clone().filter(|mac| {
                !mac.is_empty() && file.incremental_mac_chunk_size.is_some_and(|s| s > 0)
            }),
            chunk_size: file
                .incremental_mac_chunk_size
                .filter(|s| *s > 0 && file.incremental_mac.as_ref().is_some_and(|m| !m.is_empty())),
            ..AttachmentPointer::default()
        }),
        plaintext_hash,
        ..StoredPointer::default()
    })
}

/// The subset of `Backups.proto` the importer reads, with libsignal's field numbers
/// (`rust/message-backup/src/proto/backup.proto` at the pinned rev). Fields not listed,
/// such as `Contact.e164`, are skipped by prost without being read.
mod proto {
    #[derive(Clone, PartialEq, prost::Message)]
    pub(super) struct Opaque {}

    #[derive(Clone, PartialEq, prost::Message)]
    pub(super) struct Frame {
        #[prost(oneof = "frame::Item", tags = "2, 3, 4")]
        pub(super) item: Option<frame::Item>,
    }

    pub(super) mod frame {
        #[derive(Clone, PartialEq, prost::Oneof)]
        pub(in super::super) enum Item {
            #[prost(message, tag = "2")]
            Recipient(super::Recipient),
            #[prost(message, tag = "3")]
            Chat(super::Chat),
            #[prost(message, tag = "4")]
            ChatItem(super::ChatItem),
        }
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub(super) struct Recipient {
        #[prost(uint64, tag = "1")]
        pub(super) id: u64,
        #[prost(oneof = "recipient::Destination", tags = "2, 3, 5")]
        pub(super) destination: Option<recipient::Destination>,
    }

    pub(super) mod recipient {
        #[derive(Clone, PartialEq, prost::Oneof)]
        pub(in super::super) enum Destination {
            #[prost(message, tag = "2")]
            Contact(super::Contact),
            #[prost(message, tag = "3")]
            Group(super::Group),
            #[prost(message, tag = "5")]
            SelfRecipient(super::Opaque),
        }
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub(super) struct Name {
        #[prost(string, tag = "1")]
        pub(super) given: String,
        #[prost(string, tag = "2")]
        pub(super) family: String,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub(super) struct Contact {
        #[prost(bytes = "vec", optional, tag = "1")]
        pub(super) aci: Option<Vec<u8>>,
        #[prost(bytes = "vec", optional, tag = "2")]
        pub(super) pni: Option<Vec<u8>>,
        #[prost(string, optional, tag = "3")]
        pub(super) username: Option<String>,
        #[prost(bool, tag = "5")]
        pub(super) blocked: bool,
        #[prost(bool, tag = "10")]
        pub(super) profile_sharing: bool,
        #[prost(string, optional, tag = "11")]
        pub(super) profile_given_name: Option<String>,
        #[prost(string, optional, tag = "12")]
        pub(super) profile_family_name: Option<String>,
        #[prost(message, optional, tag = "16")]
        pub(super) nickname: Option<Name>,
        #[prost(string, tag = "18")]
        pub(super) system_given_name: String,
        #[prost(string, tag = "19")]
        pub(super) system_family_name: String,
        #[prost(string, tag = "20")]
        pub(super) system_nickname: String,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub(super) struct Group {
        #[prost(bytes = "vec", tag = "1")]
        pub(super) master_key: Vec<u8>,
        #[prost(message, optional, tag = "5")]
        pub(super) snapshot: Option<GroupSnapshot>,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub(super) struct GroupSnapshot {
        #[prost(message, optional, tag = "2")]
        pub(super) title: Option<GroupAttributeBlob>,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub(super) struct GroupAttributeBlob {
        #[prost(oneof = "group_attribute_blob::Content", tags = "1")]
        pub(super) content: Option<group_attribute_blob::Content>,
    }

    pub(super) mod group_attribute_blob {
        #[derive(Clone, PartialEq, prost::Oneof)]
        pub(in super::super) enum Content {
            #[prost(string, tag = "1")]
            Title(String),
        }
    }

    /// `ChatUpdateMessage`: only its `individualCall` (tag 7) and `groupCall` (tag 8)
    /// are read; the other updates are skipped.
    #[derive(Clone, PartialEq, prost::Message)]
    pub(super) struct ChatUpdateMessage {
        #[prost(message, optional, tag = "7")]
        pub(super) individual_call: Option<IndividualCall>,
        #[prost(message, optional, tag = "8")]
        pub(super) group_call: Option<GroupCall>,
    }

    /// `GroupCall`, with its state as a number (see `GroupCall::text`).
    #[derive(Clone, PartialEq, prost::Message)]
    pub(super) struct GroupCall {
        #[prost(int32, tag = "2")]
        pub(super) state: i32,
        #[prost(uint64, optional, tag = "3")]
        pub(super) ringer_recipient_id: Option<u64>,
        #[prost(uint64, optional, tag = "4")]
        pub(super) started_call_recipient_id: Option<u64>,
        #[prost(uint64, tag = "5")]
        pub(super) started_call_timestamp: u64,
    }

    /// `DirectStoryReplyMessage`: a reply, in a 1:1 chat, to the other person's story or
    /// ours. Its story isn't named (`storySentTimestamp` is reserved).
    #[derive(Clone, PartialEq, prost::Message)]
    pub(super) struct DirectStoryReplyMessage {
        #[prost(oneof = "direct_story_reply_message::Reply", tags = "1, 2")]
        pub(super) reply: Option<direct_story_reply_message::Reply>,
        #[prost(message, repeated, tag = "3")]
        pub(super) reactions: Vec<Reaction>,
    }

    pub(super) mod direct_story_reply_message {
        #[derive(Clone, PartialEq, prost::Oneof)]
        pub(in super::super) enum Reply {
            #[prost(message, tag = "1")]
            TextReply(super::TextReply),
            #[prost(string, tag = "2")]
            Emoji(String),
        }
    }

    /// `DirectStoryReplyMessage.TextReply`: its `longText` file isn't read.
    #[derive(Clone, PartialEq, prost::Message)]
    pub(super) struct TextReply {
        #[prost(message, optional, tag = "1")]
        pub(super) text: Option<Text>,
    }

    /// `IndividualCall`, with its enums as numbers (see `IndividualCall::text`).
    #[derive(Clone, PartialEq, prost::Message)]
    pub(super) struct IndividualCall {
        #[prost(int32, tag = "2")]
        pub(super) r#type: i32,
        #[prost(int32, tag = "3")]
        pub(super) direction: i32,
        #[prost(int32, tag = "4")]
        pub(super) state: i32,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub(super) struct Chat {
        #[prost(uint64, tag = "1")]
        pub(super) id: u64,
        #[prost(uint64, tag = "2")]
        pub(super) recipient_id: u64,
        /// Until when it's muted (ms since the epoch); `i64::MAX` for "always".
        #[prost(uint64, optional, tag = "6")]
        pub(super) mute_until_ms: Option<u64>,
        /// Its disappearing-message timer, in ms; not set or 0 for off.
        #[prost(uint64, optional, tag = "5")]
        pub(super) expiration_timer_ms: Option<u64>,
        /// Signal's version of that timer (#38).
        #[prost(uint32, tag = "10")]
        pub(super) expire_timer_version: u32,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub(super) struct ChatItem {
        #[prost(uint64, tag = "1")]
        pub(super) chat_id: u64,
        #[prost(uint64, tag = "2")]
        pub(super) author_id: u64,
        #[prost(uint64, tag = "3")]
        pub(super) date_sent: u64,
        #[prost(uint64, optional, tag = "5")]
        pub(super) expires_in_ms: Option<u64>,
        /// Earlier versions of an edited message, oldest first. The item itself is the
        /// newest, with the newest edit's `date_sent`; the first revision's `date_sent`
        /// is the message's identity (as libsignal's `incoming-message-with-edits`
        /// test case shows).
        #[prost(message, repeated, tag = "6")]
        pub(super) revisions: Vec<ChatItem>,
        #[prost(bool, tag = "7")]
        pub(super) sms: bool,
        #[prost(oneof = "chat_item::Direction", tags = "8, 9, 10")]
        pub(super) direction: Option<chat_item::Direction>,
        #[prost(
            oneof = "chat_item::Item",
            tags = "11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 22"
        )]
        pub(super) item: Option<chat_item::Item>,
    }

    pub(super) mod chat_item {
        #[derive(Clone, PartialEq, prost::Oneof)]
        pub(in super::super) enum Direction {
            #[prost(message, tag = "8")]
            Incoming(super::IncomingDetails),
            #[prost(message, tag = "9")]
            Outgoing(super::OutgoingDetails),
            #[prost(message, tag = "10")]
            Directionless(super::Opaque),
        }

        #[derive(Clone, PartialEq, prost::Oneof)]
        pub(in super::super) enum Item {
            #[prost(message, tag = "11")]
            StandardMessage(super::StandardMessage),
            #[prost(message, tag = "12")]
            ContactMessage(super::Opaque),
            #[prost(message, tag = "13")]
            StickerMessage(super::StickerMessage),
            #[prost(message, tag = "14")]
            RemoteDeletedMessage(super::Opaque),
            #[prost(message, tag = "15")]
            UpdateMessage(super::ChatUpdateMessage),
            #[prost(message, tag = "16")]
            PaymentNotification(super::Opaque),
            #[prost(message, tag = "17")]
            GiftBadge(super::Opaque),
            #[prost(message, tag = "18")]
            ViewOnceMessage(super::Opaque),
            #[prost(message, tag = "19")]
            DirectStoryReplyMessage(super::DirectStoryReplyMessage),
            #[prost(message, tag = "20")]
            Poll(super::Opaque),
            #[prost(message, tag = "22")]
            AdminDeletedMessage(super::Opaque),
        }
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub(super) struct IncomingDetails {
        #[prost(uint64, tag = "1")]
        pub(super) date_received: u64,
        #[prost(bool, tag = "3")]
        pub(super) read: bool,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub(super) struct OutgoingDetails {
        #[prost(message, repeated, tag = "1")]
        pub(super) send_status: Vec<SendStatus>,
        #[prost(uint64, tag = "2")]
        pub(super) date_received: u64,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub(super) struct SendStatus {
        #[prost(oneof = "send_status::Delivery", tags = "3, 4, 5, 6, 7, 8, 9")]
        pub(super) delivery: Option<send_status::Delivery>,
    }

    pub(super) mod send_status {
        #[derive(Clone, PartialEq, prost::Oneof)]
        pub(in super::super) enum Delivery {
            #[prost(message, tag = "3")]
            Pending(super::Opaque),
            #[prost(message, tag = "4")]
            Sent(super::Opaque),
            #[prost(message, tag = "5")]
            Delivered(super::Opaque),
            #[prost(message, tag = "6")]
            Read(super::Opaque),
            #[prost(message, tag = "7")]
            Viewed(super::Opaque),
            #[prost(message, tag = "8")]
            Skipped(super::Opaque),
            #[prost(message, tag = "9")]
            Failed(super::Opaque),
        }
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub(super) struct StandardMessage {
        #[prost(message, optional, tag = "1")]
        pub(super) quote: Option<Quote>,
        #[prost(message, optional, tag = "2")]
        pub(super) text: Option<Text>,
        #[prost(message, repeated, tag = "3")]
        pub(super) attachments: Vec<MessageAttachment>,
        #[prost(message, repeated, tag = "6")]
        pub(super) reactions: Vec<Reaction>,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub(super) struct StickerMessage {
        #[prost(message, optional, tag = "1")]
        pub(super) sticker: Option<Sticker>,
        #[prost(message, repeated, tag = "2")]
        pub(super) reactions: Vec<Reaction>,
    }

    /// Only the emoji: the pack and the image (`data`, a `FilePointer`) come with #32.
    #[derive(Clone, PartialEq, prost::Message)]
    pub(super) struct Sticker {
        #[prost(string, optional, tag = "4")]
        pub(super) emoji: Option<String>,
        /// The sticker's image.
        #[prost(message, optional, tag = "5")]
        pub(super) data: Option<FilePointer>,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub(super) struct Text {
        #[prost(string, tag = "1")]
        pub(super) body: String,
        #[prost(message, repeated, tag = "2")]
        pub(super) body_ranges: Vec<BodyRange>,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub(super) struct Quote {
        #[prost(uint64, optional, tag = "1")]
        pub(super) target_sent_timestamp: Option<u64>,
        #[prost(uint64, tag = "2")]
        pub(super) author_id: u64,
        #[prost(message, optional, tag = "3")]
        pub(super) text: Option<Text>,
        #[prost(message, repeated, tag = "4")]
        pub(super) attachments: Vec<Opaque>,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub(super) struct BodyRange {
        #[prost(uint32, tag = "1")]
        pub(super) start: u32,
        #[prost(uint32, tag = "2")]
        pub(super) length: u32,
        #[prost(oneof = "body_range::AssociatedValue", tags = "3, 4")]
        pub(super) associated_value: Option<body_range::AssociatedValue>,
    }

    pub(super) mod body_range {
        #[derive(Clone, PartialEq, prost::Oneof)]
        pub(in super::super) enum AssociatedValue {
            #[prost(bytes, tag = "3")]
            MentionAci(Vec<u8>),
            #[prost(int32, tag = "4")]
            Style(i32),
        }
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub(super) struct Reaction {
        #[prost(string, tag = "1")]
        pub(super) emoji: String,
        #[prost(uint64, tag = "2")]
        pub(super) author_id: u64,
        #[prost(uint64, tag = "3")]
        pub(super) sent_timestamp: u64,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub(super) struct MessageAttachment {
        #[prost(message, optional, tag = "1")]
        pub(super) pointer: Option<FilePointer>,
        #[prost(int32, tag = "2")]
        pub(super) flag: i32,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub(super) struct FilePointer {
        #[prost(string, optional, tag = "4")]
        pub(super) content_type: Option<String>,
        /// What lets a video play while it downloads (#238): MACs over each
        /// `incremental_mac_chunk_size` bytes. Kept, never checked here.
        #[prost(bytes = "vec", optional, tag = "5")]
        pub(super) incremental_mac: Option<Vec<u8>>,
        #[prost(uint32, optional, tag = "6")]
        pub(super) incremental_mac_chunk_size: Option<u32>,
        #[prost(string, optional, tag = "7")]
        pub(super) file_name: Option<String>,
        #[prost(uint32, optional, tag = "8")]
        pub(super) width: Option<u32>,
        #[prost(uint32, optional, tag = "9")]
        pub(super) height: Option<u32>,
        #[prost(string, optional, tag = "11")]
        pub(super) blur_hash: Option<String>,
        #[prost(message, optional, tag = "13")]
        pub(super) locator_info: Option<LocatorInfo>,
    }

    /// Holds the attachment's key and CDN location: never logged.
    #[derive(Clone, PartialEq, prost::Message)]
    #[prost(skip_debug)]
    pub(super) struct LocatorInfo {
        #[prost(bytes = "vec", tag = "1")]
        pub(super) key: Vec<u8>,
        #[prost(oneof = "IntegrityCheck", tags = "10, 11")]
        pub(super) integrity_check: Option<IntegrityCheck>,
        #[prost(uint32, tag = "3")]
        pub(super) size: u32,
        #[prost(string, optional, tag = "4")]
        pub(super) transit_cdn_key: Option<String>,
        #[prost(uint32, optional, tag = "5")]
        pub(super) transit_cdn_number: Option<u32>,
        /// An on-device backup's own key for its copy of the file.
        #[prost(bytes = "vec", optional, tag = "9")]
        pub(super) local_key: Option<Vec<u8>>,
    }

    impl std::fmt::Debug for LocatorInfo {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("LocatorInfo")
                .field("size", &self.size)
                .finish_non_exhaustive()
        }
    }

    /// `LocatorInfo.integrityCheck`.
    #[derive(Clone, PartialEq, prost::Oneof)]
    #[prost(skip_debug)]
    pub(super) enum IntegrityCheck {
        #[prost(bytes, tag = "10")]
        PlaintextHash(Vec<u8>),
        #[prost(bytes, tag = "11")]
        EncryptedDigest(Vec<u8>),
    }

    impl std::fmt::Debug for IntegrityCheck {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("IntegrityCheck")
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
