//! The core's whole API: [`Command`]s go in, [`Event`]s come out.
//!
//! Every action anyone can take (the Qt UI, `lunfa-cli`, tests, later the MCP server) is a
//! `Command`. There is no other way in. That is what lets an agent or CI check everything
//! the UI can do without clicking (see `AGENTS.md`).
//!
//! Each command gets exactly one answering event carrying the same [`RequestId`]: its
//! [`CommandInfo::reply`] on success, or [`Event::Error`]. Events with no request id are
//! pushed by the core on its own (for example startup progress). Progress events for a
//! running command (such as [`Event::LinkUrl`]) name it in `for_request`; they are not its
//! answer, so their [`Event::request_id`] is `None`.

use serde::{Deserialize, Serialize};
use strum::{EnumDiscriminants, EnumIter, IntoEnumIterator, IntoStaticStr};

use crate::backup::RecoveryKey;
use crate::chat::{
    AttachmentId, AttachmentVariant, ChatId, ChatSummary, Message, MessageId, ScheduleId,
};
use crate::ids::{AccountId, RequestId};
use crate::passphrase::Passphrase;
use crate::schedule::ScheduledSend;
use crate::search::{SEARCH_LIMIT_DEFAULT, SearchChat, SearchHit, SearchKind};
use crate::server::Server;
use crate::telegram::commit::TelegramImportSummary;
use crate::telegram::stage::{StagedChat, TelegramChoice};

/// Version of the JSON command protocol. Bump it when a change would break a script or an
/// agent written against the previous version.
pub const API_VERSION: u32 = 3;

/// Something the core is asked to do.
///
/// On the wire (JSON) the variant name goes in a `type` field, in snake case:
///
/// ```
/// use lunfa_core::{Command, RequestId};
///
/// let cmd: Command = serde_json::from_str(r#"{"type":"ping","request_id":7}"#)?;
/// assert_eq!(cmd, Command::Ping { request_id: RequestId(7) });
/// # Ok::<(), serde_json::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, EnumDiscriminants)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
#[strum_discriminants(
    name(CommandKind),
    derive(Hash, EnumIter, IntoStaticStr, Serialize),
    strum(serialize_all = "snake_case"),
    serde(rename_all = "snake_case")
)]
pub enum Command {
    /// Check that the core is alive and answering.
    Ping {
        /// Echoed back in the answer.
        request_id: RequestId,
    },
    /// Ask for the core's version, protocol version and backend.
    GetInfo {
        /// Echoed back in the answer.
        request_id: RequestId,
    },
    /// Turn the switch that lets a real (production) Signal account link on or off. It is
    /// off until turned on, and kept across runs. Only release builds on production
    /// servers have it: anything else answers `not_allowed`, so tests and agents stay on
    /// staging. The answer is [`Event::ProductionLinkSet`]; [`Event::Info`] says whether
    /// it is on.
    SetProductionLink {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// On lets [`Command::LinkDevice`] link a production account.
        on: bool,
    },
    /// Ask where startup is (keyring, database, connection, ...).
    GetStartupState {
        /// Echoed back in the answer.
        request_id: RequestId,
    },
    /// Run the step startup stopped at again (the Retry button). The answer is
    /// [`Event::StartupState`] as the step starts over, with no failure; progress is
    /// pushed as usual. When startup has not failed it changes nothing and answers the
    /// current state.
    RetryStartup {
        /// Echoed back in the answer.
        request_id: RequestId,
    },
    /// Open the accounts' databases with a passphrase instead of the keyring (the Use
    /// passphrase button), when startup stopped at `keyring` or `open_database`. An
    /// account protected by a passphrase opens with it; a new account gets its key
    /// protected by it (at least [`PASSPHRASE_MIN_CHARS`](crate::passphrase::PASSPHRASE_MIN_CHARS)
    /// characters). The answer is [`Event::StartupState`] as the step starts over, like
    /// [`Command::RetryStartup`]; when startup is not waiting on a key it changes nothing.
    /// The passphrase is never logged or echoed.
    UsePassphrase {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// The passphrase.
        passphrase: Passphrase,
    },
    /// Whether the app lock is on and whether the window is locked. Answered with
    /// [`Event::AppLock`].
    GetAppLock {
        /// Echoed back in the answer.
        request_id: RequestId,
    },
    /// Turns the app lock on (`SPEC.md`, "Storage and secrets"; #44): each account's
    /// database key moves from the keyring into a file protected by `passphrase`
    /// ([`crate::passphrase`]), and the keyring entry is deleted. From then on Lunfa asks
    /// for the passphrase at every start. **A forgotten passphrase means linking again.**
    /// At least [`PASSPHRASE_MIN_CHARS`](crate::passphrase::PASSPHRASE_MIN_CHARS)
    /// characters. When it is already on, the passphrase must open it, and the command
    /// finishes a try that stopped partway (accounts still in the keyring, keyring copies
    /// left) or else changes nothing.
    ///
    /// A key from before 27/12/2026 may also sit in the keyring under its old name,
    /// shared by every data folder (`staging/acc-1/app-db`). The lock is not complete
    /// while it is there: the answer is then `old_key_copies`, with the lock on. Sending
    /// the command again with `remove_old_key_copies` removes each old entry that holds
    /// this folder's key. Any other copy of this data folder made before then stops
    /// opening, so the UI asks first.
    EnableAppLock {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// The new passphrase.
        passphrase: Passphrase,
        /// Also remove the old shared keyring entries that hold this folder's keys.
        #[serde(default)]
        remove_old_key_copies: bool,
    },
    /// Locks the window. Only the window: the core keeps running (receiving, and later
    /// scheduled sends), and its databases stay open. Refused (`not_allowed`) when the
    /// app lock is off.
    LockApp {
        /// Echoed back in the answer.
        request_id: RequestId,
    },
    /// Unlocks the window, if `passphrase` opens the accounts' key files (Argon2id: about
    /// a second).
    UnlockApp {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// The passphrase in use.
        passphrase: Passphrase,
    },
    /// Changes the app lock's passphrase: every key file is rewrapped, all or none.
    ChangeAppLock {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// The passphrase in use.
        old_passphrase: Passphrase,
        /// The new one.
        new_passphrase: Passphrase,
    },
    /// Turns the app lock off: the keys go back into the keyring, and the key files are
    /// removed.
    DisableAppLock {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// The passphrase in use.
        passphrase: Passphrase,
    },
    /// Read this run's most recent log lines (the Show log button). Lines hold no message
    /// text, phone numbers or keys ([`crate::logging`]).
    GetLog {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// How many of the newest lines, 1 to [`LOG_LINES_MAX`].
        #[serde(default = "default_log_limit")]
        limit: u32,
    },
    /// Ask whether an account is connected to Signal, catching up, or offline. Changes
    /// are also pushed as [`Event::ConnectionState`] with no request id.
    GetConnectionState {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Which account.
        account: AccountId,
    },
    /// Reconnect to Signal now instead of waiting out the backoff, for example after the
    /// network changed. Every account (or only `account`) that is offline tries at once;
    /// one connected for more than a few seconds drops its socket and connects again.
    /// Waking from sleep needs no command: the core notices on its own. The answer is
    /// [`Event::ReconnectStarted`]; the states follow as [`Event::ConnectionState`].
    Reconnect {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Only this account; `None` for all of them.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account: Option<AccountId>,
    },
    /// List the Signal accounts Lunfa has linked.
    ListAccounts {
        /// Echoed back in the answer.
        request_id: RequestId,
    },
    /// Link Lunfa to a Signal account as a secondary device (#213).
    ///
    /// The core first sends [`Event::LinkUrl`] with the URL to show as a QR code, then
    /// waits for the phone to scan it, beside the other commands: the app stays usable
    /// while it waits. One link at a time: a second answers `busy`. Stop it with
    /// [`Command::CancelLink`]. The answer is [`Event::Linked`], or `timeout`,
    /// `cancelled`, `not_allowed` (production servers, for now) or `backend`. A link that
    /// did not finish leaves no account behind.
    ///
    /// With `account`, it links that account again after its phone unlinked it (#50,
    /// [`ConnectionState::Unlinked`]): the same events, and [`Event::Linked`] names the same
    /// account. Only the Signal keys are replaced; its history, read marks, drafts and
    /// schedules stay. `not_allowed` if the account isn't unlinked, or if the phone that
    /// scans is a different Signal account (nothing changes then). A cancelled relink
    /// leaves the account unlinked, as it was.
    LinkDevice {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// The name the phone shows in its list of linked devices.
        device_name: String,
        /// Give up after this many seconds, at most [`LINK_TIMEOUT_MAX_SECS`].
        #[serde(default = "default_link_timeout")]
        timeout_secs: u32,
        /// Ask the phone for its message history (Link & Sync). The phone still asks the
        /// person; its progress comes as [`Event::HistoryImport`]. `false` links with no
        /// history.
        #[serde(default = "default_true")]
        history: bool,
        /// The unlinked account to link again; `None` links a new account.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account: Option<AccountId>,
    },
    /// Stop a running [`Command::LinkDevice`]: it answers `cancelled`, and nothing of it
    /// is kept. The answer is [`Event::LinkCancelled`]; `not_found` if that link is not
    /// running (it already ended). If the phone had linked the account just as the
    /// cancel came, it is kept: the link answers [`Event::Linked`] and the cancel
    /// `not_found`.
    CancelLink {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// The `request_id` of the link to stop.
        link: RequestId,
    },
    /// List an account's chats, most recent activity first.
    ListChats {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Whose chats.
        account: AccountId,
    },
    /// Load a window of a chat's messages, oldest first. With none of `before`, `after`
    /// and `around`: the newest `limit` messages. Scroll up by passing the oldest id you
    /// have as `before`, and down (after a jump) by passing the newest as `after`. Jump to
    /// a message, such as the one a reply quotes, with `around`. Give at most one of the
    /// three; more answers `invalid_command`.
    LoadMessages {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Whose chat.
        account: AccountId,
        /// Which chat.
        chat: ChatId,
        /// Load messages older than this one.
        #[serde(default)]
        before: Option<MessageId>,
        /// Load messages newer than this one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<MessageId>,
        /// Load this message with messages on both sides of it: up to half of `limit`
        /// older ones, the rest this one and newer ones.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        around: Option<MessageId>,
        /// How many, 1 to [`LOAD_MESSAGES_MAX`].
        #[serde(default = "default_load_limit")]
        limit: u32,
    },
    /// Search messages and chat titles (#42), across every account or one, from the
    /// local databases (works offline). Every word must start some word of the message,
    /// ignoring case and accents; a quoted part must match as a phrase. An empty `query`
    /// with a filter lists every message the filters match. Messages come newest first,
    /// [`SEARCH_LIMIT_MAX`](crate::SEARCH_LIMIT_MAX) at most a page; pass the answer's
    /// `next` as `before` for the next page. Open a hit with [`Command::LoadMessages`]
    /// `around` it. Deleted messages, expired disappearing messages, view-once media,
    /// calls and group changes never show; message requests and blocked chats do.
    Search {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// What was typed, up to [`SEARCH_QUERY_MAX_CHARS`](crate::SEARCH_QUERY_MAX_CHARS)
        /// characters.
        #[serde(default)]
        query: String,
        /// Only this account's messages; every account's when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account: Option<AccountId>,
        /// Only this chat (with `account`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        chat: Option<ChatId>,
        /// Only this person's messages, by their direct chat's id.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sender: Option<ChatId>,
        /// Only messages of this kind.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kind: Option<SearchKind>,
        /// Sent at or after this time (ms since the epoch).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_ms: Option<u64>,
        /// Sent at or before this time.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to_ms: Option<u64>,
        /// The `next` of the page before; absent for the first page.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<String>,
        /// How many messages, 1 to [`SEARCH_LIMIT_MAX`](crate::SEARCH_LIMIT_MAX).
        #[serde(default = "default_search_limit")]
        limit: u32,
    },
    /// Send a text message. The answer carries the message as stored (usually `sending`
    /// or `sent`); later progress arrives as [`Event::MessageUpdated`].
    SendText {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// From which account.
        account: AccountId,
        /// To which chat.
        chat: ChatId,
        /// The text: 1 to [`TEXT_MAX_CHARS`] characters, not only whitespace.
        text: String,
        /// The message this one replies to, in the same chat. The answer's message carries
        /// it as `extras.quote`. A message not in the chat answers `not_found`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        quote: Option<MessageId>,
        /// @mentions in a group (#255): each covers one U+FFFC in `text`. A range outside
        /// the text, or ranges that overlap, answer `invalid_command`; mentions outside a
        /// group answer `not_allowed`.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        mentions: Vec<crate::chat::OutgoingMention>,
    },
    /// Send files the person picked, as one message with an optional caption, like
    /// Signal (several pictures make an album). The answer is [`Event::MessageSent`] at
    /// once, with status `sending` and the attachments described; the upload runs after,
    /// and [`Event::MessageUpdated`] brings `sent` or `failed`. The core reads the files
    /// named and nothing else, and never writes them anywhere. The send allow-list applies
    /// as for [`Command::SendText`].
    SendFiles {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// From which account.
        account: AccountId,
        /// To which chat.
        chat: ChatId,
        /// Absolute paths: 1 to [`SEND_FILES_MAX`] files, each at most
        /// [`SEND_FILE_MAX_BYTES`], together at most [`SEND_FILES_TOTAL_MAX_BYTES`]
        /// (`too_large` otherwise). A file that can't be read answers `not_found`.
        files: Vec<String>,
        /// The caption: [`Command::SendText`]'s rules, except that it may be empty.
        #[serde(default)]
        text: String,
        /// The message this one replies to, as for [`Command::SendText`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        quote: Option<MessageId>,
        /// View-once media (#38): the other person can open it once, and we can't open it
        /// at all. Only for one photo or video with no caption (`invalid_command`
        /// otherwise). The sent message reads back `view_once` and `viewed`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        view_once: bool,
        /// A voice note: exactly one `.m4a` (AAC) or `.ogg` (Opus) file whose bytes
        /// match its name, and no caption or view-once (`invalid_command` otherwise). It
        /// goes as `audio/aac` or `audio/ogg` with Signal's voice-message flag, so phones
        /// show a voice note, not a file. A file from [`Command::VoiceNotePath`] is deleted
        /// once the answer is [`Event::MessageSent`] (the upload has its bytes); after an
        /// error it stays, to try again or [`Command::DiscardVoiceNote`].
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        voice: bool,
        /// How long the voice note lasts, as the recorder measured it: 1 ms to
        /// [`VOICE_NOTE_MAX_MS`](crate::voice::VOICE_NOTE_MAX_MS) (`invalid_command`
        /// otherwise), and only with `voice`. Checked, not sent: Signal's attachments carry
        /// no duration, and players read it from the file.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_ms: Option<u64>,
    },
    /// A fresh, empty file for the recorder to write a voice note into, then send
    /// with [`Command::SendFiles`] `voice`, or throw away with
    /// [`Command::DiscardVoiceNote`]. The answer is [`Event::VoiceNotePath`]. The file is
    /// in the core's own folder for recordings (owner-only; in `$XDG_RUNTIME_DIR` when
    /// set, so in memory), which is emptied each time the core starts, so a recording
    /// left behind by a crash goes too. While the app is
    /// locked this answers `not_allowed`; an extension other than `m4a` or `ogg`
    /// `invalid_command`.
    VoiceNotePath {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Who will send it.
        account: AccountId,
        /// `m4a` (AAC, as Signal's phones record) or `ogg` (Opus).
        extension: String,
    },
    /// Throw away a recording from [`Command::VoiceNotePath`]. A file already gone is
    /// fine. Only files in the core's folder for recordings can go: any other path
    /// answers `invalid_command`. The answer is [`Event::VoiceNoteDiscarded`].
    DiscardVoiceNote {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// The path [`Event::VoiceNotePath`] gave.
        path: String,
    },
    /// Forward a message to 1 to [`FORWARD_MAX_CHATS`] chats, as Signal does: its text
    /// (mentions become plain "@Name") and its files go as a new message of ours in
    /// each chat, under that chat's own timer, with no quote and no "forwarded" mark.
    /// `comment` follows as a text of its own in each chat. Each chat is checked as a
    /// send there is (the allow-list, message requests, blocked people, admins-only
    /// groups, safety numbers), and one chat refusing doesn't stop the others.
    /// View-once media, stickers, notices and deleted messages can't be forwarded
    /// (`not_allowed`). The answer is [`Event::Forwarded`]; each new message is pushed
    /// as [`Event::MessageAdded`] first.
    ForwardMessage {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Whose account.
        account: AccountId,
        /// The chat the message is in.
        chat: ChatId,
        /// The message to forward.
        message: MessageId,
        /// Where to: 1 to [`FORWARD_MAX_CHATS`] different chats.
        to: Vec<ChatId>,
        /// A text to send after it in each chat.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        comment: Option<String>,
    },
    /// The members of a group, not us, to pick whom to @mention (#255). The answer is
    /// [`Event::GroupMembers`]; a chat that isn't a group answers `not_allowed`.
    ListGroupMembers {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Whose group.
        account: AccountId,
        /// Which group.
        chat: ChatId,
    },
    /// The people the account can start a chat with: the phone's contacts, by name,
    /// sorted. Message requests and blocked people are left out. The answer is
    /// [`Event::Contacts`]. Needs no network.
    ListContacts {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Whose contacts.
        account: AccountId,
        /// Only names containing this, ignoring case. Absent or empty lists everyone.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        query: Option<String>,
    },
    /// Opens the one-to-one chat with a contact, making it if it doesn't exist yet. The
    /// answer is [`Event::DirectChatOpened`] with its row; a new row is also pushed as
    /// [`Event::ChatUpdated`]. A new chat is accepted, since we write first; one that
    /// exists is opened as it is (a message request stays one until its Accept). Nothing
    /// is sent until the first message.
    OpenDirectChat {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Whose chat.
        account: AccountId,
        /// Who: a [`Contact::recipient`](crate::Contact::recipient).
        recipient: ChatId,
    },
    /// Send our group message again to the members it missed (#255), as
    /// [`MessageExtras::group_delivery`](crate::MessageExtras::group_delivery) lists them.
    /// The answer is [`Event::SendRetried`] with the message as it is now; it is also
    /// pushed as [`Event::MessageUpdated`]. A message that missed nobody, or was deleted
    /// for everyone, answers `not_allowed`: hide the retry then. The send allow-list applies as for [`Command::SendText`].
    ///
    /// Also sends one of our texts again whose send failed (status `failed`, in any
    /// chat): whole, at its own time, so it shows once for them even if the first try
    /// arrived ([`ErrorCode::MaybeSent`]). Files and view-once media answer
    /// `not_allowed`.
    RetrySend {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Whose message.
        account: AccountId,
        /// In which chat.
        chat: ChatId,
        /// Which message.
        message: MessageId,
    },
    /// Edit one of our sent text messages: replace its text with `text`. Signal allows it
    /// for [`EDIT_WINDOW_MS`] after sending; an older message, someone else's, or one not
    /// sent yet answers `not_allowed`. The answer carries the message as it is now; our
    /// other devices and the chat see the new text. The send allow-list applies as for
    /// [`Command::SendText`].
    EditText {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Whose message.
        account: AccountId,
        /// In which chat.
        chat: ChatId,
        /// Which message.
        message: MessageId,
        /// The new text, with the same rules as [`Command::SendText`]'s.
        text: String,
        /// The new text's @mentions, as for [`Command::SendText`] (#255). An edit
        /// replaces the message's mentions with these, so an edit that keeps a mention
        /// passes it again.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        mentions: Vec<crate::chat::OutgoingMention>,
    },
    /// React to a message with an emoji, or take our reaction off with `remove`. Signal
    /// keeps one reaction per person: a new emoji replaces ours. The answer is
    /// [`Event::Reacted`]; the message with our reaction also arrives as
    /// [`Event::MessageUpdated`], the same way reactions from our other devices do. The send
    /// allow-list applies as for [`Command::SendText`].
    React {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Whose chat.
        account: AccountId,
        /// Which chat.
        chat: ChatId,
        /// The message reacted to.
        message: MessageId,
        /// The emoji: 1 to [`REACTION_MAX_CHARS`] characters, no whitespace. With
        /// `remove`, the emoji being taken off (Signal's removal names it).
        emoji: String,
        /// Take our reaction off instead of setting it.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        remove: bool,
    },
    /// Delete a message. With `for_everyone`, one of our sent messages within
    /// [`DELETE_WINDOW_MS`] of sending is deleted for the whole chat: it stays as a
    /// tombstone, pushed as [`Event::MessageUpdated`] with `extras.deleted`. Anyone else's,
    /// an older one, or one not sent yet answers `not_allowed`; the send allow-list applies
    /// as for [`Command::SendText`]. Without it, the message goes from this device (and our
    /// other devices) only, pushed as [`Event::MessageRemoved`]. The answer is
    /// [`Event::MessageDeleted`] either way; draw from the pushes. Deleting a chat's newest
    /// message also pushes [`Event::ChatUpdated`].
    DeleteMessage {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Whose chat.
        account: AccountId,
        /// Which chat.
        chat: ChatId,
        /// Which message.
        message: MessageId,
        /// Delete it for everyone in the chat, not only on our devices.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        for_everyone: bool,
    },
    /// Accept a message request (#208): they get read receipts, typing and our profile
    /// from now on, and our other devices are told. Pushes [`Event::ChatUpdated`] with
    /// `request` false. Accepting a chat that is no request changes nothing.
    AcceptChat {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Whose chat.
        account: AccountId,
        /// Which chat: a direct chat (groups come with group sending).
        chat: ChatId,
    },
    /// Block the person in a direct chat: nothing goes to them, and our other devices are
    /// told. The chat stays, pushed as [`Event::ChatUpdated`] with `blocked` true (and
    /// `request` false).
    BlockChat {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Whose chat.
        account: AccountId,
        /// Which chat: a direct chat (groups come with group sending).
        chat: ChatId,
    },
    /// Unblock them again: pushes [`Event::ChatUpdated`] with `blocked` false.
    UnblockChat {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Whose chat.
        account: AccountId,
        /// Which chat: a direct chat (groups come with group sending).
        chat: ChatId,
    },
    /// Delete a chat and its messages from this device (and, for a message request, from
    /// our other devices too). Pushes [`Event::ChatRemoved`].
    DeleteChat {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Whose chat.
        account: AccountId,
        /// Which chat: a direct chat (groups come with group sending).
        chat: ChatId,
    },
    /// Say whether we are typing in a chat. Send `typing: true` on every edit of a
    /// non-empty composer: the core throttles it (Signal's "started" goes out at most every
    /// [`TYPING_REFRESH_MS`] per chat). Send `typing: false` when the composer empties or
    /// loses focus; sending a message ends it by itself. Nothing goes out when the
    /// account's Signal typing indicators are off, or to a chat the send allow-list doesn't
    /// name, or to a group we can't write in; the answer is [`Event::TypingSent`] either
    /// way. In a group it goes to every member.
    SetTyping {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Whose chat.
        account: AccountId,
        /// Which chat.
        chat: ChatId,
        /// Typing now, or stopped.
        typing: bool,
    },
    /// Set a chat's disappearing-message timer (#38): `seconds` from 1 to
    /// [`CHAT_TIMER_MAX_S`], or `None` to turn it off. The answer is
    /// [`Event::ChatTimerSet`], after [`Event::ChatUpdated`] and the chat's
    /// [`MessageKind::TimerChange`](crate::MessageKind::TimerChange) notice
    /// ([`Event::MessageAdded`]) are pushed. Our other devices and the other person get
    /// it as Signal sends it; in a group it is a group change, which only the group's
    /// admins may make unless the group lets every member. Message requests, blocked
    /// chats, groups we're not in and refused group changes answer `not_allowed`.
    SetChatTimer {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Whose chat.
        account: AccountId,
        /// Which chat.
        chat: ChatId,
        /// The new timer, in seconds; `None` turns it off.
        #[serde(default)]
        seconds: Option<u32>,
    },
    /// Ask an account's read-receipt list (#85) and its Signal setting. The answer is
    /// [`Event::ReadReceipts`].
    GetReadReceipts {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Whose list.
        account: AccountId,
    },
    /// Put a person on the account's read-receipt list (#85), or take them off. With
    /// Signal's read-receipt setting off, people on the list still get read receipts
    /// for what we read in Lunfa, and we see their read ticks; with it on, everyone
    /// does and the list changes nothing. Only what is read in Lunfa: the phone follows
    /// Signal's setting. The answer is [`Event::ReadReceiptsSet`]. A group or Note to
    /// Self answers `not_allowed`: the list holds people.
    SetReadReceipts {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Whose list.
        account: AccountId,
        /// The person, by their direct chat.
        chat: ChatId,
        /// On the list or off it.
        on: bool,
    },
    /// Show the safety number with the person in a direct chat: 60 digits to compare
    /// aloud, and the bytes a QR code carries. The answer is [`Event::SafetyNumber`].
    /// `not_found` until a key is known for them (nothing was sent or received yet);
    /// a group or Note to Self answers `not_allowed`.
    GetSafetyNumber {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Whose safety number: ours.
        account: AccountId,
        /// The person, by their direct chat.
        chat: ChatId,
    },
    /// Accept that a person's safety number changed: Signal's "Send anyway". Sends to
    /// them, refused with `untrusted_identity` while the change was new or they were
    /// verified, go again; someone verified is unverified from then on (verify again on
    /// the phone). The answer is [`Event::SafetyNumberAccepted`]; accepting when
    /// nothing changed changes nothing.
    AcceptSafetyNumber {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Whose contact.
        account: AccountId,
        /// The person, by their direct chat.
        chat: ChatId,
    },
    /// Who in a chat has a changed safety number that holds sends there right now: the
    /// person of a direct chat, or group members. Ask it after a send answers
    /// `untrusted_identity`, to accept each ([`Command::AcceptSafetyNumber`]) and send
    /// again. The answer is [`Event::HeldPeople`]; empty when nothing holds.
    ListHeldPeople {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Whose chat.
        account: AccountId,
        /// Which chat.
        chat: ChatId,
    },
    /// Schedule a text for later (#39). Lunfa sends it itself at `send_at_ms`, while it
    /// runs: Signal's servers can't hold it. The answer is [`Event::Scheduled`]; when it
    /// goes out, [`Event::ScheduledSent`] is pushed with the message. A send that comes due
    /// while Lunfa can't send it (closed, or more than
    /// [`SCHEDULE_MISSED_AFTER_MS`](crate::SCHEDULE_MISSED_AFTER_MS) late) is not sent on
    /// its own: it is pushed as [`Event::ScheduledUpdated`], `missed`, for the UI to ask.
    ScheduleSend {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// From which account.
        account: AccountId,
        /// Where it goes.
        chat: ChatId,
        /// The text: as [`Command::SendText`]'s.
        text: String,
        /// Reply to this message, as [`Command::SendText`]'s `quote`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        quote: Option<MessageId>,
        /// When, in Unix milliseconds: at least
        /// [`SCHEDULE_MIN_AHEAD_MS`](crate::SCHEDULE_MIN_AHEAD_MS) from now.
        send_at_ms: u64,
        /// Files to send with it, as [`Command::SendFiles`]'s (absolute paths, the same
        /// limits); `text` is then their caption and may be empty. They are read now and
        /// kept encrypted in the account's database until the send goes out or is
        /// cancelled; all of an account's scheduled files together take at most
        /// [`SCHEDULED_FILES_MAX_BYTES`](crate::SCHEDULED_FILES_MAX_BYTES).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<String>,
    },
    /// List an account's scheduled sends, soonest first: [`Event::ScheduledSends`].
    ListScheduled {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Whose.
        account: AccountId,
    },
    /// Change a scheduled send's text and time; a missed or failed one waits again. The
    /// answer is [`Event::Scheduled`].
    EditScheduled {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Whose.
        account: AccountId,
        /// Which.
        id: ScheduleId,
        /// The new text: a caption, which may be empty, if it has files. Its files
        /// stay as they are.
        text: String,
        /// The new time, as in [`Command::ScheduleSend`].
        send_at_ms: u64,
    },
    /// Send a scheduled message now (a missed or failed one, say). The answer is
    /// [`Event::MessageSent`], as for [`Command::SendText`], and the message is pushed as
    /// [`Event::MessageAdded`]; the schedule is gone then. If sending fails the schedule
    /// stays, `failed`.
    SendScheduledNow {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Whose.
        account: AccountId,
        /// Which.
        id: ScheduleId,
    },
    /// Drop a scheduled send: [`Event::ScheduleCancelled`].
    CancelScheduled {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Whose.
        account: AccountId,
        /// Which.
        id: ScheduleId,
    },
    /// Mark a chat's messages as read, up to and including `up_to` (usually the newest
    /// one on screen). The answer is [`Event::MarkedRead`]; the chat's new unread count
    /// follows as [`Event::ChatUpdated`]. On Signal this also tells our other devices,
    /// and sends read receipts to the senders if the account's Signal setting allows.
    MarkRead {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Whose chat.
        account: AccountId,
        /// Which chat.
        chat: ChatId,
        /// The newest message read; every message up to it counts as read.
        up_to: MessageId,
    },
    /// Keep a chat's unsent draft on this device, so it's back when the chat (or Lunfa)
    /// opens again; an empty `text` clears it. Never sent anywhere. The answer is
    /// [`Event::ChatStateSaved`]; the chat's rows carry it as `draft` from then on.
    SetDraft {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Whose chat.
        account: AccountId,
        /// Which chat.
        chat: ChatId,
        /// The draft: at most [`TEXT_MAX_CHARS`] characters; empty clears it.
        text: String,
    },
    /// Keep where a chat's timeline was left on this device: `message` and an `offset`.
    /// No `message` clears it (at the newest message). The answer is [`Event::ChatStateSaved`]; the chat's rows carry it as
    /// `scroll_anchor` from then on.
    SetScrollAnchor {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Whose chat.
        account: AccountId,
        /// Which chat.
        chat: ChatId,
        /// The message at the anchor; none clears it.
        #[serde(default)]
        message: Option<MessageId>,
        /// An opaque number the UI owns and reads back as it wrote it; the core never
        /// interprets it. It only makes sense on this device, at this window size. (The
        /// Qt UI stores how far the message's bottom is below the view's bottom edge,
        /// in pixels.)
        #[serde(default)]
        offset: i32,
    },
    /// Load an attachment's bytes, in memory, for the UI to draw or play. The answer is
    /// [`Event::AttachmentData`]. If the bytes are not on this device yet the backend
    /// fetches them first, and answers when the fetch is done. The attachment's new state
    /// (`ready`, or `failed`) is pushed as [`Event::MessageUpdated`], which may arrive just
    /// after the answer. A failed fetch answers `backend`; asking again retries. Too big
    /// answers `too_large`, a thumbnail of a non-image `unsupported`. Decrypted bytes never
    /// touch the disk.
    LoadAttachment {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Whose chat.
        account: AccountId,
        /// Which chat.
        chat: ChatId,
        /// The message the attachment belongs to.
        message: MessageId,
        /// Which of its attachments.
        attachment: AttachmentId,
        /// A thumbnail (images only) or the whole file.
        variant: AttachmentVariant,
    },
    /// Play a video attachment in the app (#237). The answer is [`Event::VideoReady`]
    /// with a `http://127.0.0.1` URL for the player: the core serves the decrypted video
    /// from memory on a loopback port, under a random token, with byte ranges for
    /// seeking. Nothing touches the disk. It fetches the video first if needed (its state
    /// is pushed as for [`Command::LoadAttachment`]). Up to
    /// [`VIDEO_MAX_BYTES`](crate::chat::VIDEO_MAX_BYTES); a non-video answers
    /// `unsupported`, a fourth open video `busy`, and the app locked `not_allowed`. Send
    /// [`Command::CloseVideo`] when the player closes; the core also forgets every video
    /// when it stops or the app locks.
    OpenVideo {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Whose chat.
        account: AccountId,
        /// Which chat.
        chat: ChatId,
        /// The message the video belongs to.
        message: MessageId,
        /// Which of its attachments.
        attachment: AttachmentId,
    },
    /// Stop serving a video [`Command::OpenVideo`] opened, freeing its memory. An unknown
    /// URL is fine (already closed). The answer is [`Event::VideoClosed`].
    CloseVideo {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// The URL [`Event::VideoReady`] gave.
        url: String,
    },
    /// Open someone's view-once photo or video (#38), once. The answer is
    /// [`Event::ViewOnceOpened`] with the bytes, fetched first if need be. Then it is gone
    /// from this device: the message is pushed as [`Event::MessageUpdated`], `viewed`,
    /// with no attachments, and our other devices are told it was viewed. Opening it
    /// again, or one of ours, answers `not_found`; one that isn't view-once
    /// `not_allowed`. A failed fetch (`backend`) or media too large to carry
    /// (`too_large`) leaves it unopened.
    OpenViewOnce {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Whose chat.
        account: AccountId,
        /// Which chat.
        chat: ChatId,
        /// The view-once message.
        message: MessageId,
    },
    /// Import a Signal on-device backup (#45) into the account's history: the newest
    /// backup in a `SignalBackups` folder made by Signal for Android, iOS or Desktop.
    /// Answers [`Event::BackupImportStarted`] once the backup is found and the recovery
    /// key opens it; the import then runs beside everything else and pushes
    /// [`Event::BackupImport`] as it goes. Merges, never duplicates: importing the same
    /// backup again changes nothing. A backup of another account, or the wrong key,
    /// answers `not_allowed`; no backup in the folder, `not_found`.
    ImportBackup {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// The account to import into: the one the backup was made for.
        account: AccountId,
        /// The `SignalBackups` folder, or one `signal-backup-…` folder in it, a plain
        /// local path. The demo takes [`DEMO_BACKUP_PATH`](crate::backup::DEMO_BACKUP_PATH).
        folder: String,
        /// The account's recovery key: 64 letters and digits, spaces allowed. Never
        /// logged or echoed.
        recovery_key: RecoveryKey,
        /// What to do with the backup's photos and files: `copy` them into the
        /// account's encrypted database (the default), or leave them `in_folder`. Ask
        /// [`Command::InspectBackup`] first to warn about the space a copy takes.
        #[serde(default)]
        media: crate::backup::BackupMedia,
    },
    /// Look at the newest backup in a `SignalBackups` folder without importing it: how
    /// many photos and files it has and their size, so the space a copy takes
    /// ([`Command::ImportBackup`]'s `media`) can be shown first. Quick, and needs no
    /// key. Answers [`Event::BackupInspected`]; no backup in the folder, `not_found`.
    InspectBackup {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// As [`Command::ImportBackup`]'s.
        folder: String,
    },
    /// Stop the account's backup import ([`Command::ImportBackup`]). What it saved
    /// stays, and importing the same backup again fills in the rest. Answers
    /// [`Event::BackupImportCancelled`]; no further [`Event::BackupImport`] comes for
    /// that import.
    CancelBackupImport {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Whose import.
        account: AccountId,
    },
    /// Make a Signal on-device backup of the account's history (#45) in `folder`, one
    /// that Signal for Android or iOS can restore when it is installed again: a new
    /// `signal-backup-…` folder in `folder`'s `SignalBackups` folder (made if missing;
    /// `folder` may be that folder itself). It opens with the account's own recovery
    /// key. Answers [`Event::BackupCreateStarted`] at once; the backup is then made
    /// beside everything else and [`Event::BackupCreate`] follows as it goes. Restoring
    /// it on a phone replaces that phone's history with what Lunfa has. One at a time
    /// per account: another while one runs answers `not_allowed`.
    CreateBackup {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Whose history.
        account: AccountId,
        /// Where: a plain local path. The demo takes
        /// [`DEMO_BACKUP_TARGET`](crate::backup::DEMO_BACKUP_TARGET).
        folder: String,
    },
    /// Read a Telegram Desktop export (#81) into the account's staging area and suggest
    /// where each Telegram chat goes. Nothing shows in any chat until it is committed.
    /// Reading pushes [`Event::TelegramStaging`]; staging again replaces the account's
    /// staged import. Answers [`Event::TelegramStaged`].
    StageTelegramImport {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// The account to import into.
        account: AccountId,
        /// The export folder (the one with `result.json`), a plain local path. The demo
        /// takes [`DEMO_TELEGRAM_PATH`](crate::telegram::stage::DEMO_TELEGRAM_PATH).
        path: String,
    },
    /// The account's staged Telegram import, to reopen the import screen. Answers
    /// [`Event::TelegramStaged`], or `not_found` when nothing is staged.
    GetTelegramStaged {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Whose.
        account: AccountId,
    },
    /// Choose where one staged Telegram chat goes. Answers [`Event::TelegramMatchSet`];
    /// a Signal chat the account doesn't have answers `not_found`.
    SetTelegramMatch {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Whose.
        account: AccountId,
        /// From [`Event::TelegramStaged`].
        batch: String,
        /// The staged chat's `key`.
        chat: String,
        /// Where it goes.
        choice: TelegramChoice,
    },
    /// Save a staged Telegram import into the history (#81): each chat's messages go
    /// where its choice says, Lunfa-only chats are made for those staying local, and
    /// photos and files are copied from the export folder into the encrypted database.
    /// Pushes [`Event::TelegramCommitting`] while it runs, then [`Event::ChatUpdated`]
    /// for each chat it touched. Answers [`Event::TelegramImported`]; the staged import
    /// is gone afterwards. If it fails, nothing is kept and the import stays staged, so
    /// it can be tried again.
    CommitTelegramImport {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Whose.
        account: AccountId,
        /// From [`Event::TelegramStaged`].
        batch: String,
    },
    /// Stop a [`Command::CommitTelegramImport`] that is saving: it stops between two
    /// batches of messages, removes everything it saved, and answers `cancelled`; the
    /// import stays staged, so it can be saved later. The answer is
    /// [`Event::TelegramImportCancelled`], which comes first; it comes too when that
    /// import is not saving (it already ended, and then stays saved).
    CancelTelegramImport {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Whose.
        account: AccountId,
        /// The batch being saved.
        batch: String,
    },
    /// Match one chat of a saved Telegram import again (#87): its messages move to
    /// another Signal chat, to a Lunfa-only chat (`local`), or go (`skip`, for good:
    /// nothing is kept to bring them back). Media move with them. In a Signal
    /// one-to-one chat the other person's messages become theirs; elsewhere they keep
    /// their Telegram sender. An imported message that clashes with one already in the
    /// new chat (same author and time) is dropped. Pushes [`Event::ChatUpdated`] for the
    /// chats that changed and [`Event::ChatRemoved`] for a Lunfa-only chat left empty,
    /// then answers [`Event::TelegramImportMatchSet`]. `not_found` for a chat the import
    /// doesn't list in [`TelegramImportSummary::saved_chats`].
    SetTelegramImportMatch {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Whose.
        account: AccountId,
        /// From [`Event::TelegramImports`].
        batch: String,
        /// The saved chat's `key`.
        chat: String,
        /// Where its messages go now.
        choice: TelegramChoice,
    },
    /// List the Telegram imports saved into the account's history. Answers
    /// [`Event::TelegramImports`].
    ListTelegramImports {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Whose.
        account: AccountId,
    },
    /// Remove everything one saved Telegram import brought: its messages and media, and
    /// the Lunfa-only chats it leaves empty. Pushes [`Event::ChatUpdated`] or
    /// [`Event::ChatRemoved`] for each chat it touched. Answers
    /// [`Event::TelegramImportRemoved`]; an unknown batch removes nothing.
    RemoveTelegramImport {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Whose.
        account: AccountId,
        /// From [`Event::TelegramImported`] or [`Event::TelegramImports`].
        batch: String,
    },
    /// Drop a staged Telegram import. Quietly done when it is already gone. Answers
    /// [`Event::TelegramImportDiscarded`].
    DiscardTelegramImport {
        /// Echoed back in the answer.
        request_id: RequestId,
        /// Whose.
        account: AccountId,
        /// From [`Event::TelegramStaged`].
        batch: String,
    },
}

/// The default for [`Command::LoadMessages`]'s `limit`.
pub const LOAD_MESSAGES_DEFAULT: u32 = 50;
/// The most messages one [`Command::LoadMessages`] returns.
pub const LOAD_MESSAGES_MAX: u32 = 500;
/// The longest text [`Command::SendText`] accepts, in characters.
pub const TEXT_MAX_CHARS: usize = 2000;
/// How long after sending a message [`Command::EditText`] may still edit it: 24 hours,
/// Signal's limit.
pub const EDIT_WINDOW_MS: u64 = 24 * 60 * 60 * 1000;
/// How long after sending a message [`Command::DeleteMessage`] may still delete it for
/// everyone: 24 hours, Signal's limit.
pub const DELETE_WINDOW_MS: u64 = 24 * 60 * 60 * 1000;
/// The longest disappearing-message timer a chat takes, in seconds: four weeks, as
/// Signal's apps offer.
pub const CHAT_TIMER_MAX_S: u32 = 4 * 7 * 24 * 60 * 60;
/// The timer the registry's example sets: one week.
const CHAT_TIMER_EXAMPLE_S: u32 = 7 * 24 * 60 * 60;
/// The longest emoji [`Command::React`] accepts, in characters (code points). Any one
/// emoji fits, the longest family and couple sequences with skin tones included (10 to
/// 15); a sentence doesn't.
pub const REACTION_MAX_CHARS: usize = 32;
/// The most chats one [`Command::ForwardMessage`] goes to: Signal's limit.
pub const FORWARD_MAX_CHATS: usize = 5;
/// The most files one [`Command::SendFiles`] sends: Signal's limit per message.
pub const SEND_FILES_MAX: usize = 32;
/// The largest file [`Command::SendFiles`] sends: 100 MiB, Signal's limit.
pub const SEND_FILE_MAX_BYTES: u64 = 100 * 1024 * 1024;
/// The most bytes one [`Command::SendFiles`] sends in all. The files are held in memory
/// until they are uploaded, so this keeps one send from taking gigabytes.
pub const SEND_FILES_TOTAL_MAX_BYTES: u64 = 300 * 1024 * 1024;
/// The most often [`Event::VideoProgress`] is pushed for one video, in ms.
pub const VIDEO_PROGRESS_EVERY_MS: u64 = 250;

/// The most often [`Event::UploadProgress`] is pushed for one message, in ms.
pub const UPLOAD_PROGRESS_EVERY_MS: u64 = 250;
/// How often [`Command::SetTyping`] repeats Signal's "started" while we keep typing.
pub const TYPING_REFRESH_MS: u64 = 10_000;
/// How long an [`Event::Typing`] with `typing: true` lasts without a refresh; then the
/// core pushes `typing: false` itself.
pub const TYPING_TIMEOUT_MS: u64 = 15_000;

fn default_load_limit() -> u32 {
    LOAD_MESSAGES_DEFAULT
}

fn default_search_limit() -> u32 {
    SEARCH_LIMIT_DEFAULT
}

/// The default for [`Command::GetLog`]'s `limit`.
pub const LOG_LINES_DEFAULT: u32 = 200;
/// The most lines one [`Command::GetLog`] returns, and how many the core keeps.
pub const LOG_LINES_MAX: u32 = 2000;

fn default_log_limit() -> u32 {
    LOG_LINES_DEFAULT
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's skip_serializing_if passes a reference"
)]
fn is_false(value: &bool) -> bool {
    !*value
}

/// The default for [`Command::LinkDevice`]'s `timeout_secs`: the longest, since a new
/// code comes whenever one runs out, until the person cancels.
pub const LINK_TIMEOUT_DEFAULT_SECS: u32 = LINK_TIMEOUT_MAX_SECS;
/// About how long one linking code lasts before Signal's server drops it (about 90 s
/// on staging, 27/12/2026); a new [`Event::LinkUrl`] replaces it then.
pub const LINK_CODE_SECS: u32 = 90;
/// The longest a link may wait.
pub const LINK_TIMEOUT_MAX_SECS: u32 = 900;
/// The longest device name accepted by [`Command::LinkDevice`], in characters.
pub const DEVICE_NAME_MAX_CHARS: usize = 50;

fn default_link_timeout() -> u32 {
    LINK_TIMEOUT_DEFAULT_SECS
}

fn default_true() -> bool {
    true
}

impl Command {
    /// The id the answer will carry.
    #[must_use]
    pub fn request_id(&self) -> RequestId {
        match self {
            Self::Ping { request_id }
            | Self::GetInfo { request_id }
            | Self::SetProductionLink { request_id, .. }
            | Self::GetStartupState { request_id }
            | Self::RetryStartup { request_id }
            | Self::UsePassphrase { request_id, .. }
            | Self::GetAppLock { request_id }
            | Self::EnableAppLock { request_id, .. }
            | Self::ChangeAppLock { request_id, .. }
            | Self::DisableAppLock { request_id, .. }
            | Self::LockApp { request_id }
            | Self::UnlockApp { request_id, .. }
            | Self::GetLog { request_id, .. }
            | Self::GetConnectionState { request_id, .. }
            | Self::Reconnect { request_id, .. }
            | Self::ListAccounts { request_id }
            | Self::LinkDevice { request_id, .. }
            | Self::CancelLink { request_id, .. }
            | Self::ListChats { request_id, .. }
            | Self::LoadMessages { request_id, .. }
            | Self::Search { request_id, .. }
            | Self::SendText { request_id, .. }
            | Self::SendFiles { request_id, .. }
            | Self::ForwardMessage { request_id, .. }
            | Self::ListGroupMembers { request_id, .. }
            | Self::ListContacts { request_id, .. }
            | Self::OpenDirectChat { request_id, .. }
            | Self::RetrySend { request_id, .. }
            | Self::EditText { request_id, .. }
            | Self::React { request_id, .. }
            | Self::DeleteMessage { request_id, .. }
            | Self::AcceptChat { request_id, .. }
            | Self::BlockChat { request_id, .. }
            | Self::UnblockChat { request_id, .. }
            | Self::DeleteChat { request_id, .. }
            | Self::SetTyping { request_id, .. }
            | Self::SetChatTimer { request_id, .. }
            | Self::GetReadReceipts { request_id, .. }
            | Self::SetReadReceipts { request_id, .. }
            | Self::GetSafetyNumber { request_id, .. }
            | Self::AcceptSafetyNumber { request_id, .. }
            | Self::ListHeldPeople { request_id, .. }
            | Self::ScheduleSend { request_id, .. }
            | Self::ListScheduled { request_id, .. }
            | Self::EditScheduled { request_id, .. }
            | Self::SendScheduledNow { request_id, .. }
            | Self::CancelScheduled { request_id, .. }
            | Self::MarkRead { request_id, .. }
            | Self::SetDraft { request_id, .. }
            | Self::SetScrollAnchor { request_id, .. }
            | Self::LoadAttachment { request_id, .. }
            | Self::OpenVideo { request_id, .. }
            | Self::CloseVideo { request_id, .. }
            | Self::VoiceNotePath { request_id, .. }
            | Self::DiscardVoiceNote { request_id, .. }
            | Self::OpenViewOnce { request_id, .. }
            | Self::ImportBackup { request_id, .. }
            | Self::CancelBackupImport { request_id, .. }
            | Self::InspectBackup { request_id, .. }
            | Self::CreateBackup { request_id, .. }
            | Self::StageTelegramImport { request_id, .. }
            | Self::GetTelegramStaged { request_id, .. }
            | Self::SetTelegramMatch { request_id, .. }
            | Self::CommitTelegramImport { request_id, .. }
            | Self::CancelTelegramImport { request_id, .. }
            | Self::SetTelegramImportMatch { request_id, .. }
            | Self::ListTelegramImports { request_id, .. }
            | Self::RemoveTelegramImport { request_id, .. }
            | Self::DiscardTelegramImport { request_id, .. } => *request_id,
        }
    }

    /// Which command this is.
    #[must_use]
    pub fn kind(&self) -> CommandKind {
        self.into()
    }
}

/// Something the core reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, EnumDiscriminants)]
#[serde(tag = "type", rename_all = "snake_case")]
#[strum_discriminants(
    name(EventKind),
    derive(Hash, EnumIter, IntoStaticStr, Serialize),
    strum(serialize_all = "snake_case"),
    serde(rename_all = "snake_case")
)]
pub enum Event {
    /// Answer to [`Command::Ping`].
    Pong {
        /// From the command.
        request_id: RequestId,
    },
    /// Answer to [`Command::GetInfo`].
    Info {
        /// From the command.
        request_id: RequestId,
        /// The core's crate version.
        core_version: String,
        /// [`API_VERSION`].
        api_version: u32,
        /// The backend's name; says plainly when it is not a real Signal connection.
        backend: String,
        /// The Signal servers the backend talks to; `None` when it talks to none.
        server: Option<Server>,
        /// Whether a production account may link ([`Command::SetProductionLink`]).
        /// Absent where there is no such switch: staging, debug builds, the demo.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        production_link: Option<bool>,
    },
    /// Answer to [`Command::SetProductionLink`].
    ProductionLinkSet {
        /// From the command.
        request_id: RequestId,
        /// The switch as it is now.
        on: bool,
    },
    /// Where startup is. Answers [`Command::GetStartupState`] and
    /// [`Command::RetryStartup`], and is also pushed with no request id whenever the state
    /// changes or a step fails.
    ///
    /// Startup only goes forward and reaches [`StartupState::Ready`] once per run. A step
    /// that fails stops startup there: the event comes again with the same `state` and a
    /// `failure`, and nothing moves until [`Command::RetryStartup`]. Commands are answered
    /// meanwhile.
    StartupState {
        /// From the command, or `None` when the core pushed it.
        request_id: Option<RequestId>,
        /// The current step.
        state: StartupState,
        /// The account the step is about: set for `keyring` and `open_database`, which
        /// run once per account; `None` for the steps that are about all of Lunfa.
        account: Option<AccountId>,
        /// How long `state` had been running when this event was made, in milliseconds.
        /// Count on from here locally to show a running time.
        elapsed_ms: u64,
        /// Why startup stopped at `state`; `None` while it is going (or done).
        failure: Option<StartupFailure>,
    },
    /// The app lock: answers the app lock commands, and is also pushed with no request
    /// id whenever it changes. A start with the lock on stops at `passphrase_needed`;
    /// [`Command::UsePassphrase`] then opens it, unlocked.
    AppLock {
        /// From the command, or `None` when the core pushed it.
        request_id: Option<RequestId>,
        /// Whether the keys are protected by a passphrase.
        enabled: bool,
        /// Whether the window is locked. Never true while `enabled` is false.
        locked: bool,
        /// The lock is on but not complete: an older keyring entry still holds a key
        /// (see [`Command::EnableAppLock`]'s `remove_old_key_copies`). Known once the
        /// passphrase was given in this run; `false` before.
        #[serde(default)]
        old_key_copies: bool,
    },
    /// Answer to [`Command::GetLog`].
    Log {
        /// From the command.
        request_id: RequestId,
        /// The newest lines of this run, oldest first, without line ends. Empty when the
        /// program keeps no log in memory.
        lines: Vec<String>,
    },
    /// An account's connection to Signal. Answers [`Command::GetConnectionState`], and is
    /// also pushed with no request id whenever it changes: after a network drop it goes
    /// `offline`, `connecting`, `catching_up`, then `connected` again. Unlike
    /// [`Event::StartupState`], which only goes forward once per run, this repeats on
    /// every reconnect.
    ConnectionState {
        /// From the command, or `None` when the core pushed it.
        request_id: Option<RequestId>,
        /// Whose connection.
        account: AccountId,
        /// The current state.
        state: ConnectionState,
    },
    /// Pushed: how importing a newly linked account's message history is going. Only
    /// after [`Event::Linked`], and only for a link where the phone was asked for its
    /// history (Signal's "Transfer message history"). The states come in order:
    /// `waiting_for_phone`, `downloading` (repeated as bytes arrive), `importing`
    /// (repeated as messages are saved), then exactly one end state: `done`, `no_history`
    /// or `failed`. The account works meanwhile: new messages arrive and show as usual.
    /// Imported chats are not pushed one by one: on `done`, list the chats again.
    HistoryImport {
        /// Which account.
        account: AccountId,
        /// Where the import is.
        progress: HistoryImport,
    },
    /// Pushed: a linked account's summary changed, for example its owner's profile name
    /// became known after the first fetch. Replace that row of the account list.
    AccountUpdated {
        /// The account as it is now.
        account: AccountSummary,
    },
    /// Answer to [`Command::ListAccounts`].
    Accounts {
        /// From the command.
        request_id: RequestId,
        /// Every linked account, in a stable order.
        accounts: Vec<AccountSummary>,
    },
    /// Progress of [`Command::LinkDevice`]: show this URL as a QR code for the phone to
    /// scan. Not the answer; the answer comes later. A code lasts about
    /// `expires_in_secs`; when Signal drops it, a new `link_url` replaces it, until the
    /// link finishes, times out or is cancelled.
    LinkUrl {
        /// The [`Command::LinkDevice`] this belongs to.
        for_request: RequestId,
        /// A `sgnl://linkdevice` URL. It holds a one-time public key, no secret.
        url: String,
        /// About how long this code lasts ([`LINK_CODE_SECS`]): for a countdown.
        expires_in_secs: u32,
    },
    /// Answer to [`Command::Reconnect`]: the receive loops were told.
    ReconnectStarted {
        /// From the command.
        request_id: RequestId,
    },
    /// Answer to [`Command::CancelLink`]: the link stopped, and answered `cancelled`.
    LinkCancelled {
        /// From the command.
        request_id: RequestId,
    },
    /// Answer to [`Command::LinkDevice`]: the phone accepted the link.
    Linked {
        /// From the command.
        request_id: RequestId,
        /// The account now linked.
        account: AccountSummary,
    },
    /// Answer to [`Command::ListChats`].
    Chats {
        /// From the command.
        request_id: RequestId,
        /// From the command.
        account: AccountId,
        /// Most recent activity first.
        chats: Vec<ChatSummary>,
    },
    /// Answer to [`Command::LoadMessages`].
    Messages {
        /// From the command.
        request_id: RequestId,
        /// From the command.
        account: AccountId,
        /// From the command.
        chat: ChatId,
        /// Oldest first.
        messages: Vec<Message>,
        /// Whether older messages exist before the first one here.
        has_more: bool,
        /// Whether newer messages exist after the last one here. Only `before`, `after`
        /// and `around` windows can have them; absent means `false`.
        #[serde(default, skip_serializing_if = "is_false")]
        has_newer: bool,
    },
    /// Answer to [`Command::Search`].
    SearchResults {
        /// From the command.
        request_id: RequestId,
        /// Chats whose title matches every word, on the first page only, at most
        /// [`SEARCH_CHATS_MAX`](crate::SEARCH_CHATS_MAX); empty with no words.
        chats: Vec<SearchChat>,
        /// Messages found, newest first.
        messages: Vec<SearchHit>,
        /// Pass as `before` for the next page; absent on the last.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        next: Option<String>,
    },
    /// Answer to [`Command::SendText`] and [`Command::SendFiles`]: the message as stored.
    MessageSent {
        /// From the command.
        request_id: RequestId,
        /// From the command.
        account: AccountId,
        /// The new message.
        message: Message,
    },
    /// Answer to [`Command::ForwardMessage`]: where it went, and where it didn't.
    Forwarded {
        /// From the command.
        request_id: RequestId,
        /// From the command.
        account: AccountId,
        /// From the command.
        chat: ChatId,
        /// From the command.
        message: MessageId,
        /// The chats it went to, in the order asked.
        sent: Vec<crate::chat::ForwardSent>,
        /// The chats that refused it or failed, with why; nothing went there.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        failed: Vec<crate::chat::ForwardFailed>,
    },
    /// Answer to [`Command::ListGroupMembers`], by name.
    GroupMembers {
        /// From the command.
        request_id: RequestId,
        /// From the command.
        account: AccountId,
        /// From the command.
        chat: ChatId,
        /// Everyone in the group but us.
        members: Vec<crate::chat::GroupMember>,
    },
    /// Answer to [`Command::ListContacts`].
    Contacts {
        /// From the command.
        request_id: RequestId,
        /// From the command.
        account: AccountId,
        /// By name.
        contacts: Vec<crate::chat::Contact>,
    },
    /// Answer to [`Command::OpenDirectChat`]: the chat's row, to select it.
    DirectChatOpened {
        /// From the command.
        request_id: RequestId,
        /// From the command.
        account: AccountId,
        /// The chat.
        chat: ChatSummary,
    },
    /// Answer to [`Command::RetrySend`]: the message with its delivery as it is now.
    SendRetried {
        /// From the command.
        request_id: RequestId,
        /// From the command.
        account: AccountId,
        /// The message as it is now.
        message: Message,
    },
    /// Answer to [`Command::EditText`]: the message with its new text.
    MessageEdited {
        /// From the command.
        request_id: RequestId,
        /// From the command.
        account: AccountId,
        /// The message as it is now.
        message: Message,
    },
    /// Answer to [`Command::React`].
    Reacted {
        /// From the command.
        request_id: RequestId,
        /// From the command.
        account: AccountId,
        /// The message as it is now, with our reaction set or gone.
        message: Message,
    },
    /// Answer to [`Command::DeleteMessage`]. What changed is pushed beside it:
    /// [`Event::MessageUpdated`] for everyone, [`Event::MessageRemoved`] for us only.
    MessageDeleted {
        /// From the command.
        request_id: RequestId,
        /// From the command.
        account: AccountId,
        /// From the command.
        chat: ChatId,
        /// From the command.
        message: MessageId,
        /// From the command.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        for_everyone: bool,
    },
    /// Answer to [`Command::AcceptChat`].
    ChatAccepted {
        /// From the command.
        request_id: RequestId,
        /// From the command.
        account: AccountId,
        /// From the command.
        chat: ChatId,
    },
    /// Answer to [`Command::BlockChat`].
    ChatBlocked {
        /// From the command.
        request_id: RequestId,
        /// From the command.
        account: AccountId,
        /// From the command.
        chat: ChatId,
    },
    /// Answer to [`Command::UnblockChat`].
    ChatUnblocked {
        /// From the command.
        request_id: RequestId,
        /// From the command.
        account: AccountId,
        /// From the command.
        chat: ChatId,
    },
    /// Answer to [`Command::DeleteChat`]; [`Event::ChatRemoved`] is pushed before it.
    ChatDeleted {
        /// From the command.
        request_id: RequestId,
        /// From the command.
        account: AccountId,
        /// From the command.
        chat: ChatId,
    },
    /// Answer to [`Command::SetChatTimer`]: set, and told to the chat.
    ChatTimerSet {
        /// From the command.
        request_id: RequestId,
        /// From the command.
        account: AccountId,
        /// From the command.
        chat: ChatId,
        /// The timer now, in seconds; `None` when off.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seconds: Option<u32>,
    },
    /// Answer to [`Command::GetReadReceipts`].
    ReadReceipts {
        /// From the command.
        request_id: RequestId,
        /// From the command.
        account: AccountId,
        /// The account's Signal read-receipt setting, as the phone last said; `None`
        /// until Lunfa has heard it. When it is on, the list changes nothing.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signal: Option<bool>,
        /// The people on the list, by their direct chat.
        people: Vec<ChatId>,
    },
    /// Answer to [`Command::SetReadReceipts`]: the list is saved.
    ReadReceiptsSet {
        /// From the command.
        request_id: RequestId,
        /// From the command.
        account: AccountId,
        /// From the command.
        chat: ChatId,
        /// From the command.
        on: bool,
    },
    /// Answer to [`Command::GetSafetyNumber`].
    SafetyNumber {
        /// From the command.
        request_id: RequestId,
        /// From the command.
        account: AccountId,
        /// From the command.
        chat: ChatId,
        /// The safety number: 60 digits, shown in 12 groups of 5. The same on both
        /// phones when nobody is in between.
        digits: String,
        /// What the QR code carries, in standard base64 with padding: the phone scans it.
        scannable: String,
        /// Whether it was verified on the phone.
        verified: crate::safety::Verified,
        /// It changed since the first key we saw for them.
        changed: bool,
    },
    /// Answer to [`Command::AcceptSafetyNumber`].
    SafetyNumberAccepted {
        /// From the command.
        request_id: RequestId,
        /// From the command.
        account: AccountId,
        /// From the command.
        chat: ChatId,
    },
    /// Answer to [`Command::ListHeldPeople`].
    HeldPeople {
        /// From the command.
        request_id: RequestId,
        /// From the command.
        account: AccountId,
        /// From the command.
        chat: ChatId,
        /// Whose changed safety number holds sends there, by name and direct chat.
        people: Vec<crate::safety::HeldPerson>,
    },
    /// Answer to [`Command::SetTyping`].
    TypingSent {
        /// From the command.
        request_id: RequestId,
        /// From the command.
        account: AccountId,
        /// From the command.
        chat: ChatId,
    },
    /// Answer to [`Command::ScheduleSend`] and [`Command::EditScheduled`]: the send as
    /// kept.
    Scheduled {
        /// From the command.
        request_id: RequestId,
        /// From the command.
        account: AccountId,
        /// The send.
        scheduled: ScheduledSend,
    },
    /// Answer to [`Command::ListScheduled`].
    ScheduledSends {
        /// From the command.
        request_id: RequestId,
        /// From the command.
        account: AccountId,
        /// Soonest first.
        scheduled: Vec<ScheduledSend>,
    },
    /// Answer to [`Command::CancelScheduled`]: it's gone.
    ScheduleCancelled {
        /// From the command.
        request_id: RequestId,
        /// From the command.
        account: AccountId,
        /// From the command.
        id: ScheduleId,
    },
    /// Pushed: a scheduled send went out at its time; the schedule is gone. The message
    /// is pushed as [`Event::MessageAdded`] first, so timelines show it as any other.
    ScheduledSent {
        /// Whose.
        account: AccountId,
        /// Which schedule it was.
        id: ScheduleId,
        /// The message sent.
        message: Message,
    },
    /// Pushed: a scheduled send was missed or failed, and waits for the user: send now
    /// ([`Command::SendScheduledNow`]), edit or drop.
    ScheduledUpdated {
        /// Whose.
        account: AccountId,
        /// The send, with its new state.
        scheduled: ScheduledSend,
    },
    /// Answer to [`Command::SetDraft`] and [`Command::SetScrollAnchor`]: saved. Nothing
    /// is pushed: the UI that set it already knows.
    ChatStateSaved {
        /// From the command.
        request_id: RequestId,
        /// From the command.
        account: AccountId,
        /// From the command.
        chat: ChatId,
    },
    /// Answer to [`Command::MarkRead`]. The new unread count follows as
    /// [`Event::ChatUpdated`].
    MarkedRead {
        /// From the command.
        request_id: RequestId,
        /// From the command.
        account: AccountId,
        /// From the command.
        chat: ChatId,
    },
    /// Answer to [`Command::StageTelegramImport`] and [`Command::GetTelegramStaged`].
    TelegramStaged {
        /// From the command.
        request_id: RequestId,
        /// From the command.
        account: AccountId,
        /// This staged import's id: opaque, echo it back.
        batch: String,
        /// The Telegram chats, newest activity first.
        chats: Vec<StagedChat>,
        /// Messages that won't be imported: unreadable, or nothing Lunfa can show
        /// (polls, locations, games).
        skipped_messages: u64,
        /// Chats that could not be read at all.
        skipped_chats: u64,
    },
    /// Pushed while [`Command::StageTelegramImport`] reads the export, about every
    /// 250 ms; reading is followed by a short parse with no progress.
    TelegramStaging {
        /// Whose.
        account: AccountId,
        /// Bytes of `result.json` read so far.
        done_bytes: u64,
        /// Its size.
        total_bytes: u64,
    },
    /// Answer to [`Command::SetTelegramMatch`]: the chat with its new choice.
    TelegramMatchSet {
        /// From the command.
        request_id: RequestId,
        /// From the command.
        account: AccountId,
        /// From the command.
        batch: String,
        /// The staged chat as it is now.
        chat: StagedChat,
    },
    /// Pushed while [`Command::CommitTelegramImport`] saves messages, about every
    /// 250 ms.
    TelegramCommitting {
        /// Whose.
        account: AccountId,
        /// From the command.
        batch: String,
        /// Messages saved so far, or found already saved.
        done_messages: u64,
        /// Messages to save in all.
        total_messages: u64,
    },
    /// Answer to [`Command::CommitTelegramImport`]: what was saved.
    TelegramImported {
        /// From the command.
        request_id: RequestId,
        /// From the command.
        account: AccountId,
        /// From the command; [`Command::RemoveTelegramImport`] takes it.
        batch: String,
        /// Chats that got messages.
        chats: u64,
        /// Messages saved. Messages a newer export already brought are not counted.
        messages: u64,
        /// Photos and files copied.
        media: u64,
        /// Photos and files the export left out, or that are missing, unreadable,
        /// outside the export folder or larger than
        /// [`TELEGRAM_MEDIA_MAX_BYTES`](crate::TELEGRAM_MEDIA_MAX_BYTES). Their messages
        /// are saved without them. Each stays on its message as a `failed` attachment,
        /// with its size: the real one when the file is there, else the export's.
        skipped_media: u64,
        /// Of `skipped_media`, those larger than
        /// [`TELEGRAM_MEDIA_MAX_BYTES`](crate::TELEGRAM_MEDIA_MAX_BYTES) (by the file, or
        /// by the size the export gives). The rest were not in the export folder.
        too_large_media: u64,
    },
    /// Answer to [`Command::ListTelegramImports`].
    TelegramImports {
        /// From the command.
        request_id: RequestId,
        /// From the command.
        account: AccountId,
        /// Newest first.
        imports: Vec<TelegramImportSummary>,
    },
    /// Answer to [`Command::SetTelegramImportMatch`].
    TelegramImportMatchSet {
        /// From the command.
        request_id: RequestId,
        /// From the command.
        account: AccountId,
        /// From the command.
        batch: String,
        /// From the command: the saved chat's key.
        chat: String,
        /// Where its messages are now; `None` when they were removed (`skip`).
        moved_to: Option<ChatId>,
        /// Messages moved (or removed).
        messages: u64,
        /// Messages left where they were: their author already has a message at every
        /// millisecond of that second in the new chat (rare). Removing the import still
        /// removes them.
        #[serde(default)]
        not_moved: u64,
    },
    /// Answer to [`Command::CancelTelegramImport`]: the import is stopping, or was not
    /// saving.
    TelegramImportCancelled {
        /// From the command.
        request_id: RequestId,
    },
    /// Answer to [`Command::RemoveTelegramImport`].
    TelegramImportRemoved {
        /// From the command.
        request_id: RequestId,
        /// From the command.
        account: AccountId,
        /// From the command.
        batch: String,
        /// Messages removed.
        messages: u64,
    },
    /// Answer to [`Command::DiscardTelegramImport`].
    TelegramImportDiscarded {
        /// From the command.
        request_id: RequestId,
        /// From the command.
        account: AccountId,
        /// From the command.
        batch: String,
    },
    /// Answer to [`Command::LoadAttachment`]: the bytes, in memory.
    AttachmentData {
        /// From the command.
        request_id: RequestId,
        /// From the command.
        account: AccountId,
        /// From the command.
        chat: ChatId,
        /// From the command.
        message: MessageId,
        /// From the command.
        attachment: AttachmentId,
        /// From the command.
        variant: AttachmentVariant,
        /// The MIME type of `data`. For a thumbnail it can differ from the attachment's
        /// (a PNG thumbnail of a JPEG).
        content_type: String,
        /// The bytes, in standard base64 with padding, ready for a `data:` URL. At most
        /// [`ATTACHMENT_DATA_MAX_BYTES`](crate::chat::ATTACHMENT_DATA_MAX_BYTES) before
        /// encoding.
        data: String,
    },
    /// Answer to [`Command::OpenVideo`]: where the player reads the video.
    VideoReady {
        /// From the command.
        request_id: RequestId,
        /// From the command.
        account: AccountId,
        /// From the command.
        chat: ChatId,
        /// From the command.
        message: MessageId,
        /// From the command.
        attachment: AttachmentId,
        /// `http://127.0.0.1:<port>/<token>`, valid until [`Command::CloseVideo`].
        url: String,
        /// The video's MIME type.
        content_type: String,
        /// Its size in bytes.
        size_bytes: u64,
        /// It is still downloading (#238): the URL answers what has been checked so far,
        /// and a request for later bytes waits for them. A failed check cuts the answer
        /// off. Left out when the whole video was in before this answer.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        streaming: bool,
    },
    /// Answer to [`Command::CloseVideo`].
    VideoClosed {
        /// From the command.
        request_id: RequestId,
    },
    /// Answer to [`Command::VoiceNotePath`]: record into this file.
    VoiceNotePath {
        /// From the command.
        request_id: RequestId,
        /// An absolute path to an empty file only this user can read.
        path: String,
    },
    /// Answer to [`Command::DiscardVoiceNote`]: the recording is gone.
    VoiceNoteDiscarded {
        /// From the command.
        request_id: RequestId,
    },
    /// Answer to [`Command::OpenViewOnce`]: the photo or video, this once. Keep it in
    /// memory only while it shows.
    ViewOnceOpened {
        /// From the command.
        request_id: RequestId,
        /// From the command.
        account: AccountId,
        /// From the command.
        chat: ChatId,
        /// From the command.
        message: MessageId,
        /// The MIME type of `data`.
        content_type: String,
        /// The bytes, as [`Event::AttachmentData`]'s `data`.
        data: String,
    },
    /// Answer to [`Command::ImportBackup`]: the backup was found and the key opens it;
    /// the import runs on, and [`Event::BackupImport`] follows.
    BackupImportStarted {
        /// From the command.
        request_id: RequestId,
        /// From the command.
        account: AccountId,
        /// Which backup is imported: its folder's name, such as
        /// `signal-backup-2026-12-20-10-00-00` (the time it was made, on the phone's
        /// clock).
        snapshot: String,
    },
    /// Answer to [`Command::InspectBackup`].
    BackupInspected {
        /// From the command.
        request_id: RequestId,
        /// Which backup an import would read, as [`Event::BackupImportStarted`]'s.
        snapshot: String,
        /// Photos and files the backup has.
        media_files: u64,
        /// Their size on disk: about what copying them adds.
        media_bytes: u64,
        /// Photos and files the backup lists but its media folder lacks. They show as
        /// descriptions, or load from Signal's servers if those still have them.
        missing_files: u64,
    },
    /// Answer to [`Command::CreateBackup`]: the backup is being made, and
    /// [`Event::BackupCreate`] follows.
    BackupCreateStarted {
        /// From the command.
        request_id: RequestId,
        /// From the command.
        account: AccountId,
    },
    /// Pushed: how making a backup ([`Command::CreateBackup`]) is going:
    /// `waiting_for_phone` when the phone's media key isn't known yet, `writing`,
    /// `checking`, then exactly one of `done` or `failed`.
    BackupCreate {
        /// Whose backup.
        account: AccountId,
        /// Where it is.
        progress: crate::backup::BackupCreation,
    },
    /// Answer to [`Command::CancelBackupImport`].
    BackupImportCancelled {
        /// From the command.
        request_id: RequestId,
        /// From the command.
        account: AccountId,
        /// Whether an import was running: `false` if it had ended already.
        stopped: bool,
    },
    /// Pushed: how a backup import ([`Command::ImportBackup`]) is going. The states are a
    /// part of [`Event::HistoryImport`]'s: `importing`, `copying_media` when it copies
    /// the backup's photos and files (its last one says how many it couldn't), then
    /// exactly one of `done` or
    /// `failed` (`archive` when the backup can't be read, `not_saved` when the database
    /// refused it). Messages saved before a failure stay; importing again fills the
    /// rest. On `done`, list the chats again.
    BackupImport {
        /// Which account.
        account: AccountId,
        /// Where the import is.
        progress: HistoryImport,
    },
    /// Pushed: a message arrived or was sent (from any of our devices).
    MessageAdded {
        /// Whose chat.
        account: AccountId,
        /// The new message; `message.chat` says where.
        message: Message,
    },
    /// Pushed: a message changed (for example its status went from sent to delivered).
    MessageUpdated {
        /// Whose chat.
        account: AccountId,
        /// The message as it is now.
        message: Message,
    },
    /// Pushed: a message is gone from this device: we deleted it for ourselves, here or on
    /// another of our devices, or its disappearing timer ran out. Drop it from the
    /// timeline. (A delete for everyone is a [`Event::MessageUpdated`] with
    /// `extras.deleted` instead.)
    MessageRemoved {
        /// Whose chat.
        account: AccountId,
        /// Which chat.
        chat: ChatId,
        /// Which message.
        message: MessageId,
    },
    /// Pushed: a chat is gone from this device (deleted here or on another of our
    /// devices). Drop its row and close it if open. Its scheduled sends are dropped
    /// too, with no push of their own: drop them from any list of schedules.
    ChatRemoved {
        /// Whose chat.
        account: AccountId,
        /// Which chat.
        chat: ChatId,
    },
    /// Pushed: someone started or stopped typing in a chat. The core pushes
    /// `typing: false` itself when they stop, send a message, go quiet for
    /// [`TYPING_TIMEOUT_MS`], or our connection drops, so the UI needs no timer. In a group
    /// several people can type at once: one event per person.
    Typing {
        /// Whose chat.
        account: AccountId,
        /// Which chat.
        chat: ChatId,
        /// Who, as a stable opaque id: match `typing: false` to its `typing: true` by it.
        person: String,
        /// Their name, for "Ana is typing…"; `None` when not known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// Typing now, or stopped.
        typing: bool,
    },
    /// Pushed: how far the upload of a message's files has gone (#35), at most every
    /// [`UPLOAD_PROGRESS_EVERY_MS`] and once at the end, while the message is `sending`.
    /// Counts the message's files together, encrypted and padded, so `total_bytes` is a
    /// little more than their sizes and can grow a little as each file's upload starts.
    /// The last one has `sent_bytes == total_bytes`; the message's own update follows
    /// when it is sent. A failed upload just stops.
    UploadProgress {
        /// Whose message.
        account: AccountId,
        /// Which chat.
        chat: ChatId,
        /// Which message.
        message: MessageId,
        /// Bytes handed to the network so far.
        sent_bytes: u64,
        /// Bytes to send in all.
        total_bytes: u64,
    },
    /// Pushed while a streamed video downloads ([`Event::VideoReady`] with `streaming`,
    /// #238): how much of it has been checked and can be played, at most every
    /// [`VIDEO_PROGRESS_EVERY_MS`] and once when all of it is in (`have_bytes ==
    /// size_bytes`). A failed check or a closed video just stops it.
    VideoProgress {
        /// The video's URL, as [`Event::VideoReady`] gave it.
        url: String,
        /// Bytes checked and ready, from the start.
        have_bytes: u64,
        /// The video's size.
        size_bytes: u64,
    },
    /// Pushed: a chat-list row changed (new message, unread count, title).
    ChatUpdated {
        /// Whose chat.
        account: AccountId,
        /// The row as it is now.
        chat: ChatSummary,
    },
    /// A command failed, or a line could not be read as a command.
    Error {
        /// From the command, when it could be read.
        request_id: Option<RequestId>,
        /// What kind of failure, for code to match on.
        code: ErrorCode,
        /// For people. Never contains secrets or message content.
        message: String,
    },
}

impl Event {
    /// The request this event answers, if any.
    #[must_use]
    pub fn request_id(&self) -> Option<RequestId> {
        match self {
            Self::Pong { request_id }
            | Self::Info { request_id, .. }
            | Self::ProductionLinkSet { request_id, .. }
            | Self::Accounts { request_id, .. }
            | Self::Linked { request_id, .. }
            | Self::LinkCancelled { request_id }
            | Self::ReconnectStarted { request_id }
            | Self::Chats { request_id, .. }
            | Self::Messages { request_id, .. }
            | Self::SearchResults { request_id, .. }
            | Self::MessageSent { request_id, .. }
            | Self::Forwarded { request_id, .. }
            | Self::GroupMembers { request_id, .. }
            | Self::Contacts { request_id, .. }
            | Self::DirectChatOpened { request_id, .. }
            | Self::SendRetried { request_id, .. }
            | Self::MessageEdited { request_id, .. }
            | Self::Reacted { request_id, .. }
            | Self::MessageDeleted { request_id, .. }
            | Self::ChatAccepted { request_id, .. }
            | Self::ChatBlocked { request_id, .. }
            | Self::ChatUnblocked { request_id, .. }
            | Self::ChatDeleted { request_id, .. }
            | Self::TypingSent { request_id, .. }
            | Self::ChatTimerSet { request_id, .. }
            | Self::ReadReceipts { request_id, .. }
            | Self::ReadReceiptsSet { request_id, .. }
            | Self::SafetyNumber { request_id, .. }
            | Self::SafetyNumberAccepted { request_id, .. }
            | Self::HeldPeople { request_id, .. }
            | Self::Scheduled { request_id, .. }
            | Self::ScheduledSends { request_id, .. }
            | Self::ScheduleCancelled { request_id, .. }
            | Self::MarkedRead { request_id, .. }
            | Self::ChatStateSaved { request_id, .. }
            | Self::AttachmentData { request_id, .. }
            | Self::VideoReady { request_id, .. }
            | Self::VideoClosed { request_id, .. }
            | Self::VoiceNotePath { request_id, .. }
            | Self::VoiceNoteDiscarded { request_id, .. }
            | Self::ViewOnceOpened { request_id, .. }
            | Self::BackupImportStarted { request_id, .. }
            | Self::BackupImportCancelled { request_id, .. }
            | Self::BackupInspected { request_id, .. }
            | Self::BackupCreateStarted { request_id, .. }
            | Self::TelegramStaged { request_id, .. }
            | Self::TelegramMatchSet { request_id, .. }
            | Self::TelegramImportDiscarded { request_id, .. }
            | Self::TelegramImported { request_id, .. }
            | Self::TelegramImports { request_id, .. }
            | Self::TelegramImportRemoved { request_id, .. }
            | Self::TelegramImportCancelled { request_id }
            | Self::TelegramImportMatchSet { request_id, .. }
            | Self::Log { request_id, .. } => Some(*request_id),
            Self::StartupState { request_id, .. }
            | Self::AppLock { request_id, .. }
            | Self::ConnectionState { request_id, .. }
            | Self::Error { request_id, .. } => *request_id,
            Self::LinkUrl { .. }
            | Self::MessageAdded { .. }
            | Self::MessageUpdated { .. }
            | Self::MessageRemoved { .. }
            | Self::ChatRemoved { .. }
            | Self::Typing { .. }
            | Self::UploadProgress { .. }
            | Self::VideoProgress { .. }
            | Self::ScheduledSent { .. }
            | Self::ScheduledUpdated { .. }
            | Self::ChatUpdated { .. }
            | Self::AccountUpdated { .. }
            | Self::HistoryImport { .. }
            | Self::BackupImport { .. }
            | Self::BackupCreate { .. }
            | Self::TelegramStaging { .. }
            | Self::TelegramCommitting { .. } => None,
        }
    }

    /// Which event this is.
    #[must_use]
    pub fn kind(&self) -> EventKind {
        self.into()
    }
}

/// The startup steps from `SPEC.md` ("Startup"), in order: a later step compares greater.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, IntoStaticStr,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum StartupState {
    /// The core thread is up; the backend is not yet.
    Starting,
    /// Reading the database key from the OS keyring.
    Keyring,
    /// Opening the encrypted database.
    OpenDatabase,
    /// Showing the UI from the database, before the network.
    ShowCachedUi,
    /// Connecting to Signal.
    Connect,
    /// Receiving what arrived while Lunfa was closed.
    DrainQueue,
    /// Everything is up.
    Ready,
}

impl StartupState {
    /// The snake-case name, as used on the wire.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        self.into()
    }
}

/// Why startup stopped, in [`Event::StartupState`]'s `failure`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartupFailure {
    /// What kind of failure, for code to match on: [`ErrorCode::Timeout`] when the
    /// keyring did not answer in time, [`ErrorCode::Backend`] for most others.
    pub code: ErrorCode,
    /// The account the step failed for; `None` when it is not about one account.
    pub account: Option<AccountId>,
    /// For people: what went wrong and, when known, what to do. Never contains secrets or
    /// message content.
    pub reason: String,
}

/// An account's connection to Signal, from [`Event::ConnectionState`].
///
/// Only `connected` means what the UI shows is current. While `catching_up`, messages
/// that arrive are ones queued while Lunfa was away: store and show them, but don't
/// notify for them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, IntoStaticStr)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum ConnectionState {
    /// Not connected, and not trying right now: the network dropped and a retry waits.
    Offline,
    /// Opening a connection.
    Connecting,
    /// Connected, receiving what was queued while we were away.
    CatchingUp,
    /// Connected and caught up: new messages are live.
    Connected,
    /// Signal refused this device: it was unlinked, from the phone or by Signal (#50).
    /// Nothing arrives and every send answers `not_allowed` until the account is linked
    /// again ([`Command::LinkDevice`] with its `account`); its history stays readable.
    /// Lunfa doesn't retry, and pushes this again at each start until then.
    Unlinked,
}

impl ConnectionState {
    /// The snake-case name, as used on the wire.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        self.into()
    }
}

/// Where a history import is, in [`Event::HistoryImport`]. On the wire an object whose
/// `state` says which, with the state's fields beside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum HistoryImport {
    /// Linked; the phone is packing its history. This can take minutes on a phone with a
    /// lot of it, and the phone shows its own progress.
    WaitingForPhone,
    /// Downloading the encrypted history archive.
    Downloading {
        /// Bytes received so far.
        received_bytes: u64,
        /// The archive's size, when Signal's CDN says it.
        total_bytes: Option<u64>,
    },
    /// Saving messages into the account's database.
    Importing {
        /// Messages saved so far.
        messages: u64,
    },
    /// A backup import ([`Event::BackupImport`]) copying the backup's photos and files
    /// into the account's database, after its messages. Pushed at most every
    /// [`MEDIA_PROGRESS_EVERY_MS`]; the last one, with `copied_files + left_files ==
    /// total_files`, comes just before `done`.
    CopyingMedia {
        /// Copied so far.
        copied_files: u64,
        /// Left in the backup folder so far: too big to keep in the database, or
        /// unreadable. They still load from the folder while it is there.
        left_files: u64,
        /// All the photos and files to copy.
        total_files: u64,
        /// How far through `total_bytes` the copy is.
        copied_bytes: u64,
        /// The size of them all, on disk.
        total_bytes: u64,
    },
    /// Finished. Some messages are skipped on purpose (disappearing, view-once, SMS);
    /// `skipped` counts them.
    Done {
        /// Chats imported.
        chats: u64,
        /// Messages imported (new or merged into ones already here).
        messages: u64,
        /// Items left out on purpose or unreadable.
        skipped: u64,
    },
    /// The phone linked without sending history (the user chose not to transfer).
    NoHistory,
    /// Stopped. Messages already saved stay; the account works without the rest.
    Failed {
        /// Why.
        reason: HistoryImportFailure,
    },
}

/// How often [`HistoryImport::CopyingMedia`] is pushed at most, in milliseconds.
pub const MEDIA_PROGRESS_EVERY_MS: u64 = 250;

/// Why a history import stopped, in [`HistoryImport::Failed`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, IntoStaticStr)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum HistoryImportFailure {
    /// The phone didn't send the archive in time.
    PhoneTimedOut,
    /// The phone asked to link again instead.
    PhoneRelinked,
    /// The archive could not be downloaded.
    Download,
    /// The archive could not be decrypted or read.
    Archive,
    /// The archive was read but the account's database was not open to save it.
    NotSaved,
}

/// One linked account, as listed by [`Command::ListAccounts`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountSummary {
    /// Lunfa's local id for it.
    pub id: AccountId,
    /// The name to show for the account: the profile name its owner set in Signal.
    /// `None` until the backend knows it; show the id then. Never a phone number. Left
    /// out of the JSON when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Why the account didn't open, for people (never a key or a path), while Lunfa goes
    /// on without it; `None` when it is open. Set in [`Event::Accounts`] and pushed with
    /// [`Event::AccountUpdated`] when it breaks or opens on a retry
    /// ([`Command::RetryStartup`]). Left out of the JSON when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// Why a command failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, IntoStaticStr)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum ErrorCode {
    /// The input was not a valid command.
    InvalidCommand,
    /// Too big: an input line longer than [`crate::session::MAX_LINE_BYTES`], or an
    /// attachment larger than
    /// [`ATTACHMENT_DATA_MAX_BYTES`](crate::chat::ATTACHMENT_DATA_MAX_BYTES).
    TooLarge,
    /// The core's queue is full; try again.
    Busy,
    /// The core is shutting down or gone.
    Unavailable,
    /// The Signal backend reported a failure.
    Backend,
    /// The command did not finish in time.
    Timeout,
    /// The account, chat or message does not exist.
    NotFound,
    /// This backend cannot do that yet.
    Unsupported,
    /// A rule refused it and nothing was sent: the send allow-list (the testing guard in
    /// `AGENTS.md`) does not name this chat, or the message can't be edited (not ours,
    /// not sent yet, or older than [`EDIT_WINDOW_MS`]).
    NotAllowed,
    /// The account's key is protected by a passphrase: send [`Command::UsePassphrase`].
    PassphraseNeeded,
    /// The passphrase does not open the account's key (or its key file was changed).
    WrongPassphrase,
    /// The keyring failed while a key was moved into or out of it.
    Keyring,
    /// The app lock is on, but the keyring still holds an old copy of a key under the
    /// name every data folder shared before 27/12/2026: see [`Command::EnableAppLock`].
    OldKeyCopies,
    /// Another Lunfa is running on the same data: startup waits, and goes on by itself
    /// once that one quits.
    AlreadyRunning,
    /// Stopped on request: a link stopped by [`Command::CancelLink`].
    Cancelled,
    /// Nothing was sent: the safety number with someone in the chat changed, and the
    /// message waits until it is accepted ([`Command::AcceptSafetyNumber`]). The message
    /// names who.
    UntrustedIdentity,
    /// A send failed after it may have gone out: the connection dropped once the message
    /// was encrypted. The message stays in its chat as failed, with
    /// [`Command::RetrySend`]; a retry uses the same time, so it never arrives twice.
    MaybeSent,
}

/// What the registry says about one command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandInfo {
    /// Which command.
    pub kind: CommandKind,
    /// The wire name (the JSON `type`).
    pub name: &'static str,
    /// One line for people.
    pub summary: &'static str,
    /// The event that answers it on success. Any command can get [`Event::Error`] instead.
    pub reply: EventKind,
}

impl CommandKind {
    /// The registry entry for this command. The match is exhaustive, so a new command does
    /// not compile until it has one.
    #[must_use]
    pub fn info(self) -> CommandInfo {
        let (summary, reply) = match self {
            Self::Ping => (
                "Check that the core is alive and answering.",
                EventKind::Pong,
            ),
            Self::GetInfo => (
                "Ask for the core's version, protocol version and backend.",
                EventKind::Info,
            ),
            Self::SetProductionLink => (
                "Let a real (production) account link, or stop letting it; release builds only.",
                EventKind::ProductionLinkSet,
            ),
            Self::GetStartupState => (
                "Ask where startup is (keyring, database, connection, ...).",
                EventKind::StartupState,
            ),
            Self::RetryStartup => (
                "Run the startup step that failed again; progress follows as startup_state.",
                EventKind::StartupState,
            ),
            Self::UsePassphrase => (
                "Open the databases with a passphrase instead of the keyring; progress follows as startup_state.",
                EventKind::StartupState,
            ),
            Self::GetAppLock => (
                "Ask whether the app lock is on and the window locked.",
                EventKind::AppLock,
            ),
            Self::EnableAppLock => (
                "Turn the app lock on: keys move from the keyring into passphrase-protected files.",
                EventKind::AppLock,
            ),
            Self::ChangeAppLock => ("Change the app lock's passphrase.", EventKind::AppLock),
            Self::DisableAppLock => (
                "Turn the app lock off: keys go back into the keyring.",
                EventKind::AppLock,
            ),
            Self::LockApp => (
                "Lock the window (the core keeps running).",
                EventKind::AppLock,
            ),
            Self::UnlockApp => (
                "Unlock the window with the app lock's passphrase.",
                EventKind::AppLock,
            ),
            Self::GetLog => (
                "Read this run's newest log lines (no message text, numbers or keys).",
                EventKind::Log,
            ),
            Self::GetConnectionState => (
                "Ask whether an account is offline, connecting, catching up or connected.",
                EventKind::ConnectionState,
            ),
            Self::Reconnect => (
                "Reconnect to Signal now, after a network change, instead of waiting.",
                EventKind::ReconnectStarted,
            ),
            Self::ListAccounts => (
                "List the Signal accounts Lunfa has linked.",
                EventKind::Accounts,
            ),
            Self::LinkDevice => (
                "Link to a Signal account as a secondary device (sends link_url first); with account, link an unlinked one again.",
                EventKind::Linked,
            ),
            Self::CancelLink => (
                "Stop a running link; it answers cancelled and leaves nothing behind.",
                EventKind::LinkCancelled,
            ),
            Self::ListChats => (
                "List an account's chats, most recent activity first.",
                EventKind::Chats,
            ),
            Self::LoadMessages => (
                "Load a window of a chat's messages, oldest first (`before`/`after` scroll, `around` jumps).",
                EventKind::Messages,
            ),
            Self::Search => (
                "Search messages and chat titles across accounts, offline, newest first.",
                EventKind::SearchResults,
            ),
            Self::SendText => (
                "Send a text message, optionally replying to one; progress follows as message_updated.",
                EventKind::MessageSent,
            ),
            Self::SendFiles => (
                "Send files as one message with an optional caption; the upload follows as message_updated.",
                EventKind::MessageSent,
            ),
            Self::ForwardMessage => (
                "Forward a message to up to 5 chats, with an optional comment after it.",
                EventKind::Forwarded,
            ),
            Self::ListGroupMembers => (
                "List a group's members, to pick whom to mention.",
                EventKind::GroupMembers,
            ),
            Self::ListContacts => (
                "List the contacts the account can start a chat with, by name.",
                EventKind::Contacts,
            ),
            Self::OpenDirectChat => (
                "Open the one-to-one chat with a contact, making it if needed.",
                EventKind::DirectChatOpened,
            ),
            Self::RetrySend => (
                "Send our group message again to the members it missed.",
                EventKind::SendRetried,
            ),
            Self::EditText => (
                "Edit one of our sent text messages (within 24 hours of sending).",
                EventKind::MessageEdited,
            ),
            Self::React => (
                "React to a message with an emoji, or take our reaction off.",
                EventKind::Reacted,
            ),
            Self::DeleteMessage => (
                "Delete a message for us, or one of ours for everyone (within 24 hours).",
                EventKind::MessageDeleted,
            ),
            Self::AcceptChat => (
                "Accept a message request: they get receipts, typing and our profile from now on.",
                EventKind::ChatAccepted,
            ),
            Self::BlockChat => (
                "Block the person in a direct chat; the chat stays, marked blocked.",
                EventKind::ChatBlocked,
            ),
            Self::UnblockChat => (
                "Unblock the person in a direct chat.",
                EventKind::ChatUnblocked,
            ),
            Self::DeleteChat => (
                "Delete a chat and its messages from this device (chat_removed is pushed).",
                EventKind::ChatDeleted,
            ),
            Self::SetTyping => (
                "Say whether we are typing in a chat (the core throttles it).",
                EventKind::TypingSent,
            ),
            Self::SetChatTimer => (
                "Set or turn off a chat's disappearing-message timer.",
                EventKind::ChatTimerSet,
            ),
            Self::GetReadReceipts => (
                "Ask an account's read-receipt list and its Signal read-receipt setting.",
                EventKind::ReadReceipts,
            ),
            Self::GetSafetyNumber => (
                "Show the safety number with a person: 60 digits and a QR code's bytes.",
                EventKind::SafetyNumber,
            ),
            Self::AcceptSafetyNumber => (
                "Accept that a person's safety number changed, so sends to them go again.",
                EventKind::SafetyNumberAccepted,
            ),
            Self::ListHeldPeople => (
                "List who in a chat has a changed safety number that holds sends there.",
                EventKind::HeldPeople,
            ),
            Self::SetReadReceipts => (
                "Put a person on the read-receipt list (they get receipts with Signal's setting off), or take them off.",
                EventKind::ReadReceiptsSet,
            ),
            Self::ScheduleSend => (
                "Schedule a text for later; Lunfa sends it while running (scheduled_sent is pushed then).",
                EventKind::Scheduled,
            ),
            Self::ListScheduled => (
                "List an account's scheduled sends, soonest first.",
                EventKind::ScheduledSends,
            ),
            Self::EditScheduled => (
                "Change a scheduled send's text and time; a missed or failed one waits again.",
                EventKind::Scheduled,
            ),
            Self::SendScheduledNow => (
                "Send a scheduled message now (a missed or failed one, say).",
                EventKind::MessageSent,
            ),
            Self::CancelScheduled => ("Drop a scheduled send.", EventKind::ScheduleCancelled),
            Self::MarkRead => (
                "Mark a chat read up to a message; the new unread count follows as chat_updated.",
                EventKind::MarkedRead,
            ),
            Self::SetDraft => (
                "Keep a chat's unsent draft on this device (empty clears it).",
                EventKind::ChatStateSaved,
            ),
            Self::SetScrollAnchor => (
                "Keep where a chat's timeline was left on this device (no message clears it).",
                EventKind::ChatStateSaved,
            ),
            Self::LoadAttachment => (
                "Load an attachment's thumbnail or whole file, in memory (base64).",
                EventKind::AttachmentData,
            ),
            Self::OpenVideo => (
                "Serve a video attachment to the player on a loopback URL, from memory.",
                EventKind::VideoReady,
            ),
            Self::CloseVideo => (
                "Stop serving a video opened with open_video.",
                EventKind::VideoClosed,
            ),
            Self::VoiceNotePath => (
                "Make an empty file to record a voice note into, for send_files with voice.",
                EventKind::VoiceNotePath,
            ),
            Self::DiscardVoiceNote => (
                "Throw away a recording made with voice_note_path.",
                EventKind::VoiceNoteDiscarded,
            ),
            Self::OpenViewOnce => (
                "Open a view-once photo or video, once (base64); then it is gone.",
                EventKind::ViewOnceOpened,
            ),
            Self::ImportBackup => (
                "Import a Signal on-device backup folder into an account's history; progress follows as backup_import.",
                EventKind::BackupImportStarted,
            ),
            Self::CancelBackupImport => (
                "Stop an account's backup import; what it saved stays.",
                EventKind::BackupImportCancelled,
            ),
            Self::InspectBackup => (
                "Count a backup folder's photos and files and their size, before importing it.",
                EventKind::BackupInspected,
            ),
            Self::CreateBackup => (
                "Make a Signal on-device backup of an account's history that a phone can restore; progress follows as backup_create.",
                EventKind::BackupCreateStarted,
            ),
            Self::StageTelegramImport => (
                "Read a Telegram Desktop export into staging and suggest a Signal chat for each of its chats.",
                EventKind::TelegramStaged,
            ),
            Self::GetTelegramStaged => (
                "Show the account's staged Telegram import again.",
                EventKind::TelegramStaged,
            ),
            Self::SetTelegramMatch => (
                "Choose where one staged Telegram chat goes: a Signal chat, a local chat, or nowhere.",
                EventKind::TelegramMatchSet,
            ),
            Self::CommitTelegramImport => (
                "Save a staged Telegram import into the history, media included; all or nothing.",
                EventKind::TelegramImported,
            ),
            Self::SetTelegramImportMatch => (
                "Move one chat of a saved Telegram import to another chat, a local one, or out.",
                EventKind::TelegramImportMatchSet,
            ),
            Self::CancelTelegramImport => (
                "Stop a Telegram import that is saving; what it saved is removed.",
                EventKind::TelegramImportCancelled,
            ),
            Self::ListTelegramImports => (
                "List the Telegram imports saved into the account's history.",
                EventKind::TelegramImports,
            ),
            Self::RemoveTelegramImport => (
                "Remove everything one saved Telegram import brought.",
                EventKind::TelegramImportRemoved,
            ),
            Self::DiscardTelegramImport => (
                "Drop a staged Telegram import.",
                EventKind::TelegramImportDiscarded,
            ),
        };
        CommandInfo {
            kind: self,
            name: self.into(),
            summary,
            reply,
        }
    }

    /// A valid example of this command, for docs and tests.
    #[must_use]
    pub fn example(self, request_id: RequestId) -> Command {
        match self {
            Self::Ping => Command::Ping { request_id },
            Self::GetInfo => Command::GetInfo { request_id },
            Self::SetProductionLink => Command::SetProductionLink {
                request_id,
                on: false,
            },
            Self::GetStartupState => Command::GetStartupState { request_id },
            Self::RetryStartup => Command::RetryStartup { request_id },
            Self::UsePassphrase => Command::UsePassphrase {
                request_id,
                passphrase: Passphrase::new("correct horse battery".to_owned()),
            },
            Self::GetAppLock => Command::GetAppLock { request_id },
            Self::EnableAppLock => Command::EnableAppLock {
                request_id,
                passphrase: Passphrase::new("correct horse battery".to_owned()),
                remove_old_key_copies: false,
            },
            Self::ChangeAppLock => Command::ChangeAppLock {
                request_id,
                old_passphrase: Passphrase::new("correct horse battery".to_owned()),
                new_passphrase: Passphrase::new("battery staple horse".to_owned()),
            },
            Self::DisableAppLock => Command::DisableAppLock {
                request_id,
                passphrase: Passphrase::new("battery staple horse".to_owned()),
            },
            Self::LockApp => Command::LockApp { request_id },
            Self::UnlockApp => Command::UnlockApp {
                request_id,
                passphrase: Passphrase::new("correct horse battery".to_owned()),
            },
            Self::GetLog => Command::GetLog {
                request_id,
                limit: 50,
            },
            Self::GetConnectionState => Command::GetConnectionState {
                request_id,
                account: example_account(),
            },
            Self::Reconnect => Command::Reconnect {
                request_id,
                account: None,
            },
            Self::ListAccounts => Command::ListAccounts { request_id },
            Self::LinkDevice => Command::LinkDevice {
                request_id,
                device_name: "Lunfa".to_owned(),
                timeout_secs: 60,
                history: true,
                account: None,
            },
            Self::CancelLink => Command::CancelLink {
                request_id,
                link: RequestId(request_id.0.saturating_sub(1)),
            },
            Self::ListChats => Command::ListChats {
                request_id,
                account: example_account(),
            },
            Self::LoadMessages => Command::LoadMessages {
                request_id,
                account: example_account(),
                chat: example_chat(),
                before: None,
                after: None,
                around: None,
                limit: 20,
            },
            Self::Search => Command::Search {
                request_id,
                query: "asado".to_owned(),
                account: None,
                chat: None,
                sender: None,
                kind: None,
                from_ms: None,
                to_ms: None,
                before: None,
                limit: 20,
            },
            Self::SendText => Command::SendText {
                request_id,
                account: example_account(),
                chat: example_chat(),
                text: "hola".to_owned(),
                quote: Some(MessageId::new_unchecked(crate::fake::DEMO_EXAMPLE_MESSAGE)),
                mentions: Vec::new(),
            },
            Self::SendFiles => Command::SendFiles {
                request_id,
                account: example_account(),
                chat: example_chat(),
                files: vec!["/home/ana/Pictures/asado.jpg".to_owned()],
                text: "el asado del sábado".to_owned(),
                quote: None,
                view_once: false,
                voice: false,
                duration_ms: None,
            },
            Self::ForwardMessage => Command::ForwardMessage {
                request_id,
                account: example_account(),
                chat: example_chat(),
                message: MessageId::new_unchecked(crate::fake::DEMO_EXAMPLE_MESSAGE),
                to: vec![ChatId::new_unchecked(crate::fake::DEMO_ATTACHMENT_CHAT)],
                comment: Some("mirá esto".to_owned()),
            },
            Self::ListGroupMembers => Command::ListGroupMembers {
                request_id,
                account: example_account(),
                chat: ChatId::new_unchecked("group-asado"),
            },
            Self::ListContacts => Command::ListContacts {
                request_id,
                account: example_account(),
                query: Some("ana".to_owned()),
            },
            Self::OpenDirectChat => Command::OpenDirectChat {
                request_id,
                account: example_account(),
                recipient: ChatId::new_unchecked("chat-ana"),
            },
            Self::RetrySend => Command::RetrySend {
                request_id,
                account: example_account(),
                chat: ChatId::new_unchecked("group-asado"),
                message: MessageId::new_unchecked(crate::fake::DEMO_RETRY_MESSAGE),
            },
            Self::EditText => Command::EditText {
                request_id,
                account: example_account(),
                chat: example_chat(),
                message: MessageId::new_unchecked(crate::fake::DEMO_EDITABLE_MESSAGE),
                text: "hola de nuevo".to_owned(),
                mentions: Vec::new(),
            },
            Self::React => Command::React {
                request_id,
                account: example_account(),
                chat: example_chat(),
                message: MessageId::new_unchecked(crate::fake::DEMO_EXAMPLE_MESSAGE),
                emoji: "👍".to_owned(),
                remove: false,
            },
            Self::DeleteMessage => Command::DeleteMessage {
                request_id,
                account: example_account(),
                chat: example_chat(),
                message: MessageId::new_unchecked(crate::fake::DEMO_EDITABLE_MESSAGE),
                for_everyone: true,
            },
            Self::AcceptChat => Command::AcceptChat {
                request_id,
                account: example_account(),
                chat: ChatId::new_unchecked(crate::fake::DEMO_REQUEST_CHAT),
            },
            Self::BlockChat => Command::BlockChat {
                request_id,
                account: example_account(),
                chat: ChatId::new_unchecked(crate::fake::DEMO_REQUEST_CHAT),
            },
            Self::UnblockChat => Command::UnblockChat {
                request_id,
                account: example_account(),
                chat: ChatId::new_unchecked(crate::fake::DEMO_REQUEST_CHAT),
            },
            Self::DeleteChat => Command::DeleteChat {
                request_id,
                account: example_account(),
                chat: ChatId::new_unchecked(crate::fake::DEMO_REQUEST_CHAT),
            },
            Self::SetTyping => Command::SetTyping {
                request_id,
                account: example_account(),
                chat: example_chat(),
                typing: true,
            },
            Self::SetChatTimer => Command::SetChatTimer {
                request_id,
                account: example_account(),
                chat: example_chat(),
                seconds: Some(CHAT_TIMER_EXAMPLE_S),
            },
            Self::GetReadReceipts => Command::GetReadReceipts {
                request_id,
                account: example_account(),
            },
            Self::SetReadReceipts => Command::SetReadReceipts {
                request_id,
                account: example_account(),
                chat: example_chat(),
                on: true,
            },
            Self::GetSafetyNumber => Command::GetSafetyNumber {
                request_id,
                account: example_account(),
                chat: example_chat(),
            },
            Self::AcceptSafetyNumber => Command::AcceptSafetyNumber {
                request_id,
                account: example_account(),
                chat: example_chat(),
            },
            Self::ListHeldPeople => Command::ListHeldPeople {
                request_id,
                account: example_account(),
                chat: example_chat(),
            },
            Self::ScheduleSend => Command::ScheduleSend {
                request_id,
                account: example_account(),
                chat: example_chat(),
                text: "feliz cumple 🎂".to_owned(),
                quote: None,
                send_at_ms: EXAMPLE_SEND_AT_MS,
                files: Vec::new(),
            },
            Self::ListScheduled => Command::ListScheduled {
                request_id,
                account: example_account(),
            },
            Self::EditScheduled => Command::EditScheduled {
                request_id,
                account: example_account(),
                id: ScheduleId::new_unchecked(crate::fake::DEMO_SCHEDULED),
                text: "¡feliz cumple! 🎂".to_owned(),
                send_at_ms: EXAMPLE_SEND_AT_MS,
            },
            Self::SendScheduledNow => Command::SendScheduledNow {
                request_id,
                account: example_account(),
                id: ScheduleId::new_unchecked(crate::fake::DEMO_SCHEDULED_SECOND),
            },
            Self::CancelScheduled => Command::CancelScheduled {
                request_id,
                account: example_account(),
                id: ScheduleId::new_unchecked(crate::fake::DEMO_SCHEDULED),
            },
            Self::MarkRead => Command::MarkRead {
                request_id,
                account: example_account(),
                chat: example_chat(),
                up_to: MessageId::new_unchecked(crate::fake::DEMO_EXAMPLE_MESSAGE),
            },
            Self::SetDraft => Command::SetDraft {
                request_id,
                account: example_account(),
                chat: example_chat(),
                text: "nos vemos el sáb".to_owned(),
            },
            Self::SetScrollAnchor => Command::SetScrollAnchor {
                request_id,
                account: example_account(),
                chat: example_chat(),
                message: Some(MessageId::new_unchecked(crate::fake::DEMO_EXAMPLE_MESSAGE)),
                offset: -24,
            },
            Self::LoadAttachment => Command::LoadAttachment {
                request_id,
                account: example_account(),
                chat: ChatId::new_unchecked(crate::fake::DEMO_ATTACHMENT_CHAT),
                message: MessageId::new_unchecked(crate::fake::DEMO_ATTACHMENT_MESSAGE),
                attachment: AttachmentId::new_unchecked(crate::fake::DEMO_ATTACHMENT),
                variant: AttachmentVariant::Thumbnail,
            },
            Self::OpenVideo => Command::OpenVideo {
                request_id,
                account: example_account(),
                chat: ChatId::new_unchecked(crate::fake::DEMO_ATTACHMENT_CHAT),
                message: MessageId::new_unchecked(crate::fake::DEMO_VIDEO_MESSAGE),
                attachment: AttachmentId::new_unchecked(crate::fake::DEMO_VIDEO_ATTACHMENT),
            },
            Self::CloseVideo => Command::CloseVideo {
                request_id,
                url: "http://127.0.0.1:1/v/0".to_owned(),
            },
            Self::VoiceNotePath => Command::VoiceNotePath {
                request_id,
                account: example_account(),
                extension: "m4a".to_owned(),
            },
            Self::DiscardVoiceNote => Command::DiscardVoiceNote {
                request_id,
                path: "/home/me/.local/share/lunfa/staging/tmp/voice/voice-0123456789abcdef0123456789abcdef.m4a".to_owned(),
            },
            Self::OpenViewOnce => Command::OpenViewOnce {
                request_id,
                account: example_account(),
                chat: ChatId::new_unchecked(crate::fake::DEMO_ATTACHMENT_CHAT),
                message: MessageId::new_unchecked(crate::fake::DEMO_VIEW_ONCE_MESSAGE),
            },
            Self::ImportBackup => Command::ImportBackup {
                request_id,
                account: example_account(),
                folder: crate::backup::DEMO_BACKUP_PATH.to_owned(),
                recovery_key: crate::backup::demo_recovery_key(),
                media: crate::backup::BackupMedia::Copy,
            },
            Self::CancelBackupImport => Command::CancelBackupImport {
                request_id,
                account: example_account(),
            },
            Self::InspectBackup => Command::InspectBackup {
                request_id,
                folder: crate::backup::DEMO_BACKUP_PATH.to_owned(),
            },
            Self::CreateBackup => Command::CreateBackup {
                request_id,
                account: example_account(),
                folder: crate::backup::DEMO_BACKUP_TARGET.to_owned(),
            },
            Self::StageTelegramImport => Command::StageTelegramImport {
                request_id,
                account: example_account(),
                path: crate::telegram::stage::DEMO_TELEGRAM_PATH.to_owned(),
            },
            Self::GetTelegramStaged => Command::GetTelegramStaged {
                request_id,
                account: example_account(),
            },
            Self::SetTelegramMatch => Command::SetTelegramMatch {
                request_id,
                account: example_account(),
                batch: crate::telegram::stage::DEMO_TELEGRAM_BATCH.to_owned(),
                chat: "9002".to_owned(),
                choice: TelegramChoice::Signal {
                    chat: ChatId::new_unchecked("chat-martin"),
                },
            },
            Self::CommitTelegramImport => Command::CommitTelegramImport {
                request_id,
                account: example_account(),
                batch: crate::telegram::stage::DEMO_TELEGRAM_BATCH.to_owned(),
            },
            Self::SetTelegramImportMatch => Command::SetTelegramImportMatch {
                request_id,
                account: example_account(),
                batch: crate::telegram::stage::DEMO_TELEGRAM_BATCH.to_owned(),
                chat: "9002".to_owned(),
                choice: TelegramChoice::Local,
            },
            Self::CancelTelegramImport => Command::CancelTelegramImport {
                request_id,
                account: example_account(),
                batch: crate::telegram::stage::DEMO_TELEGRAM_BATCH.to_owned(),
            },
            Self::ListTelegramImports => Command::ListTelegramImports {
                request_id,
                account: example_account(),
            },
            Self::RemoveTelegramImport => Command::RemoveTelegramImport {
                request_id,
                account: example_account(),
                batch: crate::telegram::stage::DEMO_TELEGRAM_BATCH.to_owned(),
            },
            Self::DiscardTelegramImport => Command::DiscardTelegramImport {
                request_id,
                account: example_account(),
                batch: crate::telegram::stage::DEMO_TELEGRAM_BATCH.to_owned(),
            },
        }
    }
}

/// The demo backend's account and chat, so the examples run against `--backend demo`.
/// The examples' time to send at: 01/01/2100, always ahead.
const EXAMPLE_SEND_AT_MS: u64 = 4_102_444_800_000;

fn example_account() -> AccountId {
    AccountId::new_unchecked(crate::fake::DEMO_ACCOUNT)
}

fn example_chat() -> ChatId {
    ChatId::new_unchecked(crate::fake::DEMO_EXAMPLE_CHAT)
}

impl EventKind {
    /// The wire name (the JSON `type`).
    #[must_use]
    pub fn name(self) -> &'static str {
        self.into()
    }
}

/// Every command, in declaration order.
pub fn registry() -> impl Iterator<Item = CommandInfo> {
    CommandKind::iter().map(CommandKind::info)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn every_command_kind_is_in_the_registry_once() {
        let names: Vec<_> = registry().map(|info| info.name).collect();
        let unique: HashSet<_> = names.iter().collect();
        assert_eq!(names.len(), unique.len(), "duplicate names: {names:?}");
        for kind in CommandKind::iter() {
            assert!(registry().any(|info| info.kind == kind), "{kind:?} missing");
        }
    }

    #[test]
    fn examples_match_their_kind_and_round_trip_through_json() {
        for info in registry() {
            let example = info.kind.example(RequestId(42));
            assert_eq!(example.kind(), info.kind);
            assert_eq!(example.request_id(), RequestId(42));

            let json = serde_json::to_value(&example).unwrap();
            assert_eq!(json["type"], info.name, "wire name must match the registry");
            let back: Command = serde_json::from_value(json).unwrap();
            assert_eq!(back, example);
        }
    }

    #[test]
    fn unknown_fields_are_rejected() {
        let res = serde_json::from_str::<Command>(r#"{"type":"ping","request_id":1,"x":2}"#);
        assert!(res.is_err());
    }

    #[test]
    fn event_request_ids() {
        let ev = Event::StartupState {
            request_id: None,
            state: StartupState::Ready,
            account: None,
            elapsed_ms: 0,
            failure: None,
        };
        assert_eq!(ev.request_id(), None);
        assert_eq!(ev.kind(), EventKind::StartupState);
        let ev = Event::Pong {
            request_id: RequestId(3),
        };
        assert_eq!(ev.request_id(), Some(RequestId(3)));
        let ev = Event::LinkUrl {
            for_request: RequestId(4),
            url: "sgnl://linkdevice".into(),
            expires_in_secs: LINK_CODE_SECS,
        };
        assert_eq!(ev.request_id(), None, "progress is not the answer");
    }

    #[test]
    fn a_startup_failure_reads_the_same_on_the_wire() {
        let ev = Event::StartupState {
            request_id: None,
            state: StartupState::Keyring,
            account: Some(AccountId::new_unchecked("acc-1")),
            elapsed_ms: 60_000,
            failure: Some(StartupFailure {
                code: ErrorCode::Timeout,
                account: Some(AccountId::new_unchecked("acc-1")),
                reason: "the keyring did not answer within 60 s".into(),
            }),
        };
        let json = serde_json::to_value(&ev).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "type": "startup_state",
                "request_id": null,
                "state": "keyring",
                "account": "acc-1",
                "elapsed_ms": 60000,
                "failure": {
                    "code": "timeout",
                    "account": "acc-1",
                    "reason": "the keyring did not answer within 60 s",
                },
            })
        );
        assert_eq!(serde_json::from_value::<Event>(json).unwrap(), ev);
    }

    #[test]
    fn log_limit_defaults_when_left_out() {
        let cmd: Command = serde_json::from_str(r#"{"type":"get_log","request_id":1}"#).unwrap();
        assert_eq!(
            cmd,
            Command::GetLog {
                request_id: RequestId(1),
                limit: LOG_LINES_DEFAULT,
            }
        );
    }

    #[test]
    fn connection_state_on_the_wire() {
        let ev = Event::ConnectionState {
            request_id: None,
            account: example_account(),
            state: ConnectionState::CatchingUp,
        };
        assert_eq!(ev.request_id(), None, "pushed");
        let json = serde_json::to_value(&ev).unwrap();
        assert_eq!(json["type"], "connection_state");
        assert_eq!(json["state"], "catching_up");
        assert_eq!(ConnectionState::CatchingUp.as_str(), "catching_up");
    }

    #[test]
    fn account_updated_on_the_wire() {
        let ev = Event::AccountUpdated {
            account: AccountSummary {
                id: example_account(),
                name: Some("Ana".into()),
                problem: None,
            },
        };
        assert_eq!(ev.request_id(), None, "pushed");
        let json = serde_json::to_value(&ev).unwrap();
        assert_eq!(json["type"], "account_updated");
        assert_eq!(json["account"]["name"], "Ana");
    }

    #[test]
    fn link_timeout_defaults_when_left_out() {
        let cmd: Command =
            serde_json::from_str(r#"{"type":"link_device","request_id":1,"device_name":"x"}"#)
                .unwrap();
        assert!(matches!(
            cmd,
            Command::LinkDevice {
                timeout_secs: LINK_TIMEOUT_DEFAULT_SECS,
                ..
            }
        ));
    }
}
