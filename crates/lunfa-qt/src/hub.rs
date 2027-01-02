//! `UiHub`: the one object QML talks to.
//!
//! - QML calls slots; each slot builds a core [`Command`] and queues it with `try_submit`.
//!   It never blocks and never does I/O (research/qt-bridges-best-practices.md §5).
//! - Core [`Event`]s arrive in batches on the Qt thread through [`UiHub::apply_events`],
//!   which updates properties and emits their notify signals.
//! - The chat list and the open chat's messages are list models. The hub decides what
//!   changes ([`ChatList`], [`Timeline`]) and hands the changes to a [`ModelSink`], which
//!   applies them after the hub's borrow ends (see `models.rs`).
//! - Desktop notifications: [`Notifications`] decides, a [`Notifier`] shows them. The hub
//!   says which messages count: not our own, and not the open chat while it is on screen.
//! - Nothing here may panic: a panic in a slot aborts the app (§6, §7). Failures become
//!   the `lastError` property and the `errorOccurred` signal.
//! - This file holds the QObject surface (properties, signals, slots) and the plumbing.
//!   The work is in `hub/`, one module per feature: startup, accounts, chats, messages,
//!   notifications, shortcuts, attachments, voice (voice notes), lock, link (linking an
//!   account), and `events` for the core's events.

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use lunfa_core::{
    AccountId, AttachmentId, AttachmentVariant, ChatId, ChatKind, Command, CommandSender,
    ConnectionState, ErrorCode, Event, HistoryImport, LOAD_MESSAGES_DEFAULT, Message, MessageId,
    MessageStatus, RequestId, SEND_ALLOW_LIST_ENV, StartupState, TEXT_MAX_CHARS,
};
use qtbridge::qobject;

use crate::attachments::{ThumbnailCache, ThumbnailKey};
use crate::chats::{ChatList, kind_name};
use crate::format::{self, Clock};
use crate::history::HistoryView;
use crate::models::ModelOp;
use crate::models::ModelSink;
use crate::notify::{
    BadgeCount, ChatInfo, Group, Notifications, Notifier, NotifyOp, Prefs, Privacy, Toast,
};
use crate::settings::Change;
use crate::shortcuts::{Pressed, Recent, Shortcuts};
use crate::startup::StartupView;
use crate::timeline::{LOCAL_ID_PREFIX, Timeline};

/// What a request we sent was for, so its answer lands in the right place.
#[derive(Debug)]
enum Pending {
    Ping(Instant),
    /// A message search (#42); only the latest one's answer counts.
    Search,
    /// Find in the open chat (#42); only the latest one's answer counts.
    Find,
    /// The new-chat dialog's contacts; only the latest one's answer counts.
    Contacts,
    /// Opening a contact's chat from the new-chat dialog.
    OpenDirect,
    /// Turning the real-account switch on or off.
    ProductionLink,
    /// A forward from the forward dialog.
    Forward,
    /// The safety-number view's number.
    SafetyNumber,
    /// "Send anyway": accepting a changed safety number.
    AcceptSafetyNumber,
    /// Who holds a send (a changed safety number).
    HeldPeople,
    ListChats,
    /// Changing the open chat's disappearing-message timer (#38).
    ChatTimer,
    /// Opening a view-once photo (#38).
    ViewOnce,
    /// The shown account's read-receipt list (#85).
    GetReceipts,
    /// A change to it.
    SetReceipts,
    /// Accept, block, unblock or delete the open chat (#208).
    ChatAction(requests::ChatAction),
    /// The shown account's connection state.
    ConnectionState,
    /// Show log.
    Log,
    /// The newest messages of a chat.
    LoadLatest(ChatId),
    /// A page above the oldest loaded message.
    LoadOlder(ChatId),
    /// A page below the newest loaded message, after a jump.
    LoadNewer(ChatId),
    /// A window around `target`, to jump to it (a reply's quote).
    LoadAround {
        chat: ChatId,
        target: MessageId,
    },
    /// An edit of one of our messages.
    Edit,
    /// A scheduled-send command (#39).
    Schedule,
    /// A scheduled send sent now: answered as a send, and the schedule is gone then.
    SendScheduledNow(lunfa_core::ScheduleId),
    /// Files sent in one message; it shows when the core answers.
    SendFiles,
    /// A voice note recorded here; its file is thrown away if the send fails.
    SendVoice {
        account: AccountId,
        chat: ChatId,
        path: String,
        duration_ms: i32,
    },
    /// A file to record a voice note into.
    VoiceNotePath,
    /// A recording thrown away.
    DiscardVoiceNote,
    /// Telling a chat we type, or stopped (#37).
    Typing,
    /// A reaction (or taking ours off).
    React,
    /// Sending our group message again to the members it missed (#255).
    Retry,
    /// Sending our failed text `0` again, whole, at its own time.
    Resend(MessageId),
    /// Saving a chat's draft (`draft`) or scroll place on this device (#41).
    ChatState {
        account: AccountId,
        chat: ChatId,
        draft: bool,
    },
    /// The open group's members, for @-mentions (#255).
    GroupMembers,
    /// A delete, for everyone or only for us.
    Delete {
        for_everyone: bool,
    },
    /// A send, shown at once as the local echo `local`. If it fails, the core keeps it
    /// failed under its own id, `stored`, which then takes the echo's place
    /// (hub/resend.rs).
    Send {
        local: MessageId,
        stored: Option<MessageId>,
    },
    /// Marking `chat` read up to `up_to`.
    MarkRead {
        chat: ChatId,
        up_to: MessageId,
    },
    /// A whole attachment to write to `path` (Save as…); `name` is what the notice says.
    Save {
        path: std::path::PathBuf,
        name: String,
    },
    /// An attachment's thumbnail (for the timeline) or whole file (for the viewer).
    Attachment {
        key: ThumbnailKey,
        variant: AttachmentVariant,
    },
    /// A voice note's bytes, to play.
    Voice(ThumbnailKey),
    /// A video for the viewer (#237): its loopback URL.
    OpenVideo,
    /// Letting go of a video the viewer showed.
    CloseVideo,
    /// A GIF to play in its bubble: its loopback URL (hub/gif.rs).
    OpenGif,
    /// The lock screen's passphrase, being checked (#44).
    Unlock,
    /// Turning the app lock on or off, or a new passphrase (#44).
    /// A change to the app lock; true when it turns the lock on (only that can answer
    /// `old_key_copies`).
    LockSetting(bool),
    /// Locking the window (#44).
    LockNow,
    /// Linking a new account from the window (#213).
    Link,
    /// A link the person cancelled: its `cancelled` answer is expected, and quiet.
    LinkCancelling,
    /// The `cancel_link` for it.
    CancelLink,
    /// Reading a Telegram export into staging (#87).
    TelegramStage,
    /// The staged Telegram import, to show it again.
    TelegramGet,
    /// Starting a Signal backup import (#45).
    BackupImport,
    /// Counting a backup folder's photos and files before the import.
    BackupInspect,
    /// Stopping a backup import.
    BackupCancel,
    /// Making a Signal backup (#284).
    BackupMake,
    /// Where one staged Telegram chat goes.
    TelegramMatch,
    /// Dropping the staged Telegram import.
    TelegramDiscard,
    /// Saving the staged Telegram import into the history.
    TelegramCommit,
    /// Stopping that save.
    TelegramCancel,
    /// The saved Telegram imports, for Settings.
    TelegramList,
    /// Removing one saved Telegram import.
    TelegramRemove,
    /// Moving one chat of a saved Telegram import.
    TelegramRematch,
}

/// Sets a member and emits its notify signal, only if the value changed.
macro_rules! update {
    ($self:ident . $field:ident = $value:expr, $signal:ident) => {{
        let value = $value;
        if $self.$field != value {
            $self.$field = value;
            $self.$signal();
        }
    }};
}

// The hub's work, by feature. The QObject surface (properties, signals and slots) has to
// stay in the one `#[qobject]` impl block below: qtbridge 0.4.1 builds the meta-object
// from a single block, and a second one would implement its traits twice. So each slot
// there is one line that calls the function of the same name in its feature's module,
// and the helpers live in plain `impl UiHub` blocks next to them.
mod accounts;
mod attachments;
mod background;
mod backup;
mod backup_make;
mod chats;
mod emoji;
mod events;
mod files;
mod find;
mod forward;
mod gif;
mod link;
mod lock;
mod mentions;
mod messages;
mod new_chat;
mod notifications;
mod receipts;
mod recording;
mod requests;
mod resend;
mod safety;
mod schedule;
mod search;
mod shortcuts;
mod startup;
mod telegram;
mod timer;
mod typing;
mod uploads;
mod video;
mod view_once;
mod voice;

use notifications::NoNotifier;

/// UI state for the main window. Created in Rust and handed to QML as `hub`.
pub(crate) struct UiHub {
    commands: CommandSender,
    sink: Box<dyn ModelSink>,
    clock: Box<dyn Clock>,
    next_request: u64,
    next_local: u64,
    pending: HashMap<RequestId, Pending>,
    /// Our failed texts the core kept, waiting to be paired with their send (hub/resend.rs).
    kept: resend::Kept,
    /// The account whose chats are shown.
    account: Option<AccountId>,
    /// Every linked account, in the core's order.
    account_ids: Vec<AccountId>,
    /// The accounts' profile names, for those the core knows (#109).
    account_names: HashMap<AccountId, String>,
    /// Why an account didn't open (startup went on without it), for the rail.
    account_problems: HashMap<AccountId, String>,
    /// The accounts Signal unlinked (#50): final for the run, until linked again.
    unlinked: std::collections::HashSet<AccountId>,
    /// The shown account's chats.
    chats: ChatList,
    /// The other accounts' chats, kept current for their unread counts and notifications.
    others: HashMap<AccountId, ChatList>,
    timeline: Timeline,
    /// A chat to open as soon as the list arrives (`lunfa --open-chat`).
    open_on_start: Option<ChatId>,
    /// QML says the open chat's newest messages are on screen: the window is active
    /// and the view is at the bottom.
    viewing: bool,
    /// The message each chat was last marked read up to (sent, not necessarily
    /// answered), so the same mark is never sent twice.
    marked: HashMap<ChatId, MessageId>,
    /// A message from someone else reached the open chat since it was last marked
    /// read. Its unread count may not have arrived yet (`chat_updated` follows).
    unseen: bool,
    /// The backend answered `unsupported` to a mark_read: stop asking.
    mark_read_unsupported: bool,
    notifications: Notifications,
    notifier: Box<dyn Notifier>,
    /// The group of the last notification shown as a tray message, for when it's clicked.
    tray_group: Option<Group>,
    /// Called with the new notification settings when the person changes them, to save
    /// them.
    save_settings: Box<dyn FnMut(Change)>,
    /// The shortcuts in use, the person's changes included.
    shortcuts: Shortcuts,
    /// When this run started (the hub's clock): older reactions never notify.
    started_ms: u64,
    /// Reactions to our messages already notified (or seen on screen): message, who and
    /// when, so a message's next update doesn't notify them again.
    seen_reactions: HashSet<(MessageId, Option<String>, u64)>,
    /// Thumbnails loaded so far, as `data:` URLs (memory only).
    thumbnails: ThumbnailCache,
    /// Thumbnails that could not be loaded, and why. A retry clears the entry.
    attachment_problems: HashMap<ThumbnailKey, String>,
    /// The picture the viewer shows, while it is open.
    viewer: Option<ThumbnailKey>,

    /// Chats in the order they were opened, for Ctrl+Tab.
    recent: Recent,
    /// A Ctrl+Tab walk is opening a chat: don't count it as opened.
    walking: bool,
    /// Each chat's unsent text and cursor (#41).
    drafts: HashMap<ChatId, (String, i32)>,
    /// Where each chat was scrolled to, when not at the bottom (#41): the message at the
    /// view's bottom edge, and how far its bottom was below that edge, in pixels.
    scroll_anchors: HashMap<ChatId, (MessageId, i32)>,
    /// Drafts and scroll places changed since they were last saved in the app database
    /// (#41), by account. Saved on a chat switch, when the window loses focus, and each
    /// minute: not on every keystroke or scrolled pixel.
    unsaved_drafts: HashSet<(AccountId, ChatId)>,
    unsaved_anchors: HashSet<(AccountId, ChatId)>,
    /// Accounts whose saved drafts and places were read from their first chat list.
    chat_state_loaded: HashSet<AccountId>,
    /// The open chat's saved place, to go back to once its messages load.
    restore_scroll: Option<(MessageId, i32)>,
    /// A page of newer messages is on its way (after a jump).
    loading_newer: bool,
    /// Each account's scheduled sends, soonest first (#39).
    scheduled: HashMap<AccountId, Vec<lunfa_core::ScheduledSend>>,
    /// The missed or failed schedules already said, so each is said once.
    schedules_told: HashSet<(AccountId, lunfa_core::ScheduleId)>,
    /// The files picked for the next send in the open chat (#35).
    picked: Vec<files::Picked>,
    /// The chat the picked files are for.
    picked_chat: Option<ChatId>,
    /// Message search (#42).
    search: search::Search,
    /// The hits as QML draws them (JSON), the list's state ("", "searching", "none",
    /// "found"), and whether more pages wait.
    search_hits: String,
    search_state: String,
    search_more: bool,
    /// The "From" filter's name, "" when off.
    search_sender: String,
    /// The date filter's range id, "" when off.
    search_dates: String,
    /// The account filter's id, "" when off.
    search_account: String,
    /// The new-chat dialog (hub/new_chat.rs) and its state for QML.
    new_chat: new_chat::NewChat,
    new_chat_state: String,
    new_chat_contacts: String,
    new_chat_problem: String,
    /// The forward dialog (hub/forward.rs) and its state for QML.
    forward: forward::Forward,
    forward_state: String,
    forward_targets: String,
    forward_picked: i32,
    forward_preview: String,
    forward_problem: String,
    /// Safety numbers (hub/safety.rs): a send held by a changed one, and the view.
    safety: safety::Safety,
    safety_held: bool,
    safety_held_names: String,
    safety_held_accept: bool,
    safety_accepting: bool,
    safety_state: String,
    safety_digits: String,
    safety_qr: String,
    safety_verified: String,
    safety_changed_flag: bool,
    safety_problem: String,
    find: find::Find,
    find_state: String,
    find_position: String,
    find_older: bool,
    find_newer: bool,
    /// The shown hit's message key, so its bubble marks the match.
    find_key: String,
    /// A search hit was opened in another chat: jump to it once the chat has loaded.
    open_at: Option<(ChatId, MessageId)>,
    /// The picked photo or video goes as view-once media (#38).
    picked_once: bool,
    /// The open group's members for @-mentions, and the ones picked (#255).
    mentions: mentions::Mentions,
    /// What's picked can go as view-once: one photo or video, in a one-to-one chat.
    picked_once_allowed: bool,
    /// The chat we told we are typing in (#37), if any.
    typing_to: Option<typing::TypingTo>,
    /// Who is typing to us, per chat.
    typists: typing::Typists,
    /// The message the composer is editing (Up in an empty composer), in the open chat.
    editing: Option<MessageId>,
    /// The message the composer replies to, in the open chat; the next send quotes it.
    replying: Option<MessageId>,
    /// The replies we jumped from to their quotes, newest last: the ↓ button walks back
    /// through them before going to the bottom (Telegram's "reply return").
    jump_returns: Vec<MessageId>,
    chat_filter: String,

    version: String,
    backend: String,
    shortcut_ids: Vec<String>,
    shortcut_labels: Vec<String>,
    shortcut_keys: Vec<String>,
    shortcut_defaults: Vec<String>,
    shortcut_note: String,
    server: String,
    /// The real-account link switch (release builds on production only): shown, and on.
    production_link_shown: bool,
    production_link: bool,
    startup_state: String,
    startup: StartupView,
    /// The shown account's connection, once the core has said (#63).
    account_connection: Option<ConnectionState>,
    /// The history import of the account on screen (#31).
    history: HistoryView,
    history_kind: String,
    history_text: String,
    history_progress: f64,
    startup_step: i32,
    startup_step_ms: Vec<i64>,
    startup_errors: Vec<String>,
    startup_blocking: bool,
    startup_failed: bool,
    startup_error_step: i32,
    startup_log: String,
    connection: String,
    accounts: String,
    last_ping: String,
    last_error: String,
    chat_count: i32,
    current_chat_id: String,
    current_chat_title: String,
    current_chat_kind: String,
    current_chat_initials: String,
    current_chat_tint: i32,
    current_chat_badge: String,
    current_chat_muted: bool,
    /// The open chat's disappearing-message timer in seconds, 0 when off (#38), and in
    /// words ("1 week", "" when off).
    current_chat_timer: i32,
    /// The read-receipt lists (#85), by account, once the core has answered.
    receipts: HashMap<AccountId, receipts::Receipts>,
    /// The open chat's ✓✓ switch: "on", "off", or "" when the list doesn't matter
    /// there (Signal's setting on or unknown, a group, Note to Self).
    current_chat_receipts: String,
    /// What the settings screen says about read receipts.
    read_receipts_note: String,
    current_chat_timer_text: String,
    /// What stands in for the composer in the open chat: "request", "blocked" or "".
    current_chat_gate: String,
    current_chat_typing: String,
    has_older: bool,
    loading_older: bool,
    at_latest: bool,
    editing_text: String,
    chat_scheduled: String,
    telegram: telegram::Telegram,
    /// The Signal backup import screen (#45).
    backup: backup::Backup,
    /// "" (pick a folder and type the key), "starting", "importing", "copying",
    /// "cancelling", "stopped", "done", "failed".
    backup_state: String,
    /// What a copy of the backup's photos and files takes, once the folder is counted.
    backup_media: String,
    /// Files the backup lacks, as a warning.
    backup_missing: String,
    /// Copy the photos and files into Lunfa (the default), or leave them in the folder.
    backup_copy: bool,
    /// How far the copy is, 0..1; -1 while there's nothing to measure.
    backup_fraction: f64,
    /// The folder picked, as a path.
    backup_folder: String,
    /// What the import is doing, or its result.
    backup_progress: String,
    /// Why it can't go on, for the screen.
    backup_problem: String,
    /// The screen for making a Signal backup (#284).
    backup_make: backup_make::BackupMake,
    /// "" (folder step), "starting", "waiting" (for the phone), "writing", "checking",
    /// "done" or "failed".
    backup_make_state: String,
    /// The folder picked, then the `SignalBackups` folder it went in.
    backup_make_folder: String,
    /// Where it is, or what it holds once done.
    backup_make_text: String,
    /// How far the writing is, 0..1; below 0 while there's nothing to measure.
    backup_make_fraction: f64,
    /// Why it couldn't start or was not kept.
    backup_make_problem: String,
    telegram_state: String,
    telegram_progress: f64,
    telegram_problem: String,
    telegram_chats: String,
    telegram_summary: String,
    telegram_targets: String,
    telegram_import_done: i32,
    /// The screen closed while an import was being saved: its end is told as a notice.
    telegram_closed_while_importing: bool,
    telegram_import_total: i32,
    telegram_done_text: String,
    telegram_imports: String,
    chat_scheduled_count: i32,
    chat_scheduled_attention: i32,
    picked_files: String,
    replying_name: String,
    replying_text: String,
    can_jump_back: bool,
    unread_total: i32,
    tray_icon: String,
    /// The accounts for the switcher, as JSON (see [`UiHub::sync_accounts`]).
    account_list: String,
    current_account: String,
    notifications_enabled: bool,
    notification_privacy: String,
    draw_attention: bool,
    notification_sound: bool,
    /// The notifier can ask for a sound (or for silence): only then is the switch shown.
    sound_available: bool,
    /// "messages" or "chats".
    badge_count: String,
    reaction_notifications: bool,
    /// What a muted chat still does (#70): count in the badges, notify on a mention or a
    /// reply to us.
    muted_in_badge: bool,
    muted_mentions: bool,
    muted_replies: bool,
    viewer_open: bool,
    /// The video viewer (#237): the video's loopback URL, or a problem to show.
    video: video::Video,
    /// GIFs playing in their bubbles (hub/gif.rs), and `gifUrls`.
    gifs: gif::Gifs,
    gif_urls: String,
    video_open: bool,
    video_source: String,
    video_problem: String,
    /// How much of the video has arrived, 0..1 (1 unless it streams, #238).
    video_arrived: f64,
    /// Our messages whose files are uploading (#35): how far, 0..1, by message.
    uploads: uploads::Uploads,
    upload_progress: String,
    /// The whole picture as a `data:` URL, once loaded.
    viewer_source: String,
    /// Its thumbnail, shown while the whole picture loads.
    viewer_preview: String,
    /// Why the picture could not be shown, or empty.
    viewer_problem: String,
    /// The picture's size if the sender gave it, else 0: QML shapes the frame with it
    /// before anything has loaded.
    viewer_width: i32,
    viewer_height: i32,
    /// The blurhash's colour, for the frame before anything has loaded.
    viewer_color: String,
    /// The viewer shows a view-once photo (#38): no Save, and it's gone once closed.
    viewer_once: bool,

    /// Where voice notes play (voice.rs): the sound card, or a fake in tests.
    speaker: Box<dyn crate::voice::Speaker>,
    /// The voice note loading or playing, and how long it lasts once known.
    voice: Option<voice::Playing>,
    /// How long each voice note played so far lasts, so its row keeps saying.
    voice_durations: HashMap<ThumbnailKey, std::time::Duration>,
    /// The app lock (#44): what covers the window, and its settings' state.
    lock: crate::lock::LockView,
    /// "" (nothing), "startup" (the passphrase opens the databases) or "locked".
    lock_cover: String,
    app_lock_enabled: bool,
    lock_busy: bool,
    lock_problem: String,
    lock_setting_busy: bool,
    lock_setting_problem: String,
    /// The lock is on, but the keyring still holds an old shared copy of a key: the
    /// settings ask whether to remove it, with the passphrase typed again.
    lock_old_copies: bool,
    /// Locking after a while without use (#44).
    auto_lock: crate::lock::AutoLock,
    /// Its minutes for QML; 0 is off.
    auto_lock_minutes: i32,
    /// The emoji picker's recently used emoji, newest first (saved in the settings).
    recent_emoji: Vec<String>,
    /// Closing the window keeps Lunfa running (hub/background.rs).
    keep_running: bool,
    /// Linking an account from the window (#213), and its state for QML.
    link: crate::linking::LinkView,
    link_state: String,
    link_qr: String,
    link_problem: String,
    link_countdown: String,
    /// The unlinked account the link dialog links again (#50); None for a new account.
    relink: Option<AccountId>,
    /// Its name for the dialog's heading; "" for a new account.
    relink_name: String,

    /// The voice note in `voice`, as `message\nattachment`; "" for none.
    voice_key: String,
    /// "", "loading", "playing" or "paused".
    voice_state: String,
    /// Recording a voice note from the composer (hub/recording.rs).
    recording: recording::Recording,
    voice_url: String,
    voice_kept_ms: i32,
    voice_allowed: bool,
    /// How far it has played, 0 to 1.
    voice_progress: f64,
    /// `0:03` while playing or paused, else "".
    voice_time: String,

    /// The core refused commands because another Lunfa had this data: ask again for
    /// everything the window shows once it goes on (`ErrorCode::AlreadyRunning`).
    refused_while_waiting: bool,
}

impl std::fmt::Debug for UiHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UiHub")
            .field("next_request", &self.next_request)
            .field("startup_state", &self.startup_state)
            .field("current_chat_id", &self.current_chat_id)
            .finish_non_exhaustive()
    }
}

impl UiHub {
    /// A hub that sends its commands to this core and its list changes to `sink`.
    #[must_use]
    pub(crate) fn new(
        commands: CommandSender,
        sink: Box<dyn ModelSink>,
        clock: Box<dyn Clock>,
        open_on_start: Option<ChatId>,
        prefs: Prefs,
    ) -> Self {
        let waiting = String::from("…");
        let started_ms = clock.now_ms();
        Self {
            commands,
            sink,
            clock,
            next_request: 1,
            next_local: 1,
            pending: HashMap::new(),
            kept: resend::Kept::default(),
            account: None,
            account_ids: Vec::new(),
            account_names: HashMap::new(),
            account_problems: HashMap::new(),
            unlinked: std::collections::HashSet::new(),
            chats: ChatList::default(),
            others: HashMap::new(),
            timeline: Timeline::default(),
            open_on_start,
            viewing: false,
            marked: HashMap::new(),
            unseen: false,
            mark_read_unsupported: false,
            notifications: Notifications::new(prefs),
            notifier: Box::new(NoNotifier),
            tray_group: None,
            save_settings: Box::new(|_| {}),
            shortcuts: Shortcuts::default(),
            started_ms,
            seen_reactions: HashSet::new(),
            thumbnails: ThumbnailCache::default(),
            attachment_problems: HashMap::new(),
            viewer: None,
            recent: Recent::default(),
            walking: false,
            drafts: HashMap::new(),
            scroll_anchors: HashMap::new(),
            unsaved_drafts: HashSet::new(),
            unsaved_anchors: HashSet::new(),
            chat_state_loaded: HashSet::new(),
            restore_scroll: None,
            loading_newer: false,
            scheduled: HashMap::new(),
            schedules_told: HashSet::new(),
            picked: Vec::new(),
            picked_chat: None,
            search: search::Search::default(),
            search_hits: String::from("[]"),
            search_state: String::new(),
            search_more: false,
            search_sender: String::new(),
            search_dates: String::new(),
            search_account: String::new(),
            find: find::Find::default(),
            new_chat: new_chat::NewChat::default(),
            new_chat_state: String::new(),
            new_chat_contacts: String::from("[]"),
            new_chat_problem: String::new(),
            forward: forward::Forward::default(),
            forward_state: String::new(),
            forward_targets: String::from("[]"),
            forward_picked: 0,
            forward_preview: String::new(),
            forward_problem: String::new(),
            safety: safety::Safety::default(),
            safety_held: false,
            safety_held_names: String::new(),
            safety_held_accept: false,
            safety_accepting: false,
            safety_state: String::new(),
            safety_digits: String::new(),
            safety_qr: String::new(),
            safety_verified: String::new(),
            safety_changed_flag: false,
            safety_problem: String::new(),
            find_state: String::new(),
            find_position: String::new(),
            find_older: false,
            find_newer: false,
            find_key: String::new(),
            open_at: None,
            picked_once: false,
            mentions: mentions::Mentions::default(),
            picked_once_allowed: false,
            typing_to: None,
            typists: HashMap::new(),
            editing: None,
            replying: None,
            jump_returns: Vec::new(),
            chat_filter: String::new(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            shortcut_ids: Shortcuts::default().ids(),
            shortcut_labels: Shortcuts::default().labels(),
            shortcut_keys: Shortcuts::default().keys(),
            shortcut_defaults: Shortcuts::default_keys(),
            shortcut_note: String::new(),
            backend: waiting.clone(),
            server: String::new(),
            production_link_shown: false,
            production_link: false,
            startup_state: waiting.clone(),
            startup: StartupView::default(),
            account_connection: None,
            history: HistoryView::default(),
            history_kind: String::new(),
            history_text: String::new(),
            history_progress: -1.0,
            startup_step: -1,
            startup_step_ms: StartupView::default().step_ms().to_vec(),
            startup_errors: Vec::new(),
            startup_blocking: true,
            startup_failed: false,
            startup_error_step: -1,
            startup_log: String::new(),
            connection: String::new(),
            accounts: waiting,
            last_ping: String::from("never"),
            last_error: String::new(),
            chat_count: 0,
            current_chat_id: String::new(),
            current_chat_title: String::new(),
            current_chat_kind: String::new(),
            current_chat_initials: String::new(),
            current_chat_tint: 0,
            current_chat_badge: String::new(),
            current_chat_muted: false,
            current_chat_timer: 0,
            receipts: HashMap::new(),
            current_chat_receipts: String::new(),
            read_receipts_note: String::new(),
            current_chat_timer_text: String::new(),
            current_chat_gate: String::new(),
            current_chat_typing: String::new(),
            has_older: false,
            loading_older: false,
            at_latest: true,
            editing_text: String::new(),
            chat_scheduled: String::from("[]"),
            telegram: telegram::Telegram::default(),
            backup: backup::Backup::default(),
            backup_state: String::new(),
            backup_media: String::new(),
            backup_missing: String::new(),
            backup_copy: true,
            backup_fraction: -1.0,
            backup_folder: String::new(),
            backup_progress: String::new(),
            backup_problem: String::new(),
            backup_make: backup_make::BackupMake::default(),
            backup_make_state: String::new(),
            backup_make_folder: String::new(),
            backup_make_text: String::new(),
            backup_make_fraction: -1.0,
            backup_make_problem: String::new(),
            telegram_state: String::new(),
            telegram_progress: -1.0,
            telegram_problem: String::new(),
            telegram_chats: String::from("[]"),
            telegram_summary: String::new(),
            telegram_targets: String::from("[]"),
            telegram_import_done: 0,
            telegram_closed_while_importing: false,
            telegram_import_total: 0,
            telegram_done_text: String::new(),
            telegram_imports: String::from("[]"),
            chat_scheduled_count: 0,
            chat_scheduled_attention: 0,
            picked_files: String::from("[]"),
            replying_name: String::new(),
            replying_text: String::new(),
            can_jump_back: false,
            unread_total: 0,
            tray_icon: crate::tray::icon_file(0),
            account_list: String::from("[]"),
            current_account: String::new(),
            notifications_enabled: prefs.enabled,
            notification_privacy: prefs.privacy.as_str().to_owned(),
            draw_attention: prefs.draw_attention,
            notification_sound: prefs.sound,
            sound_available: false,
            badge_count: prefs.badge.as_str().to_owned(),
            reaction_notifications: prefs.reactions,
            muted_in_badge: prefs.muted_in_badge,
            muted_mentions: prefs.muted_mentions,
            muted_replies: prefs.muted_replies,
            viewer_open: false,
            video: video::Video::default(),
            gifs: gif::Gifs::default(),
            gif_urls: String::from("{}"),
            video_open: false,
            video_source: String::new(),
            video_problem: String::new(),
            video_arrived: 1.0,
            uploads: uploads::Uploads::default(),
            upload_progress: String::from("{}"),
            viewer_source: String::new(),
            viewer_preview: String::new(),
            viewer_problem: String::new(),
            viewer_width: 0,
            viewer_height: 0,
            viewer_color: String::new(),
            viewer_once: false,
            speaker: Box::new(crate::voice::DeviceSpeaker::default()),
            voice: None,
            voice_durations: HashMap::new(),
            lock: crate::lock::LockView::default(),
            lock_cover: String::new(),
            app_lock_enabled: false,
            lock_busy: false,
            lock_problem: String::new(),
            lock_setting_busy: false,
            lock_setting_problem: String::new(),
            lock_old_copies: false,
            auto_lock: crate::lock::AutoLock::default(),
            auto_lock_minutes: 0,
            recent_emoji: Vec::new(),
            keep_running: true,
            link: crate::linking::LinkView::default(),
            link_state: String::new(),
            link_qr: String::new(),
            link_problem: String::new(),
            link_countdown: String::new(),
            relink: None,
            relink_name: String::new(),
            voice_key: String::new(),
            voice_state: String::new(),
            recording: recording::Recording::default(),
            voice_url: String::new(),
            voice_kept_ms: 0,
            // The composer only shows where sending is allowed; the core refuses the
            // rest (locked, unlinked).
            voice_allowed: true,
            voice_progress: 0.0,
            voice_time: String::new(),
            refused_while_waiting: false,
        }
    }

    /// Calls `save` whenever the person changes a setting.
    pub(crate) fn on_settings_changed(&mut self, save: Box<dyn FnMut(Change)>) {
        self.save_settings = save;
    }

    fn request_id(&mut self) -> RequestId {
        let id = RequestId(self.next_request);
        self.next_request = self.next_request.saturating_add(1);
        id
    }

    fn submit(&mut self, command: Command) {
        safety::sent(self, &command);
        if let Err(err) = self.commands.try_submit(command) {
            self.apply(err.into_event());
        }
    }

    fn report_error(&mut self, request_id: Option<RequestId>, message: String) {
        tracing::warn!(request_id = ?request_id, "command failed");
        // QML has no u64; ids start at 1 and count up, so -1 means "no id".
        let qml_id = request_id
            .and_then(|id| i64::try_from(id.0).ok())
            .unwrap_or(-1);
        self.last_error.clone_from(&message);
        self.last_error_changed();
        self.error_occurred(qml_id, message);
    }
}

#[qobject(NoQmlElement, ConvertToCamelCase)]
impl UiHub {
    qproperty!("version", Member = version, Constant);
    // The shortcut registry (shortcuts.rs): ids, labels and keys, in the same order. Each
    // keys entry joins an action's key sequences with ", "; "" when turned off.
    qproperty!("shortcutIds", Member = shortcut_ids, Constant);
    qproperty!("shortcutLabels", Member = shortcut_labels, Constant);
    qproperty!(
        "shortcutKeys",
        Member = shortcut_keys,
        Notify = shortcuts_changed
    );
    // Each action's default keys, joined the same way: the settings screen offers Reset
    // where they differ.
    qproperty!("shortcutDefaults", Member = shortcut_defaults, Constant);
    // What the last change in the settings screen did besides the obvious, or why it was
    // refused; "" for nothing to say.
    qproperty!(
        "shortcutNote",
        Member = shortcut_note,
        Notify = shortcuts_changed
    );
    qproperty!("backend", Member = backend, Notify = backend_changed);
    // "staging", "production", or "" when the backend talks to no servers.
    qproperty!("server", Member = server, Notify = server_changed);
    // The switch that lets a real Signal account link (off by default). Shown only where
    // it exists: release builds on Signal's production servers.
    qproperty!(
        "productionLinkShown",
        Member = production_link_shown,
        Notify = server_changed
    );
    qproperty!(
        "productionLink",
        Member = production_link,
        Notify = server_changed
    );
    qproperty!(
        "startupState",
        Member = startup_state,
        Notify = startup_state_changed
    );
    // Startup, for the startup screen (startup.rs): the step under way, -1 before the
    // first and 5 once ready; each step's time in ms (-1: not started); what failed.
    qproperty!(
        "startupStep",
        Member = startup_step,
        Notify = startup_changed
    );
    qproperty!(
        "startupStepMs",
        Member = startup_step_ms,
        Notify = startup_changed
    );
    qproperty!(
        "startupErrors",
        Member = startup_errors,
        Notify = startup_changed
    );
    // The startup screen covers the window.
    qproperty!(
        "startupBlocking",
        Member = startup_blocking,
        Notify = startup_changed
    );
    // A step failed and startup waits for Retry.
    qproperty!(
        "startupFailed",
        Member = startup_failed,
        Notify = startup_changed
    );
    // The step under way when an account failed to open, or -1: marked failed.
    qproperty!(
        "startupErrorStep",
        Member = startup_error_step,
        Notify = startup_changed
    );
    // This run's newest log lines, once Show log asked for them; "" before.
    qproperty!(
        "startupLog",
        Member = startup_log,
        Notify = startup_log_changed
    );
    // "", "offline", "connecting", "catching_up", "unlinked" or "failed": the line in the chat list's header.
    qproperty!(
        "connection",
        Member = connection,
        Notify = connection_changed
    );
    // The history import banner (history.rs): "" hidden, "working", "done" or "failed".
    qproperty!(
        "historyKind",
        Member = history_kind,
        Notify = history_changed
    );
    qproperty!(
        "historyText",
        Member = history_text,
        Notify = history_changed
    );
    // 0 to 1 when the share done is known; -1 for a bar that only moves.
    qproperty!(
        "historyProgress",
        Member = history_progress,
        Notify = history_changed
    );
    qproperty!("accounts", Member = accounts, Notify = accounts_changed);
    // The accounts, for the switcher and the tray menu: a JSON array of {id, label,
    // menuText, initials, unread, current}, in the core's order.
    qproperty!(
        "accountList",
        Member = account_list,
        Notify = account_list_changed
    );
    // The id of the account whose chats are shown, or empty.
    qproperty!(
        "currentAccount",
        Member = current_account,
        Notify = account_list_changed
    );
    qproperty!("lastPing", Member = last_ping, Notify = last_ping_changed);
    qproperty!(
        "lastError",
        Member = last_error,
        Notify = last_error_changed
    );
    // The chat list's search text (type-to-search).
    qproperty!(
        "chatFilter",
        Member = chat_filter,
        Notify = chat_filter_changed
    );
    qproperty!(
        "chatCount",
        Member = chat_count,
        Notify = chat_count_changed
    );
    // The open chat; all empty when none is open.
    qproperty!(
        "currentChatId",
        Member = current_chat_id,
        Notify = current_chat_changed
    );
    qproperty!(
        "currentChatTitle",
        Member = current_chat_title,
        Notify = current_chat_changed
    );
    // "direct", "group" or "note_to_self".
    qproperty!(
        "currentChatKind",
        Member = current_chat_kind,
        Notify = current_chat_changed
    );
    qproperty!(
        "currentChatInitials",
        Member = current_chat_initials,
        Notify = current_chat_changed
    );
    qproperty!(
        "currentChatTint",
        Member = current_chat_tint,
        Notify = current_chat_changed
    );
    // The open chat's unread badge ("", "4", "999+"), drawn on the ↓ button.
    qproperty!(
        "currentChatBadge",
        Member = current_chat_badge,
        Notify = current_chat_changed
    );
    // The open chat is muted: its badge is grey.
    qproperty!(
        "currentChatMuted",
        Member = current_chat_muted,
        Notify = current_chat_changed
    );
    // Read receipts for a few people (#85): the open chat's ✓✓ switch ("on", "off", ""
    // when it doesn't apply) and the settings screen's note.
    qproperty!(
        "currentChatReceipts",
        Member = current_chat_receipts,
        Notify = receipts_changed
    );
    qproperty!(
        "readReceiptsNote",
        Member = read_receipts_note,
        Notify = receipts_changed
    );
    // The open chat's disappearing-message timer (#38): seconds (0 off), and in words.
    qproperty!(
        "currentChatTimer",
        Member = current_chat_timer,
        Notify = current_chat_changed
    );
    qproperty!(
        "currentChatTimerText",
        Member = current_chat_timer_text,
        Notify = current_chat_changed
    );
    // A message request ("request") or a blocked chat ("blocked"): a bar with what to do
    // stands in for the composer (#208); "unlinked" when the phone unlinked this
    // account (#50). "" otherwise.
    qproperty!(
        "currentChatGate",
        Member = current_chat_gate,
        Notify = current_chat_changed
    );
    // The open chat's scheduled sends (#39), soonest first, as JSON: [{key, text, when,
    // state ("waiting", "missed", "failed"), problem}]; how many; and how many need the
    // person (missed or failed).
    // The Telegram import screen (#87): state "" (pick a folder), "opening", "reading"
    // (progress 0..1, or -1 unknown) or "ready"; chats as JSON (hub/telegram.rs);
    // targets = the Signal chats it can go to, [{chat, title}].
    qproperty!(
        "telegramState",
        Member = telegram_state,
        Notify = telegram_changed
    );
    qproperty!(
        "telegramProgress",
        Member = telegram_progress,
        Notify = telegram_changed
    );
    qproperty!(
        "telegramProblem",
        Member = telegram_problem,
        Notify = telegram_changed
    );
    qproperty!(
        "backupState",
        Member = backup_state,
        Notify = backup_changed
    );
    qproperty!(
        "backupFolder",
        Member = backup_folder,
        Notify = backup_changed
    );
    qproperty!(
        "backupProgress",
        Member = backup_progress,
        Notify = backup_changed
    );
    qproperty!(
        "backupProblem",
        Member = backup_problem,
        Notify = backup_changed
    );
    qproperty!(
        "backupMedia",
        Member = backup_media,
        Notify = backup_changed
    );
    qproperty!(
        "backupMissing",
        Member = backup_missing,
        Notify = backup_changed
    );
    qproperty!("backupCopy", Member = backup_copy, Notify = backup_changed);
    qproperty!(
        "backupFraction",
        Member = backup_fraction,
        Notify = backup_changed
    );
    // Making a Signal backup (#284).
    qproperty!(
        "backupMakeState",
        Member = backup_make_state,
        Notify = backup_make_changed
    );
    qproperty!(
        "backupMakeFolder",
        Member = backup_make_folder,
        Notify = backup_make_changed
    );
    qproperty!(
        "backupMakeText",
        Member = backup_make_text,
        Notify = backup_make_changed
    );
    qproperty!(
        "backupMakeFraction",
        Member = backup_make_fraction,
        Notify = backup_make_changed
    );
    qproperty!(
        "backupMakeProblem",
        Member = backup_make_problem,
        Notify = backup_make_changed
    );
    qproperty!(
        "telegramChats",
        Member = telegram_chats,
        Notify = telegram_changed
    );
    qproperty!(
        "telegramSummary",
        Member = telegram_summary,
        Notify = telegram_changed
    );
    qproperty!(
        "telegramTargets",
        Member = telegram_targets,
        Notify = telegram_changed
    );
    // Importing: messages saved so far and how many; done: what was imported.
    qproperty!(
        "telegramImportDone",
        Member = telegram_import_done,
        Notify = telegram_changed
    );
    qproperty!(
        "telegramImportTotal",
        Member = telegram_import_total,
        Notify = telegram_changed
    );
    qproperty!(
        "telegramDoneText",
        Member = telegram_done_text,
        Notify = telegram_changed
    );
    // Settings: the saved imports, [{batch, label}].
    qproperty!(
        "telegramImports",
        Member = telegram_imports,
        Notify = telegram_imports_changed
    );
    qproperty!(
        "chatScheduled",
        Member = chat_scheduled,
        Notify = chat_scheduled_changed
    );
    qproperty!(
        "chatScheduledCount",
        Member = chat_scheduled_count,
        Notify = chat_scheduled_changed
    );
    qproperty!(
        "chatScheduledAttention",
        Member = chat_scheduled_attention,
        Notify = chat_scheduled_changed
    );

    // Message search (#42): the hits as JSON ([{chat, who, when, snippet}], snippet as
    // StyledText), the state ("", "searching", "none", "found") and whether more wait.
    qproperty!("searchHits", Member = search_hits, Notify = search_changed);
    qproperty!(
        "searchState",
        Member = search_state,
        Notify = search_changed
    );
    qproperty!("searchMore", Member = search_more, Notify = search_changed);
    // Its filters: the person's name and the range id ("" when off).
    qproperty!(
        "searchSender",
        Member = search_sender,
        Notify = search_changed
    );
    qproperty!(
        "searchDates",
        Member = search_dates,
        Notify = search_changed
    );
    qproperty!(
        "searchAccount",
        Member = search_account,
        Notify = search_changed
    );

    // Starting a chat (new-chat dialog): the state ("", "loading", "ready", "opening",
    // "failed"), the contacts matching the filter as JSON [{recipient, name, initials,
    // tint, hasChat}], and what went wrong.
    qproperty!(
        "newChatState",
        Member = new_chat_state,
        Notify = new_chat_changed
    );
    qproperty!(
        "newChatContacts",
        Member = new_chat_contacts,
        Notify = new_chat_changed
    );
    qproperty!(
        "newChatProblem",
        Member = new_chat_problem,
        Notify = new_chat_changed
    );
    // The forward dialog: its state ("" closed, "picking", "sending", "failed"), the
    // chats to offer as JSON [{chat, title, initials, tint, group, picked}], how many are
    // picked, what is forwarded (its text, or "Photo" and the like), and what went wrong.
    qproperty!(
        "forwardState",
        Member = forward_state,
        Notify = forward_changed
    );
    qproperty!(
        "forwardTargets",
        Member = forward_targets,
        Notify = forward_changed
    );
    qproperty!(
        "forwardPicked",
        Member = forward_picked,
        Notify = forward_changed
    );
    qproperty!(
        "forwardPreview",
        Member = forward_preview,
        Notify = forward_changed
    );
    qproperty!(
        "forwardProblem",
        Member = forward_problem,
        Notify = forward_changed
    );
    // A send held because a safety number changed: held, whose (a name, or the core's
    // words for a group), whether "Send anyway" can accept it here, and accepting now.
    qproperty!("safetyHeld", Member = safety_held, Notify = safety_changed);
    qproperty!(
        "safetyHeldNames",
        Member = safety_held_names,
        Notify = safety_changed
    );
    qproperty!(
        "safetyHeldAccept",
        Member = safety_held_accept,
        Notify = safety_changed
    );
    qproperty!(
        "safetyAccepting",
        Member = safety_accepting,
        Notify = safety_changed
    );
    // The safety-number view: "" closed, "loading", "shown", "failed"; the digits in
    // three rows of four groups; the QR code (a data: URL); "default", "verified" or
    // "unverified"; whether it changed; what went wrong.
    qproperty!(
        "safetyState",
        Member = safety_state,
        Notify = safety_changed
    );
    qproperty!(
        "safetyDigits",
        Member = safety_digits,
        Notify = safety_changed
    );
    qproperty!("safetyQr", Member = safety_qr, Notify = safety_changed);
    qproperty!(
        "safetyVerified",
        Member = safety_verified,
        Notify = safety_changed
    );
    qproperty!(
        "safetyChanged",
        Member = safety_changed_flag,
        Notify = safety_changed
    );
    qproperty!(
        "safetyProblem",
        Member = safety_problem,
        Notify = safety_changed
    );

    // Find in this chat (#42): the state ("", "searching", "none", "found"), "3 of 12",
    // and whether there's an older and a newer hit to step to.
    qproperty!("findState", Member = find_state, Notify = find_changed);
    qproperty!(
        "findPosition",
        Member = find_position,
        Notify = find_changed
    );
    qproperty!("findOlder", Member = find_older, Notify = find_changed);
    qproperty!("findNewer", Member = find_newer, Notify = find_changed);
    qproperty!("findKey", Member = find_key, Notify = find_changed);

    // The files picked for the next send, as JSON: [{name, size}] (#35).
    qproperty!(
        "pickedFiles",
        Member = picked_files,
        Notify = picked_changed
    );
    // The picked photo or video goes as view-once (#38), and whether it may: one photo or
    // video in a one-to-one chat.
    qproperty!("pickedOnce", Member = picked_once, Notify = picked_changed);
    qproperty!(
        "pickedOnceAllowed",
        Member = picked_once_allowed,
        Notify = picked_changed
    );

    // Who is typing in the open chat: "typing…", "Ana is typing…"; "" for nobody (#37).
    qproperty!(
        "currentChatTyping",
        Member = current_chat_typing,
        Notify = current_chat_changed
    );
    // Older messages exist above the loaded ones.
    qproperty!("hasOlder", Member = has_older, Notify = has_older_changed);
    qproperty!(
        "loadingOlder",
        Member = loading_older,
        Notify = loading_older_changed
    );
    // False after scrolling far up dropped the newest rows, or after a jump to an older
    // message; scrolling down loads the newer ones.
    qproperty!("atLatest", Member = at_latest, Notify = at_latest_changed);
    // The text of the message being edited, as it was; "" when not editing.
    qproperty!(
        "editingText",
        Member = editing_text,
        Notify = editing_changed
    );
    // Replying: who wrote the message the composer replies to ("You" for us), and its
    // text as the bar shows it; both "" when not replying.
    qproperty!(
        "replyingName",
        Member = replying_name,
        Notify = replying_changed
    );
    qproperty!(
        "replyingText",
        Member = replying_text,
        Notify = replying_changed
    );
    // A reply we jumped from is there to go back to: the ↓ button goes there first.
    qproperty!(
        "canJumpBack",
        Member = can_jump_back,
        Notify = can_jump_back_changed
    );
    // Unread messages in every chat, for the tray.
    qproperty!(
        "unreadTotal",
        Member = unread_total,
        Notify = unread_total_changed
    );
    // The tray icon for the unread count, relative to Main.qml (see tray.rs).
    qproperty!("trayIcon", Member = tray_icon, Notify = tray_icon_changed);
    qproperty!(
        "notificationsEnabled",
        Member = notifications_enabled,
        Notify = notifications_enabled_changed
    );
    // "name_and_message", "name_only" or "nothing".
    qproperty!(
        "notificationPrivacy",
        Member = notification_privacy,
        Notify = notification_privacy_changed
    );
    qproperty!(
        "drawAttention",
        Member = draw_attention,
        Notify = draw_attention_changed
    );
    qproperty!(
        "notificationSound",
        Member = notification_sound,
        Notify = notification_sound_changed
    );
    // Whether the desktop's notifications can play a sound Lunfa asks for (Linux, through
    // the notification service). Elsewhere the switch isn't offered.
    qproperty!(
        "soundAvailable",
        Member = sound_available,
        Notify = sound_available_changed
    );
    // What the tray badge counts: "messages" or "chats". `unreadTotal` follows it.
    qproperty!(
        "badgeCount",
        Member = badge_count,
        Notify = badge_count_changed
    );
    // Reactions to our messages notify too.
    qproperty!(
        "reactionNotifications",
        Member = reaction_notifications,
        Notify = reaction_notifications_changed
    );
    // Muted chats: their unread count in the badges, and what still notifies.
    qproperty!(
        "mutedInBadge",
        Member = muted_in_badge,
        Notify = muted_prefs_changed
    );
    qproperty!(
        "mutedMentions",
        Member = muted_mentions,
        Notify = muted_prefs_changed
    );
    qproperty!(
        "mutedReplies",
        Member = muted_replies,
        Notify = muted_prefs_changed
    );
    // The video viewer (#237): open over the window; the source is a loopback URL
    // (hub/video.rs), the problem a sentence to show instead.
    qproperty!("videoOpen", Member = video_open, Notify = video_changed);
    qproperty!("videoSource", Member = video_source, Notify = video_changed);
    // How much of a streaming video has arrived, 0..1 (#238): the seek bar's lighter fill.
    qproperty!(
        "videoArrived",
        Member = video_arrived,
        Notify = video_changed
    );
    qproperty!(
        "videoProblem",
        Member = video_problem,
        Notify = video_changed
    );
    // GIFs playing in their bubbles: `{"<message>\n<attachment>": url}` (hub/gif.rs).
    qproperty!("gifUrls", Member = gif_urls, Notify = gifs_changed);
    // Our files uploading (#35): `{"<message key>": 0..1}` for messages still sending.
    qproperty!(
        "uploadProgress",
        Member = upload_progress,
        Notify = uploads_changed
    );
    // The picture viewer (#33): open over the window, showing one picture of the open chat.
    qproperty!("viewerOpen", Member = viewer_open, Notify = viewer_changed);
    qproperty!(
        "viewerSource",
        Member = viewer_source,
        Notify = viewer_changed
    );
    qproperty!(
        "viewerPreview",
        Member = viewer_preview,
        Notify = viewer_changed
    );
    qproperty!(
        "viewerProblem",
        Member = viewer_problem,
        Notify = viewer_changed
    );
    // The voice note playing or paused (#33): its key (`message\nattachment`), its state
    // ("", "loading", "playing", "paused"), how far it is (0 to 1) and the time (`0:03`).
    // The app lock (#44). `lockCover`: "" (nothing covers the window), "startup" (the
    // passphrase opens the databases) or "locked". The rest are the lock screen's and the
    // settings' state.
    // Linking an account (#213). `linkState`: "" (not linking), "waiting" (asked, no code
    // yet), "showing" (the QR code is up) or "failed" (`linkProblem` says why).
    // `linkQr` is the code as a `data:` URL; `linkCountdown` the time left, as `4:05`.
    qproperty!("linkState", Member = link_state, Notify = link_changed);
    qproperty!("linkQr", Member = link_qr, Notify = link_changed);
    // The account the link dialog links again (#50), by name; "" when it links a new one.
    qproperty!("relinkName", Member = relink_name, Notify = link_changed);
    qproperty!("linkProblem", Member = link_problem, Notify = link_changed);
    qproperty!(
        "linkCountdown",
        Member = link_countdown,
        Notify = link_changed
    );
    qproperty!("lockCover", Member = lock_cover, Notify = lock_changed);
    qproperty!(
        "appLockEnabled",
        Member = app_lock_enabled,
        Notify = lock_changed
    );
    qproperty!("lockBusy", Member = lock_busy, Notify = lock_changed);
    qproperty!("lockProblem", Member = lock_problem, Notify = lock_changed);
    qproperty!(
        "lockSettingBusy",
        Member = lock_setting_busy,
        Notify = lock_changed
    );
    qproperty!(
        "lockSettingProblem",
        Member = lock_setting_problem,
        Notify = lock_changed
    );
    // The settings ask to remove an old keyring copy of a key (`old_key_copies`).
    qproperty!(
        "lockOldCopies",
        Member = lock_old_copies,
        Notify = lock_changed
    );
    qproperty!(
        "autoLockMinutes",
        Member = auto_lock_minutes,
        Notify = lock_changed
    );
    qproperty!(
        "keepRunning",
        Member = keep_running,
        Notify = window_changed
    );
    qproperty!("voiceKey", Member = voice_key, Notify = voice_changed);
    // Recording a voice note: the file QML's recorder writes, "" when not recording.
    qproperty!("voiceUrl", Member = voice_url, Notify = recording_changed);
    // A recording whose send failed for now, by its length: Send tries it again. 0 = none.
    qproperty!(
        "voiceKeptMs",
        Member = voice_kept_ms,
        Notify = recording_changed
    );
    qproperty!(
        "voiceAllowed",
        Member = voice_allowed,
        Notify = recording_changed
    );
    qproperty!("voiceState", Member = voice_state, Notify = voice_changed);
    qproperty!(
        "voiceProgress",
        Member = voice_progress,
        Notify = voice_changed
    );
    qproperty!("voiceTime", Member = voice_time, Notify = voice_changed);
    qproperty!(
        "viewerWidth",
        Member = viewer_width,
        Notify = viewer_changed
    );
    qproperty!(
        "viewerHeight",
        Member = viewer_height,
        Notify = viewer_changed
    );
    qproperty!(
        "viewerColor",
        Member = viewer_color,
        Notify = viewer_changed
    );
    // The viewer shows a view-once photo: no Save as…, and it's gone once closed (#38).
    qproperty!("viewerOnce", Member = viewer_once, Notify = viewer_changed);

    #[qsignal]
    fn backend_changed(&mut self);
    #[qsignal]
    fn server_changed(&mut self);
    #[qsignal]
    fn startup_state_changed(&mut self);
    #[qsignal]
    fn startup_changed(&mut self);
    #[qsignal]
    fn startup_log_changed(&mut self);
    #[qsignal]
    fn connection_changed(&mut self);
    #[qsignal]
    fn history_changed(&mut self);
    #[qsignal]
    fn accounts_changed(&mut self);
    #[qsignal]
    fn account_list_changed(&mut self);
    #[qsignal]
    fn last_ping_changed(&mut self);
    #[qsignal]
    fn last_error_changed(&mut self);
    #[qsignal]
    fn chat_count_changed(&mut self);
    #[qsignal]
    fn chat_filter_changed(&mut self);
    #[qsignal]
    fn shortcuts_changed(&mut self);

    /// Scroll the open chat back to where it was: row `index` (newest is 0) with its bottom
    /// `offset` pixels below the view's bottom edge.
    #[qsignal]
    fn scroll_restore(&mut self, index: i32, offset: i32);
    #[qsignal]
    fn current_chat_changed(&mut self);
    #[qsignal]
    fn has_older_changed(&mut self);
    #[qsignal]
    fn loading_older_changed(&mut self);
    #[qsignal]
    fn at_latest_changed(&mut self);
    #[qsignal]
    fn editing_changed(&mut self);
    #[qsignal]
    fn chat_scheduled_changed(&mut self);
    #[qsignal]
    fn telegram_changed(&mut self);
    #[qsignal]
    fn backup_changed(&mut self);
    #[qsignal]
    fn backup_make_changed(&mut self);
    #[qsignal]
    fn window_changed(&mut self);
    #[qsignal]
    fn telegram_imports_changed(&mut self);
    #[qsignal]
    fn picked_changed(&mut self);
    #[qsignal]
    fn search_changed(&mut self);
    #[qsignal]
    fn find_changed(&mut self);
    #[qsignal]
    fn new_chat_changed(&mut self);
    #[qsignal]
    fn forward_changed(&mut self);
    #[qsignal]
    fn safety_changed(&mut self);
    #[qsignal]
    fn receipts_changed(&mut self);
    #[qsignal]
    fn replying_changed(&mut self);
    #[qsignal]
    fn can_jump_back_changed(&mut self);
    /// Show row `index` (newest is 0) in the middle of the view and flash it: the message
    /// a quote pointed to.
    #[qsignal]
    fn message_jump(&mut self, index: i32);
    /// Open the chat at row `index` (newest is 0), the first unread message: its "unread
    /// messages" line near the top of the view.
    #[qsignal]
    fn scroll_to_unread(&mut self, index: i32);
    #[qsignal]
    fn unread_total_changed(&mut self);
    #[qsignal]
    fn tray_icon_changed(&mut self);
    #[qsignal]
    fn notifications_enabled_changed(&mut self);
    #[qsignal]
    fn notification_privacy_changed(&mut self);
    #[qsignal]
    fn draw_attention_changed(&mut self);
    #[qsignal]
    fn notification_sound_changed(&mut self);
    #[qsignal]
    fn sound_available_changed(&mut self);
    #[qsignal]
    fn badge_count_changed(&mut self);
    #[qsignal]
    fn reaction_notifications_changed(&mut self);
    #[qsignal]
    fn muted_prefs_changed(&mut self);
    #[qsignal]
    fn viewer_changed(&mut self);
    #[qsignal]
    fn video_changed(&mut self);
    #[qsignal]
    fn gifs_changed(&mut self);
    #[qsignal]
    fn uploads_changed(&mut self);
    #[qsignal]
    fn voice_changed(&mut self);
    #[qsignal]
    fn recording_changed(&mut self);
    #[qsignal]
    fn lock_changed(&mut self);
    #[qsignal]
    fn link_changed(&mut self);

    /// A thumbnail arrived (`url`, a `data:` URL) or could not be loaded (`problem`). QML
    /// handlers must not call back into the hub: it is still busy.
    #[qsignal]
    fn attachment_loaded(
        &mut self,
        message: String,
        attachment: String,
        url: String,
        problem: String,
    );

    /// Draw attention to the window for `msec` milliseconds, 0 meaning until it's
    /// activated (`QWindow::alert`). Only while it isn't active: that's QML's to know.
    #[qsignal]
    fn attention_requested(&mut self, msec: i32);

    /// Bring the window to the front: a notification was clicked.
    #[qsignal]
    fn raise_requested(&mut self);

    /// Show this as the tray icon's message: the fallback where the desktop has no
    /// notification service Lunfa can use.
    #[qsignal]
    fn tray_message(&mut self, title: String, body: String);

    /// The open chat changed: show its saved draft, with the cursor at `cursor`.
    #[qsignal]
    fn draft_restored(&mut self, text: String, cursor: i32);

    /// A command failed. `request_id` matches the id the slot used.
    #[qsignal]
    fn error_occurred(&mut self, request_id: i64, message: String);

    /// Something worked that the person should hear about ("Saved Plan.pdf"): a short
    /// note above the composer.
    #[qsignal]
    fn notice(&mut self, message: String);

    /// Asks the core for everything the window shows.
    #[qslot]
    fn refresh(&mut self) {
        let info = self.request_id();
        self.submit(Command::GetInfo { request_id: info });
        let startup = self.request_id();
        self.submit(Command::GetStartupState {
            request_id: startup,
        });
        let accounts = self.request_id();
        self.submit(Command::ListAccounts {
            request_id: accounts,
        });
        let lock = self.request_id();
        self.submit(Command::GetAppLock { request_id: lock });
    }

    /// Refreshes the time of the startup step under way; QML calls it while the startup
    /// screen shows.
    #[qslot]
    fn tick_startup(&mut self) {
        startup::tick_startup(self);
    }

    /// Runs the startup step that failed again.
    #[qslot]
    fn retry_startup(&mut self) {
        startup::retry_startup(self);
    }

    /// Asks for this run's newest log lines; they arrive as `startupLog`.
    #[qslot]
    fn show_log(&mut self) {
        startup::show_log(self);
    }

    /// The person carries on without the accounts that failed to open.
    #[qslot]
    fn continue_startup(&mut self) {
        startup::continue_startup(self);
    }

    /// The person closed the history banner (only an ended import can be closed).
    #[qslot]
    fn dismiss_history(&mut self) {
        startup::dismiss_history(self);
    }

    /// Times a round trip to the core.
    #[qslot]
    fn ping(&mut self) {
        let request_id = self.request_id();
        self.pending
            .insert(request_id, Pending::Ping(Instant::now()));
        self.submit(Command::Ping { request_id });
    }

    /// The emoji picker's tabs, recent ones first, as JSON `[{id, icon, title, emoji}]`.
    #[qslot]
    fn emoji_sections(&mut self) -> String {
        emoji::sections(self)
    }

    /// The emoji whose words start with those of `query`, as a JSON list of strings.
    #[qslot]
    fn emoji_matches(&mut self, query: String) -> String {
        emoji::matches(&query)
    }

    /// The picker put `emoji` in the composer: it goes first in the recent ones.
    #[qslot]
    fn emoji_used(&mut self, emoji: String) {
        emoji::used(self, &emoji);
    }

    /// The open group's members matching `query` (typed after @), as JSON
    /// `[{recipient, name}]` for the mention picker (#255).
    #[qslot]
    fn mention_matches(&mut self, query: String) -> String {
        mentions::mention_matches(self, &query)
    }

    /// The mention picker chose `recipient`: returns the name to type after the @.
    #[qslot]
    fn pick_mention(&mut self, recipient: String) -> String {
        mentions::pick_mention(self, &recipient)
    }

    /// Sends our group message again to the members it missed (#255).
    #[qslot]
    fn retry_send(&mut self, key: String) {
        messages::retry_send(self, key);
    }

    /// Opens a view-once photo in the viewer, this once (#38). Closing the viewer forgets it.
    #[qslot]
    fn open_view_once(&mut self, message: String) {
        view_once::open_view_once(self, message);
    }

    /// Sets the open chat's disappearing-message timer, in seconds; 0 turns it off (#38).
    #[qslot]
    fn set_chat_timer(&mut self, seconds: i32) {
        timer::set_chat_timer(self, seconds);
    }

    /// The ✓✓ switch: puts the open chat's person on the read-receipt list, or takes
    /// them off (#85).
    #[qslot]
    fn set_chat_receipts(&mut self, on: bool) {
        receipts::set_chat_receipts(self, on);
    }

    /// The timer's choices for the menu, as JSON: `[{seconds, label}]`, Off first.
    #[qslot]
    fn timer_choices(&self) -> String {
        timer::timer_choices()
    }

    /// Opens a chat: shows its header at once and loads its newest messages.
    #[qslot]
    fn open_chat(&mut self, chat_id: String) {
        chats::open_chat(self, chat_id);
    }

    /// Opens the chat `step` places down the list (up when negative), stopping at the ends;
    /// the first chat when none is open (Alt+Up/Down).
    #[qslot]
    fn open_adjacent_chat(&mut self, step: i32) {
        chats::open_adjacent_chat(self, step);
    }

    /// Ctrl+Tab: back to the chat opened before; presses in quick succession walk further
    /// back. `forward` walks the other way (Ctrl+Shift+Tab).
    #[qslot]
    fn walk_recent_chats(&mut self, forward: bool) {
        chats::walk_recent_chats(self, forward);
    }

    /// Closes the open chat (Esc, once nothing else is open over it).
    #[qslot]
    fn close_chat(&mut self) {
        chats::close_chat(self);
    }

    /// Accepts a message request: we can reply, and they see receipts.
    /// `account` and `chat`: the ids the bar showed (currentAccount, currentChatId).
    #[qslot]
    fn accept_chat(&mut self, account: String, chat: String) {
        requests::act(self, requests::ChatAction::Accept, &account, &chat);
    }

    /// Blocks the person; the chat stays, with Unblock.
    /// `account` and `chat`: the ids the bar showed (currentAccount, currentChatId).
    #[qslot]
    fn block_chat(&mut self, account: String, chat: String) {
        requests::act(self, requests::ChatAction::Block, &account, &chat);
    }

    /// Unblocks the person (which accepts the chat too).
    /// `account` and `chat`: the ids the bar showed (currentAccount, currentChatId).
    #[qslot]
    fn unblock_chat(&mut self, account: String, chat: String) {
        requests::act(self, requests::ChatAction::Unblock, &account, &chat);
    }

    /// Deletes a chat and its messages from all our devices.
    /// `account` and `chat`: the ids the bar showed (currentAccount, currentChatId).
    #[qslot]
    fn delete_chat(&mut self, account: String, chat: String) {
        requests::act(self, requests::ChatAction::Delete, &account, &chat);
    }

    /// Shows only the chats whose name contains `text` (type-to-search); "" shows all.
    #[qslot]
    fn set_chat_filter(&mut self, text: String) {
        chats::set_chat_filter(self, text);
    }

    /// The mouse is over the chat list (`true`) or left it: rows don't move under it (#41).
    #[qslot]
    fn set_chat_list_hovered(&mut self, hovered: bool) {
        chats::set_chat_list_hovered(self, hovered);
    }

    /// Opens the first chat the search shows (Enter in the search field). Returns whether
    /// there was one.
    #[qslot]
    fn open_first_match(&mut self) -> bool {
        chats::open_first_match(self)
    }

    /// QML reports where the open chat is scrolled to: the message at the view's bottom
    /// edge and how far below it its bottom is; an empty key when at the bottom.
    #[qslot]
    fn set_scroll_anchor(&mut self, key: String, offset: i32) {
        messages::set_scroll_anchor(self, key, offset);
    }

    /// The composer's text and cursor changed: kept as the open chat's draft.
    #[qslot]
    fn set_draft(&mut self, text: String, cursor: i32) {
        lock::note_activity(self);
        messages::set_draft(self, text, cursor);
    }

    /// Shows another linked account's chats. Its list is already here (kept current in
    /// the background), and is asked for again to be sure.
    #[qslot]
    fn switch_account(&mut self, account_id: String) {
        accounts::switch_account(self, account_id);
    }

    /// QML reports whether the open chat's newest messages are on screen: the window is
    /// active and the view is at the bottom. While they are, the hub marks what arrives
    /// read; it decides when, QML only reports.
    #[qslot]
    fn set_viewing(&mut self, viewing: bool) {
        messages::set_viewing(self, viewing);
    }

    /// Loads the page above the oldest loaded message. Does nothing while a page is
    /// loading or when there is nothing older.
    #[qslot]
    fn load_older(&mut self) {
        messages::load_older(self);
    }

    /// Reloads the newest messages, after scrolling far up dropped them.
    #[qslot]
    fn load_latest(&mut self) {
        messages::load_latest(self);
    }

    /// Loads the page below the newest loaded message, after a jump. Does nothing while a
    /// page is loading or when the newest are already here.
    #[qslot]
    fn load_newer(&mut self) {
        messages::load_newer(self);
    }

    /// A click on the quote of reply `from`: shows the quoted message `key`, and keeps
    /// `from` for the ↓ button to come back to.
    #[qslot]
    fn jump_to_quote(&mut self, key: String, from: String) {
        messages::jump_to_quote(self, key, from);
    }

    /// The ↓ button: back to the last reply we jumped from. Returns whether there was one
    /// (else the button goes to the bottom).
    #[qslot]
    fn jump_back(&mut self) -> bool {
        messages::jump_back(self)
    }

    /// Shows message `key` of the open chat: at once if it is loaded, else after loading
    /// the messages around it.
    #[qslot]
    fn jump_to_message(&mut self, key: String) {
        messages::jump_to_message(self, key);
    }

    /// Up in an empty composer: starts editing our newest message, if Signal still lets
    /// us. Returns its text for the composer, or "" when there is none to edit.
    #[qslot]
    fn edit_last(&mut self) -> String {
        messages::edit_last(self)
    }

    /// What the schedule dialog offers, as JSON: `presets` [{label, date, hour, minute}]
    /// and `days` [{label, date}] (#39).
    #[qslot]
    fn schedule_options(&mut self) -> String {
        schedule::schedule_options(self)
    }

    /// Opens the Signal backup import screen (#45).
    #[qslot]
    fn open_backup(&mut self) {
        backup::open_backup(self);
    }

    /// The backup folder picker chose `folder` (a `file:` URL).
    #[qslot]
    fn choose_backup_folder(&mut self, folder: String) {
        backup::choose_backup_folder(self, &folder);
    }

    /// Imports the picked backup with recovery key `key`. Returns whether it started.
    #[qslot]
    fn start_backup_import(&mut self, key: String) -> bool {
        backup::start_backup_import(self, key)
    }

    /// Closes the backup import screen; a running import goes on.
    #[qslot]
    fn close_backup(&mut self) {
        backup::close_backup(self);
    }

    /// Opens the screen for making a Signal backup (#284).
    #[qslot]
    fn open_backup_make(&mut self) {
        backup_make::open_backup_make(self);
    }

    /// The folder picker chose where the backup goes (a `file:` URL).
    #[qslot]
    fn choose_backup_make_folder(&mut self, folder: String) {
        backup_make::choose_backup_make_folder(self, &folder);
    }

    /// Makes the backup in the picked folder.
    #[qslot]
    fn start_backup_make(&mut self) {
        backup_make::start_backup_make(self);
    }

    /// Closes the screen; a backup being made goes on.
    #[qslot]
    fn close_backup_make(&mut self) {
        backup_make::close_backup_make(self);
    }

    /// Copy the backup's photos and files into Lunfa (`true`), or leave them in its folder.
    #[qslot]
    fn set_backup_copy(&mut self, copy: bool) {
        backup::set_backup_copy(self, copy);
    }

    /// Stops the running backup import; what it saved stays.
    #[qslot]
    fn cancel_backup_import(&mut self) {
        backup::cancel_backup_import(self);
    }

    /// Opens the Telegram import screen: the staged import, or a folder to pick.
    #[qslot]
    fn open_telegram(&mut self) {
        telegram::open_telegram(self);
    }

    /// Reads the Telegram export in `folder` (a `file:` URL or a path).
    #[qslot]
    fn stage_telegram(&mut self, folder: String) {
        telegram::stage_telegram(self, folder);
    }

    /// Where the staged Telegram chat `key` goes: "signal" (into `chat`), "local", "skip".
    #[qslot]
    fn set_telegram_match(&mut self, key: String, to: String, chat: String) {
        telegram::set_telegram_match(self, key, to, chat);
    }

    /// One choice for many staged Telegram chats: "skip_groups", "skip_unmatched" or
    /// "accept_suggestions" (hub/telegram.rs, `bulk_telegram`).
    #[qslot]
    fn bulk_telegram(&mut self, action: String) {
        telegram::bulk_telegram(self, action);
    }

    /// Drops the staged Telegram import.
    #[qslot]
    fn discard_telegram(&mut self) {
        telegram::discard_telegram(self);
    }

    /// Saves the staged Telegram import into the history.
    #[qslot]
    fn commit_telegram(&mut self) {
        telegram::commit_telegram(self);
    }

    /// Stops saving the Telegram import: nothing of it is kept, and it stays staged.
    #[qslot]
    fn cancel_telegram(&mut self) {
        telegram::cancel_telegram(self);
    }

    /// Asks for the saved Telegram imports (Settings).
    #[qslot]
    fn list_telegram_imports(&mut self) {
        telegram::list_telegram_imports(self);
    }

    /// Moves the chat `key` of the saved import `batch`: `to` is "signal" (into
    /// `chat`), "local" or "skip".
    #[qslot]
    fn rematch_telegram_chat(&mut self, batch: String, key: String, to: String, chat: String) {
        telegram::rematch_telegram_chat(self, batch, key, to, chat);
    }

    /// Removes the saved Telegram import `batch` and every message it brought.
    #[qslot]
    fn remove_telegram_import(&mut self, batch: String) {
        telegram::remove_telegram_import(self, batch);
    }

    /// The Telegram import screen closed; the staged import stays for next time.
    #[qslot]
    fn close_telegram(&mut self) {
        telegram::close_telegram(self);
    }

    /// Schedules `text` for the open chat at local `date` (YYYY-MM-DD) `hour`:`minute`.
    /// Returns whether it was taken (the composer then clears); says why not otherwise.
    #[qslot]
    fn schedule_send(&mut self, text: String, date: String, hour: i32, minute: i32) -> bool {
        schedule::schedule_send(self, text, date, hour, minute)
    }

    /// A schedule of the open chat as the edit dialog starts: `{text, date, hour, minute}`.
    #[qslot]
    fn scheduled_fields(&mut self, key: String) -> String {
        schedule::scheduled_fields(self, &key)
    }

    /// Changes a schedule's text and time; a missed or failed one waits again.
    #[qslot]
    fn edit_scheduled(
        &mut self,
        key: String,
        text: String,
        date: String,
        hour: i32,
        minute: i32,
    ) -> bool {
        schedule::edit_scheduled(self, key, text, date, hour, minute)
    }

    /// Sends a schedule now (a missed or failed one, say).
    #[qslot]
    fn send_scheduled_now(&mut self, key: String) {
        schedule::send_scheduled_now(self, key);
    }

    /// Drops a schedule.
    #[qslot]
    fn cancel_scheduled(&mut self, key: String) {
        schedule::cancel_scheduled(self, key);
    }

    /// Picks files for the next send: `file:` URLs, one per line (the 📎 button's dialog,
    /// or files dropped on the chat). Says why when some can't be sent.
    #[qslot]
    fn add_files(&mut self, urls: String) {
        files::add_files(self, urls);
    }

    /// Takes picked file `index` back out (its ✕).
    #[qslot]
    fn remove_file(&mut self, index: i32) {
        files::remove_file(self, index);
    }

    /// Searches messages for `query` (debounced in QML), of `kind` ("" for any, media,
    /// files, links, voice), from the first page (#42).
    #[qslot]
    fn search_messages(&mut self, query: String, kind: String) {
        search::search_messages(self, query, kind);
    }

    /// The next page of hits, when the list reaches its end.
    #[qslot]
    fn search_more_hits(&mut self) {
        search::search_more(self);
    }

    /// Opens hit `index` in its chat, at the message.
    #[qslot]
    fn open_search_hit(&mut self, index: i32) {
        search::open_search_hit(self, index);
    }

    /// Only messages from the person of direct chat `chat` ("" for anyone).
    #[qslot]
    fn set_search_sender(&mut self, chat: String) {
        search::set_search_sender(self, &chat);
    }

    /// Only messages in date range `range` (week, month, year or older; "" for any time).
    #[qslot]
    fn set_search_dates(&mut self, range: String) {
        search::set_search_dates(self, &range);
    }

    /// Only messages of account `account` (an id of accountList, "" for every account).
    #[qslot]
    fn set_search_account(&mut self, account: String) {
        search::set_search_account(self, &account);
    }

    /// Every search filter off.
    #[qslot]
    fn clear_search_filters(&mut self) {
        search::clear_search_filters(self);
    }

    /// The people the "From…" picker lists for `text`, as JSON [{chat, title, initials,
    /// tint}], at most 8.
    #[qslot]
    fn search_people(&self, text: String) -> String {
        search::search_people(self, &text)
    }

    /// Finds `query` in the open chat (debounced in QML) and shows the newest hit (#42).
    #[qslot]
    fn find_in_chat(&mut self, query: String) {
        find::find_in_chat(self, query);
    }

    /// Steps to the next older hit (`older`), or back to a newer one.
    #[qslot]
    fn find_step(&mut self, older: bool) {
        find::find_step(self, older);
    }

    /// The shown find hit's text with its matches marked, as rich text; "" for any
    /// other message.
    #[qslot]
    fn find_styled(&self, key: String) -> String {
        find::find_styled(self, &key)
    }

    /// The new-chat dialog opened: asks the core for the shown account's contacts.
    #[qslot]
    fn open_new_chat(&mut self) {
        new_chat::open(self);
    }

    /// The new-chat dialog's filter: only contacts whose name contains it.
    #[qslot]
    fn filter_new_chat(&mut self, query: String) {
        new_chat::filter(self, query);
    }

    /// Opens the chat with `recipient` (a contact's), making it if they have none yet.
    #[qslot]
    fn start_chat(&mut self, recipient: String) {
        new_chat::start(self, &recipient);
    }

    /// The new-chat dialog closed.
    #[qslot]
    fn close_new_chat(&mut self) {
        new_chat::close(self);
    }

    /// The message menu's Forward…: opens the dialog for message `key`. False when it
    /// can't be forwarded.
    #[qslot]
    fn open_forward(&mut self, key: String) -> bool {
        forward::open(self, &key)
    }

    /// The forward dialog's filter: only chats whose name contains it.
    #[qslot]
    fn filter_forward(&mut self, query: String) {
        forward::filter(self, query);
    }

    /// Picks chat `chat` to forward to, or unpicks it. False when five are picked.
    #[qslot]
    fn toggle_forward_target(&mut self, chat: String) -> bool {
        forward::toggle(self, &chat)
    }

    /// Sends the forward to the chats picked, with `comment` after it if not empty.
    #[qslot]
    fn send_forward(&mut self, comment: String) {
        forward::send(self, comment);
    }

    /// The forward dialog closed.
    #[qslot]
    fn close_forward(&mut self) {
        forward::close(self);
    }

    /// "Send anyway" on a send held by a changed safety number: accept it and send.
    #[qslot]
    fn send_anyway(&mut self) {
        safety::send_anyway(self);
    }

    /// Cancel on that dialog: the message stays, failed.
    #[qslot]
    fn cancel_held_send(&mut self) {
        safety::cancel_held(self);
    }

    /// The header's shield: the open direct chat's safety number.
    #[qslot]
    fn show_safety_number(&mut self) {
        safety::show(self);
    }

    /// The safety-number view closed.
    #[qslot]
    fn close_safety_number(&mut self) {
        safety::close(self);
    }

    /// The find bar closed.
    #[qslot]
    fn close_find(&mut self) {
        find::close_find(self);
    }

    /// The ① switch on a picked photo or video: send it as view-once media (#38).
    #[qslot]
    fn set_view_once(&mut self, on: bool) {
        files::set_view_once(self, on);
    }

    /// The message menu's Edit: starts editing message `key` of the open chat, if Signal
    /// still lets us. Returns its text for the composer, or "" when it can't be edited.
    #[qslot]
    fn start_edit(&mut self, key: String) -> String {
        messages::start_edit(self, key)
    }

    /// The message menu's Reply (or a double click): the next send from the composer
    /// quotes message `key`. Returns whether it can be replied to.
    #[qslot]
    fn start_reply(&mut self, key: String) -> bool {
        messages::start_reply(self, key)
    }

    /// Ctrl+Up / Ctrl+Down: picks an older or newer loaded message to reply to. Returns
    /// its row to show, or -1 when nothing is picked now.
    #[qslot]
    fn step_reply(&mut self, older: bool) -> i32 {
        messages::step_reply(self, older)
    }

    /// Stops replying (Esc, or the reply bar's ✕); the composer keeps its text.
    #[qslot]
    fn cancel_reply(&mut self) {
        messages::cancel_reply(self);
    }

    /// Reacts to message `key` with `emoji`, or takes our reaction off if it is already
    /// `emoji` (a click on our own reaction does that). The bubble changes when the core
    /// says it did.
    #[qslot]
    fn react(&mut self, key: String, emoji: String) {
        messages::react(self, key, emoji);
    }

    /// Deletes message `key`: for everyone (ours, within Signal's time limit), or only on
    /// this account's devices. The timeline changes when the core says it did.
    #[qslot]
    fn delete_message(&mut self, key: String, for_everyone: bool) {
        messages::delete_message(self, key, for_everyone);
    }

    /// What the message menu offers for message `key` of the open chat, as JSON:
    /// `{"copy", "edit", "reply", "react", "delete", "delete_for_everyone"}`, each a bool,
    /// and `"reaction"`: our reaction's emoji, or "".
    #[qslot]
    fn message_actions(&mut self, key: String) -> String {
        messages::message_actions(self, &key)
    }

    /// The text the message menu's Copy puts on the clipboard, or "".
    #[qslot]
    fn message_text(&mut self, key: String) -> String {
        messages::message_text(self, &key)
    }

    /// Stops editing without changing the message (Esc, or the edit bar's ✕).
    #[qslot]
    fn cancel_edit(&mut self) {
        messages::cancel_edit(self);
    }

    /// Sends `text` to the open chat. Returns whether it was taken (the composer then
    /// clears): the message shows at once as "sending". While editing, `text` replaces
    /// the edited message's instead.
    #[qslot]
    fn send_text(&mut self, text: String) -> bool {
        messages::send_text(self, text)
    }

    /// Picks what notifications say: `name_and_message`, `name_only` or `nothing`. Saved
    /// for the next start.
    #[qslot]
    fn set_notification_privacy(&mut self, name: String) {
        notifications::set_notification_privacy(self, name);
    }

    /// Turns desktop notifications on or off. Saved for the next start.
    #[qslot]
    fn set_notifications_enabled(&mut self, enabled: bool) {
        notifications::set_notifications_enabled(self, enabled);
    }

    /// Whether a notification also draws attention to the window. Saved for the next start.
    #[qslot]
    fn set_draw_attention(&mut self, draw_attention: bool) {
        notifications::set_draw_attention(self, draw_attention);
    }

    /// Whether notifications ask for the desktop's message sound. Saved for the next start.
    #[qslot]
    fn set_notification_sound(&mut self, sound: bool) {
        notifications::set_notification_sound(self, sound);
    }

    /// What the tray badge counts: `messages` or `chats`. Saved for the next start.
    #[qslot]
    fn set_badge_count(&mut self, name: String) {
        notifications::set_badge_count(self, name);
    }

    /// Whether reactions to our messages notify. Saved for the next start.
    #[qslot]
    fn set_reaction_notifications(&mut self, on: bool) {
        notifications::set_reaction_notifications(self, on);
    }

    /// One of the muted-chat switches: `badge`, `mentions` or `replies`. Saved for the
    /// next start.
    #[qslot]
    fn set_muted_pref(&mut self, name: String, on: bool) {
        notifications::set_muted_pref(self, &name, on);
    }

    /// A key press in the settings screen, while it waits for action `id`'s new keys
    /// (`event.key` and `event.modifiers`). Returns whether it's done waiting: false while
    /// only modifiers are held.
    #[qslot]
    fn press_shortcut_keys(&mut self, id: String, key: i32, modifiers: i32) -> bool {
        shortcuts::press_shortcut_keys(self, id, key, modifiers)
    }

    /// Turns action `id`'s shortcut off.
    #[qslot]
    fn turn_off_shortcut(&mut self, id: String) {
        shortcuts::turn_off_shortcut(self, id);
    }

    /// Puts action `id`'s default keys back.
    #[qslot]
    fn reset_shortcut(&mut self, id: String) {
        shortcuts::reset_shortcut(self, id);
    }

    /// Puts every default back.
    #[qslot]
    fn reset_all_shortcuts(&mut self) {
        shortcuts::reset_all_shortcuts(self);
    }

    /// Clears the settings screen's note (it closed, or a new change began).
    #[qslot]
    fn clear_shortcut_note(&mut self) {
        shortcuts::clear_shortcut_note(self);
    }

    /// The tray's message (the fallback notification) was clicked.
    #[qslot]
    fn tray_message_clicked(&mut self) {
        notifications::tray_message_clicked(self);
    }

    /// A picture's thumbnail in the open chat, as a `data:` URL, or empty while it loads.
    /// Starts loading it unless it is loading already or failed (see
    /// [`UiHub::retry_attachment`]); `attachmentLoaded` says when it arrives.
    #[qslot]
    fn attachment_thumbnail(&mut self, message: String, attachment: String) -> String {
        attachments::attachment_thumbnail(self, message, attachment)
    }

    /// Why a picture's thumbnail could not be loaded, or empty.
    #[qslot]
    fn attachment_problem(&mut self, message: String, attachment: String) -> String {
        attachments::attachment_problem(self, message, attachment)
    }

    /// Tries a picture's thumbnail again (the person clicked a failed tile).
    #[qslot]
    fn retry_attachment(&mut self, message: String, attachment: String) {
        attachments::retry_attachment(self, message, attachment);
    }

    /// Opens the viewer on a picture of the open chat and loads the whole picture.
    #[qslot]
    fn open_picture(&mut self, message: String, attachment: String) {
        attachments::open_picture(self, message, attachment);
    }

    /// The file name the save dialog suggests for an attachment of the open chat; "" if
    /// there is no such attachment.
    #[qslot]
    fn attachment_save_name(&mut self, message: String, attachment: String) -> String {
        attachments::attachment_save_name(self, message, attachment)
    }

    /// The viewer's picture, as `[message, attachment]` keys for Save as…; empty when the
    /// viewer is closed.
    #[qslot]
    fn viewer_keys(&mut self) -> Vec<String> {
        attachments::viewer_keys(self)
    }

    /// Saves an attachment of the open chat to `file_url` (the save dialog's `file:`
    /// URL). `notice` says when it is written; an error says why not.
    #[qslot]
    fn save_attachment(&mut self, message: String, attachment: String, file_url: String) {
        attachments::save_attachment(self, message, attachment, file_url);
    }

    /// Opens video `attachment` of message `message` (in the open chat) in the viewer.
    #[qslot]
    fn open_video(&mut self, message: String, attachment: String) {
        video::open_video(self, message, attachment);
    }

    /// Closes the video viewer and stops serving its video.
    #[qslot]
    fn close_video(&mut self) {
        video::close_video(self);
    }

    /// A GIF's tile was made in the open chat: play it muted and looped (`gifUrls`).
    #[qslot]
    fn show_gif(&mut self, message: String, attachment: String) {
        gif::show_gif(self, message, attachment);
    }

    /// A GIF's tile went: stop serving it.
    #[qslot]
    fn hide_gif(&mut self, message: String, attachment: String) {
        gif::hide_gif(self, &message, &attachment);
    }

    /// Closes the viewer and lets go of the whole picture.
    #[qslot]
    fn close_viewer(&mut self) {
        attachments::close_viewer(self);
    }

    /// Plays a voice note of the open chat, or pauses or resumes it if it is the one
    /// The mic was clicked: ask the core for a file to record into, as `extension` (m4a
    /// or ogg, whichever Qt can encode). `voiceUrl` names it.
    #[qslot]
    fn start_voice_note(&mut self, extension: String) {
        recording::start(self, extension);
    }

    /// The recording is done: send it.
    #[qslot]
    fn send_voice_note(&mut self, duration_ms: i32) {
        recording::send(self, duration_ms);
    }

    /// Throw the recording away.
    #[qslot]
    fn cancel_voice_note(&mut self) {
        recording::cancel(self);
    }

    /// The recorder failed: say so, and throw the file away.
    #[qslot]
    fn voice_note_failed(&mut self, message: String) {
        recording::failed(self, &message);
    }

    /// playing. Its bytes load first; `voiceState` says "loading" meanwhile.
    #[qslot]
    fn toggle_voice(&mut self, message: String, attachment: String) {
        voice::toggle_voice(self, message, attachment);
    }

    /// How long a voice note lasts (`0:12`), once it has been played; "" before.
    #[qslot]
    fn voice_duration(&mut self, message: String, attachment: String) -> String {
        voice::voice_duration(self, message, attachment)
    }

    /// Before the link dialog opens: `again` links the shown account again, if the phone
    /// unlinked it (#50), else a new account. Returns false when there's nothing to link
    /// again.
    #[qslot]
    fn prepare_link(&mut self, again: bool) -> bool {
        link::prepare_link(self, again)
    }

    /// Links a new account (#213), or the one `prepareLink(true)` chose again: asks the
    /// core for a QR code for the phone to scan.
    /// `history`: bring the phone's message history.
    #[qslot]
    fn start_link(&mut self, device_name: String, history: bool) {
        link::start_link(self, device_name, history);
    }

    /// Stops the link that's running, or closes a failed one.
    #[qslot]
    fn cancel_link(&mut self) {
        link::cancel_link(self);
    }

    /// Each second while the QR code shows: counts down.
    #[qslot]
    fn link_tick(&mut self) {
        link::link_tick(self);
    }

    /// The lock screen's passphrase: opens the databases at startup, or unlocks the
    /// window. `lockBusy` while it is checked; `lockProblem` says why it didn't work.
    #[qslot]
    fn unlock_app(&mut self, passphrase: String) {
        lock::unlock_app(self, passphrase);
    }

    /// Locks the window now (Ctrl+L), when the app lock is on.
    #[qslot]
    fn lock_app(&mut self) {
        lock::lock_app(self);
    }

    /// Turns the app lock on with this passphrase, typed twice. `lockSettingProblem`
    /// says why not.
    #[qslot]
    fn enable_app_lock(&mut self, passphrase: String, repeat: String) {
        lock::enable_app_lock(self, passphrase, repeat);
    }

    /// Replaces the app lock's passphrase.
    #[qslot]
    fn change_app_lock(&mut self, old: String, new: String, repeat: String) {
        lock::change_app_lock(self, old, new, repeat);
    }

    /// Remove the old keyring copies of the keys: the passphrase, typed again, opens the
    /// lock so the core can finish it.
    #[qslot]
    fn remove_old_key_copies(&mut self, passphrase: String) {
        lock::remove_old_key_copies(self, passphrase);
    }

    /// "Not now": the old copies stay, and the question goes.
    #[qslot]
    fn dismiss_old_key_copies(&mut self) {
        lock::dismiss_old_key_copies(self);
    }

    /// Turns the app lock off; the keys go back to the keyring.
    #[qslot]
    fn disable_app_lock(&mut self, passphrase: String) {
        lock::disable_app_lock(self, passphrase);
    }

    /// The settings dialog closed: forget its last problem.
    #[qslot]
    fn clear_lock_problem(&mut self) {
        lock::clear_lock_problem(self);
    }

    /// Settings: let a real Signal account link, or not (release builds on production).
    #[qslot]
    fn set_production_link(&mut self, on: bool) {
        link::set_production_link(self, on);
    }

    /// Closing the window keeps Lunfa running (`on`), or quits it; saved.
    #[qslot]
    fn set_keep_running(&mut self, on: bool) {
        background::set_keep_running(self, on);
    }

    /// Lock after `minutes` without use (one of the choices; 0 is off), and save it.
    #[qslot]
    fn set_auto_lock(&mut self, minutes: i32) {
        lock::set_auto_lock(self, minutes);
    }

    /// The window was used (pointer, keys, focus): QML calls this, at most every few
    /// seconds.
    #[qslot]
    fn note_activity(&mut self) {
        lock::note_activity(self);
    }

    /// Locks the window if it has gone unused for the auto-lock time; QML calls this
    /// every few seconds while it could happen.
    #[qslot]
    fn check_idle(&mut self) {
        lock::check_idle(self);
    }

    /// QML calls this a few times a second while a voice note plays: moves its progress
    /// and notices when it ends.
    #[qslot]
    fn voice_tick(&mut self) {
        voice::voice_tick(self);
    }

    /// Re-labels times and day headers; QML calls it every minute.
    #[qslot]
    fn refresh_times(&mut self) {
        let ops = self.chats.relabel(&*self.clock);
        self.sink.chats(ops);
        let ops = self.timeline.relabel(&*self.clock);
        self.sink.messages(ops);
        // A mute that ran out changes what the badges count, and their colour.
        self.sync_chat_count();
        self.sync_header();
        self.save_chat_state();
    }
}

#[cfg(test)]
mod tests;
