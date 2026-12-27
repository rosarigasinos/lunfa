//! The part of `Backups.proto` a backup made by Lunfa writes, with libsignal's field
//! numbers (`rust/message-backup/src/proto/backup.proto` at the pinned rev, AGPL-3.0-only,
//! Signal Messenger, LLC). Write-only: the importer has its own lenient subset
//! (`src/import.rs`), and libsignal's validator reads every backup back
//! (`src/backup/write.rs`), so a wrong number here fails a test, not a phone.

/// `BackupInfo`: the first thing in the frame stream.
#[derive(Clone, PartialEq, prost::Message)]
#[prost(skip_debug)]
pub(super) struct BackupInfo {
    #[prost(uint64, tag = "1")]
    pub(super) version: u64,
    #[prost(uint64, tag = "2")]
    pub(super) backup_time_ms: u64,
    /// The account's media root backup key: never logged.
    #[prost(bytes = "vec", tag = "3")]
    pub(super) media_root_backup_key: Vec<u8>,
    #[prost(string, tag = "4")]
    pub(super) current_app_version: String,
    #[prost(string, tag = "5")]
    pub(super) first_app_version: String,
}

impl std::fmt::Debug for BackupInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BackupInfo")
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, PartialEq, prost::Message)]
pub(super) struct Frame {
    #[prost(oneof = "frame::Item", tags = "1, 2, 3, 4, 8")]
    pub(super) item: Option<frame::Item>,
}

pub(super) mod frame {
    #[derive(Clone, PartialEq, prost::Oneof)]
    pub(in super::super) enum Item {
        #[prost(message, tag = "1")]
        Account(super::AccountData),
        #[prost(message, tag = "2")]
        Recipient(super::Recipient),
        #[prost(message, tag = "3")]
        Chat(super::Chat),
        #[prost(message, tag = "4")]
        ChatItem(super::ChatItem),
        #[prost(message, tag = "8")]
        ChatFolder(super::ChatFolder),
    }
}

/// `AccountData`. Holds the profile key: not logged.
#[derive(Clone, PartialEq, prost::Message)]
#[prost(skip_debug)]
pub(super) struct AccountData {
    #[prost(bytes = "vec", tag = "1")]
    pub(super) profile_key: Vec<u8>,
    #[prost(string, tag = "4")]
    pub(super) given_name: String,
    #[prost(string, tag = "5")]
    pub(super) family_name: String,
    #[prost(message, optional, tag = "9")]
    pub(super) account_settings: Option<AccountSettings>,
}

impl std::fmt::Debug for AccountData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AccountData(..)")
    }
}

/// `AccountData.AccountSettings`: the enums are numbers, and none may be `UNKNOWN`.
#[derive(Clone, PartialEq, prost::Message)]
pub(super) struct AccountSettings {
    #[prost(bool, tag = "1")]
    pub(super) read_receipts: bool,
    #[prost(bool, tag = "2")]
    pub(super) sealed_sender_indicators: bool,
    #[prost(bool, tag = "3")]
    pub(super) typing_indicators: bool,
    #[prost(bool, tag = "4")]
    pub(super) link_previews: bool,
    #[prost(bool, tag = "13")]
    pub(super) stories_disabled: bool,
    #[prost(bool, optional, tag = "14")]
    pub(super) story_view_receipts_enabled: Option<bool>,
    /// `PhoneNumberSharingMode`: 1 everybody, 2 nobody.
    #[prost(int32, tag = "17")]
    pub(super) phone_number_sharing_mode: i32,
    /// `SentMediaQuality`: 1 standard.
    #[prost(int32, tag = "23")]
    pub(super) default_sent_media_quality: i32,
    #[prost(message, optional, tag = "24")]
    pub(super) auto_download_settings: Option<AutoDownloadSettings>,
    /// `AppTheme`: 1 system.
    #[prost(int32, tag = "28")]
    pub(super) app_theme: i32,
    /// `CallsUseLessDataSetting`: 1 never.
    #[prost(int32, tag = "29")]
    pub(super) calls_use_less_data_setting: i32,
    /// `UnreadBadgeType`: 1 unread messages.
    #[prost(int32, tag = "33")]
    pub(super) unread_badge_type: i32,
}

/// `AccountData.AutoDownloadSettings`: 1 never, 2 Wi-Fi, 3 Wi-Fi and cellular.
#[derive(Clone, PartialEq, prost::Message)]
pub(super) struct AutoDownloadSettings {
    #[prost(int32, tag = "1")]
    pub(super) images: i32,
    #[prost(int32, tag = "2")]
    pub(super) audio: i32,
    #[prost(int32, tag = "3")]
    pub(super) video: i32,
    #[prost(int32, tag = "4")]
    pub(super) documents: i32,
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
        SelfRecipient(super::Empty),
    }
}

/// A message with no fields: `Self`, `Registered`, the send states, and the like.
#[derive(Clone, PartialEq, prost::Message)]
pub(super) struct Empty {}

/// `Contact`. Holds a profile key and a phone number: not logged.
#[derive(Clone, PartialEq, prost::Message)]
#[prost(skip_debug)]
pub(super) struct Contact {
    #[prost(bytes = "vec", optional, tag = "1")]
    pub(super) aci: Option<Vec<u8>>,
    #[prost(uint64, optional, tag = "4")]
    pub(super) e164: Option<u64>,
    #[prost(bool, tag = "5")]
    pub(super) blocked: bool,
    /// `Registered`, so the phone treats them as on Signal.
    #[prost(message, optional, tag = "7")]
    pub(super) registered: Option<Empty>,
    #[prost(bytes = "vec", optional, tag = "9")]
    pub(super) profile_key: Option<Vec<u8>>,
    #[prost(bool, tag = "10")]
    pub(super) profile_sharing: bool,
    #[prost(string, optional, tag = "11")]
    pub(super) profile_given_name: Option<String>,
}

impl std::fmt::Debug for Contact {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Contact(..)")
    }
}

/// `Group`. Holds the group's master key: not logged.
#[derive(Clone, PartialEq, prost::Message)]
#[prost(skip_debug)]
pub(crate) struct Group {
    #[prost(bytes = "vec", tag = "1")]
    pub(super) master_key: Vec<u8>,
    #[prost(bool, tag = "2")]
    pub(super) whitelisted: bool,
    #[prost(message, optional, tag = "5")]
    pub(super) snapshot: Option<GroupSnapshot>,
    #[prost(bool, tag = "6")]
    pub(super) blocked: bool,
}

impl std::fmt::Debug for Group {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Group(..)")
    }
}

#[derive(Clone, PartialEq, prost::Message)]
pub(super) struct GroupSnapshot {
    #[prost(message, optional, tag = "2")]
    pub(super) title: Option<GroupAttributeBlob>,
    #[prost(message, optional, tag = "11")]
    pub(super) description: Option<GroupAttributeBlob>,
    #[prost(message, optional, tag = "4")]
    pub(super) disappearing_messages_timer: Option<GroupAttributeBlob>,
    #[prost(message, optional, tag = "5")]
    pub(super) access_control: Option<AccessControl>,
    #[prost(uint32, tag = "6")]
    pub(super) version: u32,
    #[prost(message, repeated, tag = "7")]
    pub(super) members: Vec<Member>,
    #[prost(message, repeated, tag = "8")]
    pub(super) members_pending_profile_key: Vec<MemberPendingProfileKey>,
    #[prost(message, repeated, tag = "9")]
    pub(super) members_pending_admin_approval: Vec<MemberPendingAdminApproval>,
    #[prost(bytes = "vec", tag = "10")]
    pub(super) invite_link_password: Vec<u8>,
    #[prost(bool, tag = "12")]
    pub(super) announcements_only: bool,
}

#[derive(Clone, PartialEq, prost::Message)]
pub(super) struct GroupAttributeBlob {
    #[prost(oneof = "group_attribute_blob::Content", tags = "1, 3, 4")]
    pub(super) content: Option<group_attribute_blob::Content>,
}

pub(super) mod group_attribute_blob {
    #[derive(Clone, PartialEq, prost::Oneof)]
    pub(in super::super) enum Content {
        #[prost(string, tag = "1")]
        Title(String),
        #[prost(uint32, tag = "3")]
        DisappearingMessagesDuration(u32),
        #[prost(string, tag = "4")]
        DescriptionText(String),
    }
}

/// `Group.AccessControl`: 1 any, 2 member, 3 administrator, 4 unsatisfiable.
#[derive(Clone, PartialEq, prost::Message)]
pub(super) struct AccessControl {
    #[prost(int32, tag = "1")]
    pub(super) attributes: i32,
    #[prost(int32, tag = "2")]
    pub(super) members: i32,
    #[prost(int32, tag = "3")]
    pub(super) add_from_invite_link: i32,
    #[prost(int32, tag = "4")]
    pub(super) member_label: i32,
}

/// `Group.Member`. `role`: 1 default, 2 administrator.
#[derive(Clone, PartialEq, prost::Message)]
pub(super) struct Member {
    #[prost(bytes = "vec", tag = "1")]
    pub(super) user_id: Vec<u8>,
    #[prost(int32, tag = "2")]
    pub(super) role: i32,
    #[prost(uint32, tag = "5")]
    pub(super) joined_at_version: u32,
    #[prost(string, tag = "6")]
    pub(super) label_emoji: String,
    #[prost(string, tag = "7")]
    pub(super) label_string: String,
}

#[derive(Clone, PartialEq, prost::Message)]
pub(super) struct MemberPendingProfileKey {
    #[prost(message, optional, tag = "1")]
    pub(super) member: Option<Member>,
    #[prost(bytes = "vec", tag = "2")]
    pub(super) added_by_user_id: Vec<u8>,
    #[prost(uint64, tag = "3")]
    pub(super) timestamp: u64,
}

#[derive(Clone, PartialEq, prost::Message)]
pub(super) struct MemberPendingAdminApproval {
    #[prost(bytes = "vec", tag = "1")]
    pub(super) user_id: Vec<u8>,
    #[prost(uint64, tag = "4")]
    pub(super) timestamp: u64,
}

#[derive(Clone, PartialEq, prost::Message)]
pub(super) struct Chat {
    #[prost(uint64, tag = "1")]
    pub(super) id: u64,
    #[prost(uint64, tag = "2")]
    pub(super) recipient_id: u64,
    #[prost(uint64, optional, tag = "5")]
    pub(super) expiration_timer_ms: Option<u64>,
    #[prost(uint64, optional, tag = "6")]
    pub(super) mute_until_ms: Option<u64>,
    #[prost(uint32, tag = "10")]
    pub(super) expire_timer_version: u32,
}

/// `ChatItem`. Holds message text: not logged.
#[derive(Clone, PartialEq, prost::Message)]
#[prost(skip_debug)]
pub(super) struct ChatItem {
    #[prost(uint64, tag = "1")]
    pub(super) chat_id: u64,
    #[prost(uint64, tag = "2")]
    pub(super) author_id: u64,
    #[prost(uint64, tag = "3")]
    pub(super) date_sent: u64,
    #[prost(uint64, optional, tag = "4")]
    pub(super) expire_start_date: Option<u64>,
    #[prost(uint64, optional, tag = "5")]
    pub(super) expires_in_ms: Option<u64>,
    #[prost(oneof = "chat_item::Direction", tags = "8, 9")]
    pub(super) direction: Option<chat_item::Direction>,
    #[prost(oneof = "chat_item::Item", tags = "11, 14")]
    pub(super) item: Option<chat_item::Item>,
}

impl std::fmt::Debug for ChatItem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChatItem")
            .field("date_sent", &self.date_sent)
            .finish_non_exhaustive()
    }
}

pub(super) mod chat_item {
    #[derive(Clone, PartialEq, prost::Oneof)]
    pub(in super::super) enum Direction {
        #[prost(message, tag = "8")]
        Incoming(super::IncomingDetails),
        #[prost(message, tag = "9")]
        Outgoing(super::OutgoingDetails),
    }

    #[derive(Clone, PartialEq, prost::Oneof)]
    pub(in super::super) enum Item {
        #[prost(message, tag = "11")]
        StandardMessage(super::StandardMessage),
        #[prost(message, tag = "14")]
        RemoteDeletedMessage(super::Empty),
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
    #[prost(uint64, tag = "1")]
    pub(super) recipient_id: u64,
    #[prost(uint64, tag = "2")]
    pub(super) timestamp: u64,
    #[prost(oneof = "send_status::Delivery", tags = "3, 4, 5, 6, 9")]
    pub(super) delivery: Option<send_status::Delivery>,
}

pub(super) mod send_status {
    #[derive(Clone, PartialEq, prost::Oneof)]
    pub(in super::super) enum Delivery {
        #[prost(message, tag = "3")]
        Pending(super::Empty),
        #[prost(message, tag = "4")]
        Sent(super::Empty),
        #[prost(message, tag = "5")]
        Delivered(super::Empty),
        #[prost(message, tag = "6")]
        Read(super::Empty),
        #[prost(message, tag = "9")]
        Failed(super::Empty),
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

/// `MessageAttachment`: one photo or file of a message.
#[derive(Clone, PartialEq, prost::Message)]
pub(super) struct MessageAttachment {
    #[prost(message, optional, tag = "1")]
    pub(super) pointer: Option<FilePointer>,
    /// `Flag`: 0 none, 1 voice message.
    #[prost(int32, tag = "2")]
    pub(super) flag: i32,
    #[prost(bool, tag = "3")]
    pub(super) was_downloaded: bool,
}

/// `MessageAttachment.Flag.VOICE_MESSAGE`.
pub(super) const VOICE_MESSAGE: i32 = 1;

/// `MessageAttachment.Flag.GIF`.
pub(super) const GIF: i32 = 3;

/// `FilePointer`: what a photo or file is and where its bytes are.
#[derive(Clone, PartialEq, prost::Message)]
pub(super) struct FilePointer {
    #[prost(string, optional, tag = "4")]
    pub(super) content_type: Option<String>,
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

/// `FilePointer.LocatorInfo`. Holds the file's keys: not logged. All empty means Signal
/// has no copy of it ("invalid").
#[derive(Clone, PartialEq, prost::Message)]
#[prost(skip_debug)]
pub(super) struct LocatorInfo {
    #[prost(bytes = "vec", tag = "1")]
    pub(super) key: Vec<u8>,
    #[prost(uint32, tag = "3")]
    pub(super) size: u32,
    #[prost(string, optional, tag = "4")]
    pub(super) transit_cdn_key: Option<String>,
    #[prost(uint32, optional, tag = "5")]
    pub(super) transit_cdn_number: Option<u32>,
    /// The key of the backup's own copy, in its `files/` folder.
    #[prost(bytes = "vec", optional, tag = "9")]
    pub(super) local_key: Option<Vec<u8>>,
    #[prost(oneof = "locator_info::IntegrityCheck", tags = "10, 11")]
    pub(super) integrity_check: Option<locator_info::IntegrityCheck>,
}

impl std::fmt::Debug for LocatorInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocatorInfo")
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

pub(super) mod locator_info {
    #[derive(Clone, PartialEq, prost::Oneof)]
    pub(in super::super) enum IntegrityCheck {
        /// SHA-256 of the plaintext: set once the file was read whole.
        #[prost(bytes = "vec", tag = "10")]
        PlaintextHash(Vec<u8>),
        /// The sender's digest of the encrypted transit file.
        #[prost(bytes = "vec", tag = "11")]
        EncryptedDigest(Vec<u8>),
    }
}

#[derive(Clone, PartialEq, prost::Message)]
pub(super) struct Text {
    #[prost(string, tag = "1")]
    pub(super) body: String,
    #[prost(message, repeated, tag = "2")]
    pub(super) body_ranges: Vec<BodyRange>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub(super) struct BodyRange {
    #[prost(uint32, tag = "1")]
    pub(super) start: u32,
    #[prost(uint32, tag = "2")]
    pub(super) length: u32,
    #[prost(bytes = "vec", optional, tag = "3")]
    pub(super) mention_aci: Option<Vec<u8>>,
}

/// `Quote`. `type`: 1 normal.
#[derive(Clone, PartialEq, prost::Message)]
pub(super) struct Quote {
    #[prost(uint64, optional, tag = "1")]
    pub(super) target_sent_timestamp: Option<u64>,
    #[prost(uint64, tag = "2")]
    pub(super) author_id: u64,
    #[prost(message, optional, tag = "3")]
    pub(super) text: Option<Text>,
    #[prost(message, repeated, tag = "4")]
    pub(super) attachments: Vec<Empty>,
    #[prost(int32, tag = "5")]
    pub(super) r#type: i32,
}

#[derive(Clone, PartialEq, prost::Message)]
pub(super) struct Reaction {
    #[prost(string, tag = "1")]
    pub(super) emoji: String,
    #[prost(uint64, tag = "2")]
    pub(super) author_id: u64,
    #[prost(uint64, tag = "3")]
    pub(super) sent_timestamp: u64,
    #[prost(uint64, tag = "4")]
    pub(super) sort_order: u64,
}

/// `ChatFolder`. `folderType`: 1 the "All chats" folder every backup has.
#[derive(Clone, PartialEq, prost::Message)]
pub(super) struct ChatFolder {
    #[prost(bool, tag = "3")]
    pub(super) show_muted_chats: bool,
    #[prost(bool, tag = "4")]
    pub(super) include_all_individual_chats: bool,
    #[prost(bool, tag = "5")]
    pub(super) include_all_group_chats: bool,
    #[prost(int32, tag = "6")]
    pub(super) folder_type: i32,
    #[prost(bytes = "vec", tag = "9")]
    pub(super) id: Vec<u8>,
}
