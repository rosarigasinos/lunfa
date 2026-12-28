//! A backend with no network: for tests, and for building the UI on demo data.
//!
//! - [`FakeBackend::new`]: empty, quiet. Tests start here.
//! - [`FakeBackend::demo`]: one account with believable chats; new messages arrive every
//!   few seconds, and sent messages get delivered and read ticks, a reaction, and a
//!   reply that is typed first. The UI team
//!   builds every screen against it (`--backend demo`).
//! - [`FakeBackend::demo_static`]: the same chats at fixed times, with nothing arriving.
//!   For tests that need the same output every run.
//!
//! Sofía's chat holds the demo attachments (#61): pictures of different shapes, a text
//! file and a voice note. They start not downloaded; the first load takes
//! [`DEMO_FETCH_DELAY`], so the placeholder shows, and the panorama's first fetch fails
//! (try again), so the failed state can be seen too. The square picture comes with no
//! pixel size, as a sender may send it, so the UI can size the box from the thumbnail.
//!
//! Connection drops (#63): [`FakeBackend::simulate_drop`] takes an account offline, then
//! reconnects it and delivers a short backlog while `catching_up`, then goes back to
//! `connected`. The live demo does this by itself every [`DEMO_DROP_EVERY`], so the UI
//! can show the offline and catching-up states without pulling a cable.
//!
//! Disappearing messages (#38): a chat's timer can be set, and our sends then carry it,
//! but the demo keeps no app database, so nothing is ever removed when it runs out, and
//! the contacts' replies carry no timer.

mod media;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::time::Instant;

use crate::api::{
    AccountSummary, ConnectionState, DELETE_WINDOW_MS, EDIT_WINDOW_MS, HistoryImport,
};
use crate::backend::{
    AttachmentBytes, Backend, BackendError, CatchUp, ChatResponse, ImportedChat, MessagePage,
    NewerPage, OutgoingFile, ReadReceipts, Update,
};
use crate::chat::{
    AttachmentId, AttachmentState, AttachmentSummary, AttachmentVariant, ChatId, ChatKind,
    ChatSummary, DeliveryMiss, GroupDelivery, Mention, Message, MessageExtras, MessageId,
    MessageKind, MessageStatus, Quote, Reaction, ScheduleId,
};
use crate::db::RemovedImport;
use crate::ids::AccountId;
use crate::schedule::{ScheduleState, ScheduledSend};
use crate::search::{
    SearchChat, SearchHit, SearchKind, SearchPage, SearchRequest, SearchResults, mark_words,
    opening, text_matches, title_matches, words,
};
use crate::server::Server;

/// The URL the fake hands out. It is not a real link: nothing can scan it.
pub const FAKE_LINK_URL: &str = "sgnl://linkdevice?uuid=fake&pub_key=fake";
/// The demo account.
pub const DEMO_ACCOUNT: &str = "demo-1";
/// The demo account's display name ([`AccountSummary::name`]).
pub const DEMO_ACCOUNT_NAME: &str = "Demo";
/// The second demo account, only in [`FakeBackend::demo_two_accounts`].
pub const DEMO_SECOND_ACCOUNT: &str = "demo-2";
/// The second demo account's display name.
pub const DEMO_SECOND_ACCOUNT_NAME: &str = "Club";
/// The demo chat the command examples use (300 messages, for scrolling).
pub const DEMO_EXAMPLE_CHAT: &str = "chat-ana";
/// Demo contacts with no chat yet, to start one with ([`Command::OpenDirectChat`]).
///
/// [`Command::OpenDirectChat`]: crate::Command::OpenDirectChat
pub const DEMO_NEW_CONTACTS: [&str; 2] = ["Valentina", "Tomás"];
/// The demo's message request (#208): someone we never wrote to. Its bots stay quiet
/// there, and nothing can be sent to it until it is accepted.
pub const DEMO_REQUEST_CHAT: &str = "chat-request-diego";
/// A demo message the command examples use: the first of Ana's.
pub const DEMO_EXAMPLE_MESSAGE: &str = "chat-ana-0000";
/// One of our own messages in [`DEMO_EXAMPLE_CHAT`], sent 10 minutes before the demo
/// starts: recent enough to edit.
pub const DEMO_EDITABLE_MESSAGE: &str = "chat-ana-0299";
/// Our message in the demo group that missed one member (#255), for
/// [`Command::RetrySend`](crate::Command::RetrySend).
pub const DEMO_RETRY_MESSAGE: &str = "group-asado-0003";
/// The demo group with a group call still running (#32).
pub const DEMO_CALL_CHAT: &str = "group-asado";
/// How long after the live demo starts its running group call ends.
pub const DEMO_CALL_ENDS_AFTER: Duration = Duration::from_secs(30);
/// A scheduled send the demo starts with, to Ana, a day ahead.
pub const DEMO_SCHEDULED: &str = "demo-scheduled-1";
/// A second one, two days ahead.
pub const DEMO_SCHEDULED_SECOND: &str = "demo-scheduled-2";
/// The demo chat with attachments.
pub const DEMO_ATTACHMENT_CHAT: &str = "chat-sofia";
/// A demo message with a picture: the first of Sofía's.
pub const DEMO_ATTACHMENT_MESSAGE: &str = "chat-sofia-0000";
/// The picture in [`DEMO_ATTACHMENT_MESSAGE`].
pub const DEMO_ATTACHMENT: &str = "sofia-sunset";
/// Sofía's view-once photo (#38), not opened yet.
pub const DEMO_VIEW_ONCE_MESSAGE: &str = "chat-sofia-0005";
/// How long the live demo's phone takes to scan the link code (#213).
pub const DEMO_LINK_DELAY: Duration = Duration::from_secs(4);
/// A demo message with a video: Sofía's, after her view-once photo.
pub const DEMO_VIDEO_MESSAGE: &str = "chat-sofia-0006";
/// The video in [`DEMO_VIDEO_MESSAGE`]: the UI's demo clip.
pub const DEMO_VIDEO_ATTACHMENT: &str = "sofia-video";
/// A GIF (Signal sends one as a short silent MP4): Sofía's newest message.
pub const DEMO_GIF_ATTACHMENT: &str = "sofia-gif";
/// The demo's clip: 3 s of a test pattern and a 440 Hz tone, H.264 and AAC in MP4, 320 by
/// 240 (how it was made: `lunfa-qt/src/hub/video.rs`).
/// The demo video arrives in this many pieces ([`Backend::stream_video`]).
const DEMO_STREAM_PIECES: usize = 10;
/// The wait before each piece of the demo video.
const DEMO_STREAM_STEP: Duration = Duration::from_millis(150);
const DEMO_CLIP: &[u8] = include_bytes!("../../lunfa-qt/tests/data/demo-clip.mp4");
/// How long the demo takes to "download" an attachment the first time.
pub const DEMO_FETCH_DELAY: Duration = Duration::from_millis(400);
/// How long the demo takes to load an attachment already "downloaded".
const DEMO_LOAD_DELAY: Duration = Duration::from_millis(30);
/// How long the demo takes to "upload" the files we send.
pub const DEMO_UPLOAD_DELAY: Duration = Duration::from_millis(1_500);
/// How many [`Update::UploadProgress`] steps the demo's upload pushes; a failing one stops
/// halfway.
const DEMO_UPLOAD_STEPS: u32 = 4;
/// Every this many file sends, the demo's upload fails, so the failed state shows.
pub const DEMO_UPLOAD_FAILS_EVERY: u64 = 5;
/// The demo attachment whose first fetch fails.
const DEMO_FAILS_ONCE: &str = "sofia-panorama";
/// The demo picture sent without its pixel size.
const DEMO_NO_SIZE: &str = "sofia-plaza";
/// The longest side of the demo's thumbnails.
const DEMO_THUMBNAIL_PX: u32 = 160;
/// The time the static demo's history ends at: 06/12/2026 12:00 UTC.
pub const DEMO_STATIC_NOW_MS: u64 = 1_796_558_400_000;

/// How often a new message arrives in live demo mode.
const DEMO_INCOMING_EVERY: Duration = Duration::from_secs(15);
const DELIVERED_AFTER: Duration = Duration::from_millis(700);
const READ_AFTER: Duration = Duration::from_millis(1_800);
const REPLY_AFTER: Duration = Duration::from_millis(3_000);
/// When the demo contact starts typing their reply.
const TYPING_AFTER: Duration = Duration::from_millis(2_000);
/// When the demo contact reacts to what we sent: after reading it, before replying.
const REACT_AFTER: Duration = Duration::from_millis(2_400);
/// What the chat list shows for a message deleted for everyone.
const DELETED_PREVIEW: &str = "This message was deleted";
/// The pause between the demo's history import states after a link.
const HISTORY_STEP: Duration = Duration::from_secs(1);
/// How often the live demo drops its connection and reconnects.
pub const DEMO_DROP_EVERY: Duration = Duration::from_secs(120);
/// How long a simulated drop stays `offline` before `connecting`.
pub const DROP_OFFLINE_FOR: Duration = Duration::from_secs(3);
/// How long a simulated reconnect stays `connecting` before `catching_up`.
pub const DROP_CONNECTING_FOR: Duration = Duration::from_millis(1_500);
/// The gap between backlog messages while `catching_up`.
const BACKLOG_EVERY: Duration = Duration::from_millis(300);
/// How many messages the live demo delivers as backlog, at startup and after each drop.
pub const DEMO_BACKLOG: usize = 3;
/// The live demo's startup: `connecting` for this long, then `catching_up` with the
/// backlog, then `connected`.
pub const DEMO_CONNECT_FOR: Duration = Duration::from_millis(600);
const PREVIEW_CHARS: usize = 60;
const MINUTE_MS: u64 = 60_000;

/// How a [`FakeBackend`] answers [`Backend::link_device`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum LinkBehaviour {
    /// Hand out [`FAKE_LINK_URL`], then "link" a new account at once.
    #[default]
    Succeed,
    /// Hand out [`FAKE_LINK_URL`], then wait forever, like a phone that never scans.
    Hang,
    /// Like `Hang`, but a cancel finds the phone had linked the account just then.
    LinkedAsCancelled,
}

#[derive(Debug, Clone)]
struct FakeChat {
    account: AccountId,
    summary: ChatSummary,
    messages: Vec<Message>,
    /// Who writes in this chat (for live messages and replies).
    people: Vec<&'static str>,
}

/// Something scheduled to happen in the demo.
#[derive(Debug, Clone)]
enum Pending {
    /// Ready to hand out as is.
    Ready(Box<Update>),
    /// A demo history import's chats arrive.
    Imported { chats: Vec<FakeChat> },
    /// A message arrives from someone.
    Incoming {
        chat: ChatId,
        sender: &'static str,
        text: String,
    },
    /// A message queued while we were offline arrives during catch-up.
    Backlog {
        chat: ChatId,
        sender: &'static str,
        text: String,
        sent_at_ms: u64,
    },
    /// The running group call in a chat ends (#32).
    CallEnds { chat: ChatId },
    /// A step of a demo backup import, unless it was cancelled.
    BackupStep {
        account: AccountId,
        progress: HistoryImport,
    },
    /// A step of a demo backup being made (#45).
    BackupMade {
        account: AccountId,
        progress: crate::backup::BackupCreation,
    },
    /// An account's connection moves on.
    Connection {
        account: AccountId,
        state: ConnectionState,
    },
    /// The live demo drops its connection.
    Drop { account: AccountId },
    /// Someone reacts to a message.
    Reaction {
        chat: ChatId,
        message: MessageId,
        sender: &'static str,
        emoji: &'static str,
    },
    /// One of our messages moves on.
    Status {
        chat: ChatId,
        message: MessageId,
        status: MessageStatus,
    },
}

/// An in-memory [`Backend`]. It never talks to Signal, and its [`name`](Backend::name)
/// says so, so the UI never presents it as a real connection.
#[derive(Debug, Clone, Default)]
pub struct FakeBackend {
    accounts: RefCell<Vec<AccountSummary>>,
    chats: RefCell<Vec<FakeChat>>,
    fail_with: Option<String>,
    link: LinkBehaviour,
    /// Live demo mode: messages arrive on their own and sends get ticks and replies.
    live: bool,
    /// Scheduled happenings, earliest first.
    queue: RefCell<VecDeque<(Instant, Pending)>>,
    /// Counter for new message ids and for picking live messages.
    counter: Cell<u64>,
    /// For the static demo: the fixed "now".
    fixed_now_ms: Option<u64>,
    /// Accounts whose connection is not `connected`; every other account is.
    connection: RefCell<BTreeMap<AccountId, ConnectionState>>,
    /// How it catches up at startup ([`Backend::catch_up`]).
    catch_up: CatchUpScript,
    /// Whether the demo's startup connection has been scheduled.
    catch_up_started: Cell<bool>,
    /// Whether the next startup connection fails (the demo's failed connection).
    connect_fails: Cell<bool>,
    /// The demo's production-link switch, in memory, so the UI can show it.
    production_link: Cell<bool>,
    /// The bytes of files we sent, by attachment id, so they load like received ones.
    sent_files: RefCell<BTreeMap<AttachmentId, AttachmentBytes>>,
    /// How many file sends there were, to fail every [`DEMO_UPLOAD_FAILS_EVERY`]th.
    uploads: Cell<u64>,
    /// Accounts whose demo backup import is running.
    backups: RefCell<std::collections::BTreeSet<AccountId>>,
    /// Accounts whose demo backup is being made.
    making_backups: RefCell<std::collections::BTreeSet<AccountId>>,
    /// The demo account's starting scheduled sends, in place of the demo's two
    /// ([`FakeBackend::with_scheduled`]).
    scheduled: Option<Vec<ScheduledSend>>,
    /// The demo's Signal read-receipt setting is off ([`FakeBackend::with_read_receipts_off`]):
    /// only people on the list (#85) send read ticks.
    receipts_off: bool,
    /// Each account's read-receipt list (#85).
    receipt_people: RefCell<BTreeMap<AccountId, std::collections::BTreeSet<ChatId>>>,
    /// Telegram imports (#81): each batch's messages, and the chats it made.
    imported: RefCell<Vec<FakeImport>>,
    /// Safety numbers: the identity key of the person in each direct chat that has one
    /// ([`FakeBackend::change_safety_number`]); everyone else keeps their first key.
    identities: RefCell<BTreeMap<(AccountId, ChatId), crate::safety::IdentityRecord>>,
}

/// What one demo Telegram import added (#81).
#[derive(Debug, Clone)]
struct FakeImport {
    account: AccountId,
    batch: String,
    messages: Vec<MessageId>,
    made: Vec<ChatId>,
}

/// How a [`FakeBackend`] catches up at startup.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum CatchUpScript {
    /// Follows its accounts' connections, which start `connected`: drained at once
    /// unless something drops them.
    #[default]
    FollowConnection,
    /// The live demo: connects when the core first asks, then follows the connection.
    Demo,
    /// Connects, then never finishes draining.
    NeverDrains,
}

impl FakeBackend {
    /// A fake with no accounts.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A fake that lists these accounts, each with no chats.
    #[must_use]
    pub fn with_accounts(accounts: Vec<AccountSummary>) -> Self {
        Self {
            accounts: RefCell::new(accounts),
            ..Self::default()
        }
    }

    /// A fake whose every backend call fails with this message.
    #[must_use]
    pub fn failing(message: impl Into<String>) -> Self {
        Self {
            fail_with: Some(message.into()),
            ..Self::default()
        }
    }

    /// A fake whose links never complete: the phone never scans.
    #[must_use]
    pub fn hanging_link() -> Self {
        Self {
            link: LinkBehaviour::Hang,
            ..Self::default()
        }
    }

    /// A fake whose links never finish on their own, and whose cancel comes too late:
    /// the phone had just linked the account, so it is kept.
    #[must_use]
    pub fn linked_as_cancelled() -> Self {
        Self {
            link: LinkBehaviour::LinkedAsCancelled,
            ..Self::default()
        }
    }

    /// The live demo: believable chats ending now, new messages every few seconds, and
    /// ticks and replies after you send.
    #[must_use]
    ///
    /// When the core first asks how far it has caught up (startup), it goes back to
    /// `connecting` for [`DEMO_CONNECT_FOR`], then catches up with [`DEMO_BACKLOG`]
    /// messages, then is `connected` (startup reaches `ready`). Used without a core, it
    /// is simply connected.
    pub fn demo() -> Self {
        let now = wall_clock_ms();
        let fake = Self {
            live: true,
            catch_up: CatchUpScript::Demo,
            ..Self::seeded(now)
        };
        let account = AccountId::new_unchecked(DEMO_ACCOUNT);
        fake.schedule_next_incoming();
        fake.schedule(DEMO_DROP_EVERY, Pending::Drop { account });
        fake.schedule(
            DEMO_CALL_ENDS_AFTER,
            Pending::CallEnds {
                chat: ChatId::new_unchecked(DEMO_CALL_CHAT),
            },
        );
        fake
    }

    /// The live demo, whose first connection fails, so that startup stops at `connect`
    /// with a reason. Retry (`retry_startup`) then goes on as in [`FakeBackend::demo`].
    #[must_use]
    pub fn demo_connect_fails_once() -> Self {
        let fake = Self::demo();
        fake.connect_fails.set(true);
        fake
    }

    /// A fake that connects, then never finishes draining its queue: startup must stay at
    /// `drain_queue`, neither hang nor report ready.
    #[must_use]
    pub fn never_drains() -> Self {
        Self {
            catch_up: CatchUpScript::NeverDrains,
            ..Self::default()
        }
    }

    /// The demo's startup connection: `catching_up` after [`DEMO_CONNECT_FOR`], the
    /// backlog, then `connected`.
    fn start_demo_connection(&self) {
        let account = AccountId::new_unchecked(DEMO_ACCOUNT);
        // At once, so the core sees `connecting` before the update is pushed.
        self.connection
            .borrow_mut()
            .insert(account.clone(), ConnectionState::Connecting);
        self.schedule(
            Duration::ZERO,
            Pending::Connection {
                account: account.clone(),
                state: ConnectionState::Connecting,
            },
        );
        self.schedule_catch_up(&account, DEMO_CONNECT_FOR, DEMO_BACKLOG);
    }

    /// How far every account has caught up: the least caught-up one counts.
    fn catch_up_stage(&self) -> CatchUp {
        let connection = self.connection.borrow();
        let stage = |state: &ConnectionState| match state {
            ConnectionState::Offline | ConnectionState::Connecting => CatchUp::Connecting,
            ConnectionState::CatchingUp => CatchUp::Draining,
            ConnectionState::Connected | ConnectionState::Unlinked => CatchUp::Drained,
        };
        if connection.values().any(|s| stage(s) == CatchUp::Connecting) {
            CatchUp::Connecting
        } else if connection.values().any(|s| stage(s) == CatchUp::Draining) {
            CatchUp::Draining
        } else {
            CatchUp::Drained
        }
    }

    /// Simulates a network drop on `account`: pushes `offline` now, `connecting` after
    /// [`DROP_OFFLINE_FOR`], `catching_up` after [`DROP_CONNECTING_FOR`] more, then
    /// `backlog` messages that "arrived while away", then `connected`. Messages that would
    /// arrive live while the account is not connected wait for the next round.
    pub fn simulate_drop(&self, account: &AccountId, backlog: usize) {
        let state = |state| Pending::Connection {
            account: account.clone(),
            state,
        };
        self.schedule(Duration::ZERO, state(ConnectionState::Offline));
        self.schedule(DROP_OFFLINE_FOR, state(ConnectionState::Connecting));
        self.schedule_catch_up(account, DROP_OFFLINE_FOR + DROP_CONNECTING_FOR, backlog);
    }

    /// Schedules `account`'s `catching_up` after `at`, then `backlog` messages that
    /// "arrived while away", then `connected`.
    fn schedule_catch_up(&self, account: &AccountId, mut at: Duration, backlog: usize) {
        let state = |state| Pending::Connection {
            account: account.clone(),
            state,
        };
        self.schedule(at, state(ConnectionState::CatchingUp));
        let chats = self.chats.borrow();
        let candidates: Vec<&FakeChat> = chats
            .iter()
            // The request chat stays as it is, so the demo's other chats keep their
            // backlog (#208).
            .filter(|c| &c.account == account && !c.people.is_empty() && !c.summary.request)
            .collect();
        let mut backlog_items = Vec::new();
        let away_since = self.now_ms();
        for i in 0..backlog {
            let n = self.next_counter();
            let (Some(chat), Some(text)) = (pick(&candidates, n), pick(LIVE_LINES, n)) else {
                break;
            };
            let Some(sender) = pick(&chat.people, n / 3) else {
                continue;
            };
            backlog_items.push(Pending::Backlog {
                chat: chat.summary.id.clone(),
                sender,
                text: (*text).to_owned(),
                // Sent while we were offline, oldest first.
                sent_at_ms: away_since + u64::try_from(i).unwrap_or(0) * 500,
            });
        }
        drop(chats);
        for item in backlog_items {
            at += BACKLOG_EVERY;
            self.schedule(at, item);
        }
        at += BACKLOG_EVERY;
        self.schedule(at, state(ConnectionState::Connected));
    }

    fn connection_of(&self, account: &AccountId) -> ConnectionState {
        self.connection
            .borrow()
            .get(account)
            .copied()
            .unwrap_or(ConnectionState::Connected)
    }

    /// This backend, with `sends` as the demo account's scheduled sends instead of the
    /// demo's two (for tests: they may be due already, or soon).
    #[must_use]
    pub fn with_scheduled(mut self, sends: Vec<ScheduledSend>) -> Self {
        self.scheduled = Some(sends);
        self
    }

    /// This backend, with the demo's Signal read-receipt setting off: read ticks come
    /// only from people on the read-receipt list (#85).
    #[must_use]
    pub fn with_read_receipts_off(mut self) -> Self {
        self.receipts_off = true;
        self
    }

    /// The demo chats at fixed times ([`DEMO_STATIC_NOW_MS`]), with nothing arriving and
    /// no ticks or replies: the same output every run.
    #[must_use]
    pub fn demo_static() -> Self {
        Self {
            fixed_now_ms: Some(DEMO_STATIC_NOW_MS),
            ..Self::seeded(DEMO_STATIC_NOW_MS)
        }
    }

    /// The live demo where Ana, verified, has a new safety number from the start
    /// ([`FakeBackend::change_safety_number`]): her chat and the group show the notice,
    /// and sends there are held until accepted.
    #[must_use]
    pub fn demo_changed_safety_number() -> Self {
        let fake = Self::demo();
        let ana = ChatId::new_unchecked(DEMO_EXAMPLE_CHAT);
        if let Err(err) =
            fake.change_safety_number(&AccountId::new_unchecked(DEMO_ACCOUNT), &ana, true)
        {
            tracing::warn!(error = %err, "the demo could not change a safety number");
        }
        fake
    }

    /// The live demo with a second account ([`DEMO_SECOND_ACCOUNT`]) that has chats of
    /// its own, for the account switcher. Opt-in: the plain demo keeps one account.
    #[must_use]
    pub fn demo_two_accounts() -> Self {
        Self::demo().with_second_demo_account(wall_clock_ms())
    }

    /// [`FakeBackend::demo_two_accounts`] with the second account unlinked (#50): its
    /// chats read, its sends refused, `unlinked` pushed at start.
    #[must_use]
    pub fn demo_unlinked() -> Self {
        Self::demo_two_accounts().with_second_account_unlinked()
    }

    /// [`FakeBackend::demo_static_two_accounts`] with the second account unlinked.
    #[must_use]
    pub fn demo_static_unlinked() -> Self {
        Self::demo_static_two_accounts().with_second_account_unlinked()
    }

    fn with_second_account_unlinked(self) -> Self {
        let account = AccountId::new_unchecked(DEMO_SECOND_ACCOUNT);
        self.connection
            .borrow_mut()
            .insert(account.clone(), ConnectionState::Unlinked);
        self.schedule(
            Duration::ZERO,
            Pending::Connection {
                account,
                state: ConnectionState::Unlinked,
            },
        );
        self
    }

    /// [`FakeBackend::demo_static`] with the second account.
    #[must_use]
    pub fn demo_static_two_accounts() -> Self {
        Self::demo_static().with_second_demo_account(DEMO_STATIC_NOW_MS)
    }

    fn with_second_demo_account(self, now_ms: u64) -> Self {
        let account = AccountId::new_unchecked(DEMO_SECOND_ACCOUNT);
        self.chats
            .borrow_mut()
            .extend(second_account_chats(&account, now_ms));
        self.accounts.borrow_mut().push(AccountSummary {
            id: account,
            name: Some(DEMO_SECOND_ACCOUNT_NAME.to_owned()),
            problem: None,
        });
        self
    }

    fn seeded(now_ms: u64) -> Self {
        let account = AccountId::new_unchecked(DEMO_ACCOUNT);
        let chats = demo_chats(&account, now_ms);
        Self {
            accounts: RefCell::new(vec![AccountSummary {
                id: account,
                name: Some(DEMO_ACCOUNT_NAME.to_owned()),
                problem: None,
            }]),
            chats: RefCell::new(chats),
            ..Self::default()
        }
    }

    /// A new account in the next slot, as a link makes.
    fn add_linked_account(&self) -> Result<AccountSummary, BackendError> {
        let mut accounts = self.accounts.borrow_mut();
        let slot = format!("fake-{}", accounts.len().saturating_add(1));
        let id = AccountId::try_from(slot)
            .map_err(|_| BackendError::new("the fake ran out of account slots"))?;
        let name = Some(format!("Fake account {}", accounts.len().saturating_add(1)));
        let account = AccountSummary {
            id,
            name,
            problem: None,
        };
        accounts.push(account.clone());
        Ok(account)
    }

    fn check(&self) -> Result<(), BackendError> {
        match &self.fail_with {
            Some(message) => Err(BackendError::new(message.clone())),
            None => Ok(()),
        }
    }

    fn check_account(&self, account: &AccountId) -> Result<(), BackendError> {
        self.check()?;
        if self.accounts.borrow().iter().any(|a| &a.id == account) {
            Ok(())
        } else {
            Err(BackendError::not_found(format!("no account {account}")))
        }
    }

    /// The person in direct chat `chat`'s key record: the one
    /// [`FakeBackend::change_safety_number`] made, or their first key.
    fn identity(
        &self,
        account: &AccountId,
        chat: &ChatId,
    ) -> Result<crate::safety::IdentityRecord, BackendError> {
        self.check_account(account)?;
        let key = (account.clone(), chat.clone());
        if let Some(record) = self.identities.borrow().get(&key) {
            return Ok(record.clone());
        }
        let chats = self.chats.borrow();
        let direct = chats
            .iter()
            .find(|c| &c.account == account && &c.summary.id == chat)
            .ok_or_else(|| BackendError::not_found(format!("no chat {chat}")))?;
        if direct.summary.kind != ChatKind::Direct {
            return Err(BackendError::not_allowed(
                "safety numbers are with people, not groups or Note to Self",
            ));
        }
        let first = format!("{chat}-key-0");
        Ok(crate::safety::IdentityRecord::observe(None, first.as_bytes(), 0, None).0)
    }

    /// Test hook: the person in direct chat `chat` has a new identity key from now on, as
    /// after a reinstall; with `verified`, we had verified them before. Their chat, and
    /// every group they write in, gets the notice, pushed as
    /// [`Update::MessageAdded`]. Sends to them are then held as Signal's are
    /// ([`crate::safety`]).
    ///
    /// # Errors
    ///
    /// As [`crate::Backend::safety_number`].
    pub fn change_safety_number(
        &self,
        account: &AccountId,
        chat: &ChatId,
        verified: bool,
    ) -> Result<(), BackendError> {
        use crate::safety::{IdentityRecord, Verified};
        let mut old = self.identity(account, chat)?;
        if verified {
            old.verified = Verified::Verified;
        }
        let now = self.now_ms();
        let key = format!("{chat}-key-{}", self.next_counter());
        let (new, _) = IdentityRecord::observe(Some(&old), key.as_bytes(), now, None);
        self.identities
            .borrow_mut()
            .insert((account.clone(), chat.clone()), new);
        let mut chats = self.chats.borrow_mut();
        let name = chats
            .iter()
            .find(|c| &c.account == account && &c.summary.id == chat)
            .map(|c| c.summary.title.clone())
            .unwrap_or_default();
        for c in chats.iter_mut().filter(|c| {
            &c.account == account
                && (&c.summary.id == chat
                    || (c.summary.kind == ChatKind::Group && c.people.contains(&name.as_str())))
        }) {
            let message = Message {
                id: MessageId::new_unchecked(&format!(
                    "{}-safety-{}",
                    c.summary.id,
                    self.next_counter()
                )),
                chat: c.summary.id.clone(),
                from_me: false,
                sender_name: Some(name.clone()),
                text: crate::safety::change_text(&name),
                sent_at_ms: now,
                status: None,
                attachments: Vec::new(),
                extras: MessageExtras {
                    kind: MessageKind::SafetyNumberChange,
                    ..MessageExtras::default()
                },
            };
            c.messages.push(message.clone());
            self.schedule(
                Duration::ZERO,
                Pending::Ready(Box::new(Update::MessageAdded {
                    account: account.clone(),
                    message,
                })),
            );
        }
        Ok(())
    }

    /// Who in `chat` has a held safety number
    /// ([`crate::safety::IdentityRecord::sending`]): the person of a direct chat, or
    /// group members.
    fn held_in(&self, account: &AccountId, chat: &ChatId) -> Vec<crate::safety::HeldPerson> {
        let now = self.now_ms();
        let chats = self.chats.borrow();
        let Some(target) = chats
            .iter()
            .find(|c| &c.account == account && &c.summary.id == chat)
        else {
            return Vec::new();
        };
        let mut held = Vec::new();
        for ((owner, person), record) in self.identities.borrow().iter() {
            if owner != account || record.sending(now).is_ok() {
                continue;
            }
            let Some(name) = chats
                .iter()
                .find(|c| &c.account == account && &c.summary.id == person)
                .map(|c| c.summary.title.clone())
            else {
                continue;
            };
            if person == chat
                || (target.summary.kind == ChatKind::Group
                    && target.people.contains(&name.as_str()))
            {
                held.push(crate::safety::HeldPerson {
                    name,
                    chat: person.clone(),
                });
            }
        }
        held
    }

    /// Refuses a send to `chat` while someone in it is held ([`FakeBackend::held_in`]).
    fn check_trust(&self, account: &AccountId, chat: &ChatId) -> Result<(), BackendError> {
        let held: Vec<String> = self
            .held_in(account, chat)
            .into_iter()
            .map(|p| p.name)
            .collect();
        if held.is_empty() {
            Ok(())
        } else {
            Err(BackendError::untrusted_identity(crate::safety::held_text(
                &held,
            )))
        }
    }

    fn now_ms(&self) -> u64 {
        self.fixed_now_ms.unwrap_or_else(wall_clock_ms)
    }

    fn next_counter(&self) -> u64 {
        let n = self.counter.get().wrapping_add(1);
        self.counter.set(n);
        n
    }

    fn new_message_id(&self) -> MessageId {
        MessageId::new_unchecked(&format!("m-{}", self.next_counter()))
    }

    fn schedule(&self, after: Duration, pending: Pending) {
        let at = Instant::now() + after;
        let mut queue = self.queue.borrow_mut();
        let index = queue
            .iter()
            .position(|(t, _)| *t > at)
            .unwrap_or(queue.len());
        queue.insert(index, (at, pending));
    }

    /// Picks a chat with people in it and schedules a message from one of them.
    /// The demo's history import after a link: every state the UI must draw, a second
    /// apart. The numbers are for show; the new account has no chats.
    fn schedule_history_import(&self, account: &AccountId) {
        const MB: u64 = 1024 * 1024;
        // What the "phone" sends: the second demo account's chats, under ids of this
        // account's own, so the numbers the banner shows are the chats that appear.
        let imported = imported_chats(account, self.now_ms());
        let chats = u64::try_from(imported.len()).unwrap_or(u64::MAX);
        let messages = imported.iter().map(|c| c.messages.len()).sum::<usize>();
        let messages = u64::try_from(messages).unwrap_or(u64::MAX);
        let total = Some(3 * MB);
        let steps = [
            HistoryImport::WaitingForPhone,
            HistoryImport::Downloading {
                received_bytes: 0,
                total_bytes: total,
            },
            HistoryImport::Downloading {
                received_bytes: 3 * MB / 2,
                total_bytes: total,
            },
            HistoryImport::Downloading {
                received_bytes: 3 * MB,
                total_bytes: total,
            },
            HistoryImport::Importing { messages: 0 },
            HistoryImport::Importing {
                messages: messages / 2,
            },
            HistoryImport::Done {
                chats,
                messages,
                skipped: 0,
            },
        ];
        let last = steps.len().saturating_sub(1);
        let step = |n: usize| HISTORY_STEP * u32::try_from(n).unwrap_or(u32::MAX);
        // The chats land just before Done, as a real import's do.
        self.schedule(step(last), Pending::Imported { chats: imported });
        for (n, progress) in steps.into_iter().enumerate() {
            self.schedule(
                step(n),
                Pending::Ready(Box::new(Update::HistoryImport {
                    account: account.clone(),
                    progress,
                })),
            );
        }
    }

    fn schedule_next_incoming(&self) {
        let n = self.next_counter();
        let chats = self.chats.borrow();
        let candidates: Vec<&FakeChat> = chats
            .iter()
            .filter(|c| !c.people.is_empty() && !c.summary.request && !c.summary.blocked)
            .collect();
        let Some(chat) = pick(&candidates, n) else {
            return;
        };
        let Some(sender) = pick(&chat.people, n / 3) else {
            return;
        };
        let text = pick(LIVE_LINES, n).copied().unwrap_or("hola").to_owned();
        let pending = Pending::Incoming {
            chat: chat.summary.id.clone(),
            sender,
            text,
        };
        drop(chats);
        self.schedule(DEMO_INCOMING_EVERY, pending);
    }

    /// Ends the running group call in `chat`, as the calling server would say (#32).
    fn end_call(&self, chat: &ChatId) -> Option<Update> {
        let now = self.now_ms();
        let mut chats = self.chats.borrow_mut();
        let c = chats.iter_mut().find(|c| &c.summary.id == chat)?;
        let m = c
            .messages
            .iter_mut()
            .find(|m| m.extras.kind == MessageKind::Call && m.extras.call_active)?;
        m.extras.call_active = false;
        m.extras.call_ended_at_ms = Some(now);
        m.text = crate::chat::group_call_ended_text(m.sent_at_ms, now);
        Some(Update::MessageUpdated {
            account: c.account.clone(),
            message: m.clone(),
        })
    }

    /// The attachment as it is now, if the chat, message and attachment exist.
    /// Whether the message is view-once media (#38).
    fn is_view_once(&self, account: &AccountId, chat: &ChatId, message: &MessageId) -> bool {
        self.chats.borrow().iter().any(|c| {
            &c.account == account
                && &c.summary.id == chat
                && c.messages
                    .iter()
                    .any(|m| &m.id == message && m.extras.view_once)
        })
    }

    fn attachment(
        &self,
        account: &AccountId,
        chat: &ChatId,
        message: &MessageId,
        attachment: &AttachmentId,
    ) -> Result<AttachmentSummary, BackendError> {
        let chats = self.chats.borrow();
        let c = chats
            .iter()
            .find(|c| &c.account == account && &c.summary.id == chat)
            .ok_or_else(|| BackendError::not_found(format!("no chat {chat}")))?;
        let m = c
            .messages
            .iter()
            .find(|m| &m.id == message)
            .ok_or_else(|| BackendError::not_found(format!("no message {message} in {chat}")))?;
        m.attachments
            .iter()
            .find(|a| &a.id == attachment)
            .cloned()
            .ok_or_else(|| {
                BackendError::not_found(format!("no attachment {attachment} in {message}"))
            })
    }

    /// Sets an attachment's state and queues the message's update.
    fn set_attachment_state(
        &self,
        account: &AccountId,
        chat: &ChatId,
        message: &MessageId,
        attachment: &AttachmentId,
        state: AttachmentState,
    ) {
        let mut chats = self.chats.borrow_mut();
        let Some(m) = chats
            .iter_mut()
            .find(|c| &c.account == account && &c.summary.id == chat)
            .and_then(|c| c.messages.iter_mut().find(|m| &m.id == message))
        else {
            return;
        };
        let Some(a) = m.attachments.iter_mut().find(|a| &a.id == attachment) else {
            return;
        };
        a.state = state;
        let updated = m.clone();
        drop(chats);
        self.schedule(
            Duration::ZERO,
            Pending::Ready(Box::new(Update::MessageUpdated {
                account: account.clone(),
                message: updated,
            })),
        );
    }

    /// Makes a scheduled happening real and returns the updates it causes.
    fn fire(&self, pending: Pending) -> Vec<Update> {
        match pending {
            Pending::Ready(update) => vec![*update],
            Pending::CallEnds { chat } => self.end_call(&chat).into_iter().collect(),
            Pending::BackupStep { account, progress } => {
                let mut running = self.backups.borrow_mut();
                if !running.contains(&account) {
                    return Vec::new();
                }
                if matches!(
                    progress,
                    HistoryImport::Done { .. } | HistoryImport::Failed { .. }
                ) {
                    running.remove(&account);
                }
                vec![Update::BackupImport { account, progress }]
            }
            Pending::BackupMade { account, progress } => {
                if matches!(
                    progress,
                    crate::backup::BackupCreation::Done { .. }
                        | crate::backup::BackupCreation::Failed { .. }
                ) {
                    self.making_backups.borrow_mut().remove(&account);
                }
                vec![Update::BackupCreate { account, progress }]
            }
            Pending::Imported { chats } => {
                let updates = chats
                    .iter()
                    .map(|c| Update::ChatUpdated {
                        account: c.account.clone(),
                        chat: c.summary.clone(),
                    })
                    .collect();
                self.chats.borrow_mut().extend(chats);
                updates
            }
            Pending::Incoming { chat, sender, text } => {
                let connected = self
                    .chats
                    .borrow()
                    .iter()
                    .find(|c| c.summary.id == chat)
                    .is_some_and(|c| self.connection_of(&c.account) == ConnectionState::Connected);
                // Nothing arrives live while the connection is down.
                let updates = if connected {
                    self.arrive(&chat, sender, text, self.now_ms())
                } else {
                    Vec::new()
                };
                if self.live {
                    self.schedule_next_incoming();
                }
                updates
            }
            Pending::Backlog {
                chat,
                sender,
                text,
                sent_at_ms,
            } => self.arrive(&chat, sender, text, sent_at_ms),
            Pending::Connection { account, state } => {
                let mut connection = self.connection.borrow_mut();
                if state == ConnectionState::Connected {
                    connection.remove(&account);
                } else {
                    connection.insert(account.clone(), state);
                }
                drop(connection);
                if self.live && state == ConnectionState::Connected {
                    self.schedule(
                        DEMO_DROP_EVERY,
                        Pending::Drop {
                            account: account.clone(),
                        },
                    );
                }
                vec![Update::ConnectionState { account, state }]
            }
            Pending::Drop { account } => {
                self.simulate_drop(&account, DEMO_BACKLOG);
                Vec::new()
            }
            Pending::Reaction {
                chat,
                message,
                sender,
                emoji,
            } => {
                let now = self.now_ms();
                let mut chats = self.chats.borrow_mut();
                let Some(c) = chats.iter_mut().find(|c| c.summary.id == chat) else {
                    return Vec::new();
                };
                let account = c.account.clone();
                let Some(m) = c.messages.iter_mut().find(|m| m.id == message) else {
                    return Vec::new();
                };
                if m.extras.deleted {
                    return Vec::new();
                }
                set_reaction(
                    &mut m.extras.reactions,
                    Some(sender),
                    Reaction {
                        emoji: emoji.to_owned(),
                        from_me: false,
                        sender_name: Some(sender.to_owned()),
                        sent_at_ms: now,
                    },
                );
                vec![Update::MessageUpdated {
                    account,
                    message: m.clone(),
                }]
            }
            Pending::Status {
                chat,
                message,
                status,
            } => {
                let mut chats = self.chats.borrow_mut();
                let Some(c) = chats.iter_mut().find(|c| c.summary.id == chat) else {
                    return Vec::new();
                };
                let account = c.account.clone();
                // As in Signal: with read receipts off, only the list's read ticks show.
                if status == MessageStatus::Read
                    && self.receipts_off
                    && !self
                        .receipt_people
                        .borrow()
                        .get(&account)
                        .is_some_and(|people| people.contains(&chat))
                {
                    return Vec::new();
                }
                let Some(m) = c.messages.iter_mut().find(|m| m.id == message) else {
                    return Vec::new();
                };
                m.status = Some(status);
                vec![Update::MessageUpdated {
                    account,
                    message: m.clone(),
                }]
            }
        }
    }
}

impl FakeBackend {
    /// Sends `text` to `chat`, quoting `quote`: [`Backend::send_text`] and
    /// [`Backend::send_reply`].
    /// Edits our message to `text` with `mentions` (none for a plain edit), and pushes
    /// the edited row as it now is.
    fn edit(
        &self,
        account: &AccountId,
        chat: &ChatId,
        message: &MessageId,
        text: &str,
        mentions: Vec<Mention>,
    ) -> Result<Message, BackendError> {
        self.check_account(account)?;
        let now = self.now_ms();
        let mut chats = self.chats.borrow_mut();
        let c = chats
            .iter_mut()
            .find(|c| &c.account == account && &c.summary.id == chat)
            .ok_or_else(|| BackendError::not_found(format!("no chat {chat}")))?;
        let last = c.messages.len().checked_sub(1);
        let (index, m) = c
            .messages
            .iter_mut()
            .enumerate()
            .find(|(_, m)| &m.id == message)
            .ok_or_else(|| BackendError::not_found(format!("no message {message} in {chat}")))?;
        if !m.from_me {
            return Err(BackendError::not_allowed(
                "only our own messages can be edited",
            ));
        }
        if matches!(
            m.status,
            Some(MessageStatus::Sending | MessageStatus::Failed)
        ) {
            return Err(BackendError::not_allowed(
                "a message that wasn't sent can't be edited",
            ));
        }
        if now.saturating_sub(m.sent_at_ms) > EDIT_WINDOW_MS {
            return Err(BackendError::not_allowed(
                "Signal allows edits only within 24 hours of sending",
            ));
        }
        text.clone_into(&mut m.text);
        m.extras.edited_at_ms = Some(now);
        // An edit replaces the mentions: ones it keeps come again (`edit_with_mentions`).
        m.extras.mentions = mentions;
        let edited = m.clone();
        if Some(index) == last {
            touch(&mut c.summary, &edited);
            self.schedule(
                Duration::ZERO,
                Pending::Ready(Box::new(Update::ChatUpdated {
                    account: account.clone(),
                    chat: c.summary.clone(),
                })),
            );
        }
        drop(chats);
        self.schedule(
            Duration::ZERO,
            Pending::Ready(Box::new(Update::MessageUpdated {
                account: account.clone(),
                message: edited.clone(),
            })),
        );
        Ok(edited)
    }

    fn send(
        &self,
        account: &AccountId,
        chat: &ChatId,
        text: &str,
        quote: Option<Quote>,
    ) -> Result<Message, BackendError> {
        self.send_with(account, chat, text, quote, Vec::new())
    }

    /// Sends `text` and `files` to `chat`, quoting `quote`. With files, the message stays
    /// `sending` for [`DEMO_UPLOAD_DELAY`], pushing its upload progress in
    /// [`DEMO_UPLOAD_STEPS`], then is `sent`, or `failed` every
    /// [`DEMO_UPLOAD_FAILS_EVERY`]th time (its progress stops halfway).
    fn send_with(
        &self,
        account: &AccountId,
        chat: &ChatId,
        text: &str,
        quote: Option<Quote>,
        files: Vec<OutgoingFile>,
    ) -> Result<Message, BackendError> {
        self.check_account(account)?;
        self.check_trust(account, chat)?;
        let id = self.new_message_id();
        let uploading = !files.is_empty();
        let mut attachments = Vec::with_capacity(files.len());
        for (n, file) in files.into_iter().enumerate() {
            let attachment = AttachmentId::try_from(format!("{id}-{n}"))
                .map_err(|_| BackendError::new("could not build an attachment id (a bug)"))?;
            let summary = AttachmentSummary {
                id: attachment.clone(),
                size_bytes: u64::try_from(file.data.len()).unwrap_or(u64::MAX),
                width: picture_size(&file.data).map(|(w, _)| w),
                height: picture_size(&file.data).map(|(_, h)| h),
                blurhash: None,
                // As Signal: never for pictures, videos or voice notes.
                file_name: (!file.voice_note
                    && !file.content_type.starts_with("image/")
                    && !file.content_type.starts_with("video/"))
                .then_some(file.file_name),
                voice_note: file.voice_note,
                gif: false,
                state: AttachmentState::Ready,
                content_type: file.content_type.clone(),
            };
            self.sent_files.borrow_mut().insert(
                attachment,
                AttachmentBytes {
                    content_type: file.content_type,
                    data: file.data,
                },
            );
            attachments.push(summary);
        }
        let message = Message {
            id,
            chat: chat.clone(),
            from_me: true,
            sender_name: None,
            text: text.to_owned(),
            sent_at_ms: self.now_ms(),
            status: Some(if uploading {
                MessageStatus::Sending
            } else {
                MessageStatus::Sent
            }),
            attachments,
            extras: MessageExtras {
                quote,
                ..MessageExtras::default()
            },
        };
        let mut chats = self.chats.borrow_mut();
        let c = chats
            .iter_mut()
            .find(|c| &c.account == account && &c.summary.id == chat)
            .ok_or_else(|| BackendError::not_found(format!("no chat {chat}")))?;
        // The chat's timer, as Signal gives every message (#38). Ours run from sending.
        let mut message = message;
        if let Some(timer) = c.summary.expire_timer_s {
            message.extras.expire_timer_s = Some(timer);
            message.extras.expires_at_ms =
                Some(message.sent_at_ms.saturating_add(u64::from(timer) * 1000));
        }
        c.messages.push(message.clone());
        touch(&mut c.summary, &message);
        let row = c.summary.clone();
        let replier = c.people.first().copied();
        let kind = c.summary.kind;
        drop(chats);

        self.schedule(
            Duration::ZERO,
            Pending::Ready(Box::new(Update::ChatUpdated {
                account: account.clone(),
                chat: row,
            })),
        );
        if uploading {
            self.uploads.set(self.uploads.get().wrapping_add(1));
            let fails = self.uploads.get().is_multiple_of(DEMO_UPLOAD_FAILS_EVERY);
            let total_bytes = message
                .attachments
                .iter()
                .map(|a| a.size_bytes)
                .fold(0u64, u64::saturating_add);
            let steps = if fails {
                DEMO_UPLOAD_STEPS / 2
            } else {
                DEMO_UPLOAD_STEPS
            };
            for step in 1..=steps {
                // The last step lands just before the upload ends, the status at its end.
                let sent_bytes = total_bytes / u64::from(DEMO_UPLOAD_STEPS) * u64::from(step);
                self.schedule(
                    DEMO_UPLOAD_DELAY * step / (DEMO_UPLOAD_STEPS + 1),
                    Pending::Ready(Box::new(Update::UploadProgress {
                        account: account.clone(),
                        chat: chat.clone(),
                        message: message.id.clone(),
                        sent_bytes: if step == DEMO_UPLOAD_STEPS {
                            total_bytes
                        } else {
                            sent_bytes
                        },
                        total_bytes,
                    })),
                );
            }
            self.schedule(
                DEMO_UPLOAD_DELAY,
                Pending::Status {
                    chat: chat.clone(),
                    message: message.id.clone(),
                    status: if fails {
                        MessageStatus::Failed
                    } else {
                        MessageStatus::Sent
                    },
                },
            );
            if fails {
                return Ok(message);
            }
        }
        // Ticks and the reply come after the upload.
        let upload = if uploading {
            DEMO_UPLOAD_DELAY
        } else {
            Duration::ZERO
        };
        if self.live && kind != ChatKind::NoteToSelf {
            for (after, status) in [
                (DELIVERED_AFTER, MessageStatus::Delivered),
                (READ_AFTER, MessageStatus::Read),
            ] {
                self.schedule(
                    upload + after,
                    Pending::Status {
                        chat: chat.clone(),
                        message: message.id.clone(),
                        status,
                    },
                );
            }
            if let Some(sender) = replier {
                let n = self.next_counter();
                // They type the reply, then send it: the stop comes just before it.
                for (after, typing) in [(TYPING_AFTER, true), (REPLY_AFTER, false)] {
                    self.schedule(
                        upload + after,
                        Pending::Ready(Box::new(Update::Typing {
                            account: account.clone(),
                            chat: chat.clone(),
                            person: demo_person(sender),
                            name: Some(sender.to_owned()),
                            typing,
                        })),
                    );
                }
                self.schedule(
                    upload + REACT_AFTER,
                    Pending::Reaction {
                        chat: chat.clone(),
                        message: message.id.clone(),
                        sender,
                        emoji: pick(REACTION_EMOJI, n).copied().unwrap_or("👍"),
                    },
                );
                let text = pick(REPLY_LINES, n).copied().unwrap_or("dale");
                self.schedule(
                    upload + REPLY_AFTER,
                    Pending::Incoming {
                        chat: chat.clone(),
                        sender,
                        text: text.to_owned(),
                    },
                );
            }
        }
        Ok(message)
    }

    /// Adds a message from `sender` to `chat` and returns its updates.
    fn arrive(
        &self,
        chat: &ChatId,
        sender: &'static str,
        text: String,
        sent_at_ms: u64,
    ) -> Vec<Update> {
        let message = Message {
            id: self.new_message_id(),
            chat: chat.clone(),
            from_me: false,
            sender_name: Some(sender.to_owned()),
            text,
            sent_at_ms,
            status: None,
            attachments: Vec::new(),
            extras: MessageExtras::default(),
        };
        let mut chats = self.chats.borrow_mut();
        let Some(c) = chats.iter_mut().find(|c| &c.summary.id == chat) else {
            return Vec::new();
        };
        c.messages.push(message.clone());
        c.summary.unread_count = c.summary.unread_count.saturating_add(1);
        touch(&mut c.summary, &message);
        let account = c.account.clone();
        let row = c.summary.clone();
        drop(chats);
        vec![
            Update::MessageAdded {
                account: account.clone(),
                message,
            },
            Update::ChatUpdated { account, chat: row },
        ]
    }
}

/// The demo's opaque id for someone in [`Update::Typing`].
fn demo_person(name: &str) -> String {
    format!("demo:{name}")
}

/// The message `message` in `account`'s `chat`, or `not_found`.
fn find_message<'a>(
    chats: &'a mut [FakeChat],
    account: &AccountId,
    chat: &ChatId,
    message: &MessageId,
) -> Result<&'a mut Message, BackendError> {
    chats
        .iter_mut()
        .find(|c| &c.account == account && &c.summary.id == chat)
        .ok_or_else(|| BackendError::not_found(format!("no chat {chat}")))?
        .messages
        .iter_mut()
        .find(|m| &m.id == message)
        .ok_or_else(|| BackendError::not_found(format!("no message {message} in {chat}")))
}

/// How a reply quotes `message`.
fn quote_of(message: &Message) -> Quote {
    Quote {
        message: Some(message.id.clone()),
        from_me: message.from_me,
        sender_name: message.sender_name.clone(),
        text: message.text.clone(),
        has_attachments: !message.attachments.is_empty(),
    }
}

/// Sets `reaction` as the one from `sender` (`None` for us), replacing theirs: Signal
/// keeps one per person. The newest goes last.
fn set_reaction(reactions: &mut Vec<Reaction>, sender: Option<&str>, reaction: Reaction) {
    reactions.retain(|r| match sender {
        None => !r.from_me,
        Some(name) => r.from_me || r.sender_name.as_deref() != Some(name),
    });
    reactions.push(reaction);
}

/// Whether Signal lets us delete `message` for everyone at `now_ms`.
fn check_deletable(message: &Message, now_ms: u64) -> Result<(), BackendError> {
    if !message.from_me {
        return Err(BackendError::not_allowed(
            "only our own messages can be deleted for everyone",
        ));
    }
    if message.extras.deleted {
        return Err(BackendError::not_allowed("the message is already deleted"));
    }
    if matches!(
        message.status,
        Some(MessageStatus::Sending | MessageStatus::Failed)
    ) {
        return Err(BackendError::not_allowed(
            "a message that wasn't sent can't be deleted for everyone",
        ));
    }
    if now_ms.saturating_sub(message.sent_at_ms) > DELETE_WINDOW_MS {
        return Err(BackendError::not_allowed(
            "Signal allows deleting for everyone only within 24 hours of sending",
        ));
    }
    Ok(())
}

fn pick<T>(items: &[T], n: u64) -> Option<&T> {
    let len = u64::try_from(items.len()).ok().filter(|&l| l > 0)?;
    items.get(usize::try_from(n % len).ok()?)
}

fn wall_clock_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(DEMO_STATIC_NOW_MS)
}

/// Updates a chat-list row for a new last message.
fn touch(summary: &mut ChatSummary, message: &Message) {
    summary.last_activity_ms = message.sent_at_ms;
    summary.last_message_preview = Some(match message.attachments.first() {
        _ if message.extras.view_once => crate::chat::view_once_preview(
            message.attachments.first().map(|a| a.content_type.as_str()),
        )
        .to_owned(),
        Some(attachment) if message.text.trim().is_empty() => {
            attachment_preview(attachment).to_owned()
        }
        _ => preview(&crate::chat::with_mention_names(
            &message.text,
            &message.extras.mentions,
        )),
    });
}

/// The chat-list preview of a message with no text.
fn attachment_preview(attachment: &AttachmentSummary) -> &'static str {
    if attachment.voice_note {
        "Voice message"
    } else if attachment.is_image() {
        "Photo"
    } else {
        "File"
    }
}

fn preview(text: &str) -> String {
    let line = text.lines().next().unwrap_or_default();
    if line.chars().count() > PREVIEW_CHARS || line.len() < text.len() {
        let short: String = line.chars().take(PREVIEW_CHARS).collect();
        format!("{}…", short.trim_end())
    } else {
        line.to_owned()
    }
}

impl Backend for FakeBackend {
    fn name(&self) -> &'static str {
        if self.chats.borrow().is_empty() {
            "fake (no Signal connection)"
        } else {
            "demo (fake data, no Signal connection)"
        }
    }

    fn server(&self) -> Option<Server> {
        None
    }

    async fn accounts(&self) -> Result<Vec<AccountSummary>, BackendError> {
        self.check()?;
        Ok(self.accounts.borrow().clone())
    }

    async fn connection_state(&self, account: &AccountId) -> Result<ConnectionState, BackendError> {
        self.check_account(account)?;
        Ok(self.connection_of(account))
    }

    async fn reconnect(&self, account: Option<&AccountId>) -> Result<(), BackendError> {
        if let Some(account) = account {
            self.check_account(account)?;
        }
        let offline: Vec<AccountId> = self
            .connection
            .borrow()
            .iter()
            .filter(|(id, state)| {
                account.is_none_or(|a| a == *id)
                    && matches!(
                        state,
                        ConnectionState::Offline | ConnectionState::Connecting
                    )
            })
            .map(|(id, _)| id.clone())
            .collect();
        // The demo's connection comes back at once.
        for account in offline {
            self.schedule(
                Duration::ZERO,
                Pending::Connection {
                    account,
                    state: ConnectionState::Connected,
                },
            );
        }
        Ok(())
    }

    fn production_link(&self) -> Option<bool> {
        Some(self.production_link.get())
    }

    async fn set_production_link(&self, on: bool) -> Result<(), BackendError> {
        self.production_link.set(on);
        Ok(())
    }

    async fn link_slot(&self) -> Option<AccountId> {
        let next = self.accounts.borrow().len().saturating_add(1);
        AccountId::try_from(format!("fake-{next}")).ok()
    }

    async fn link_device(
        &self,
        _device_name: &str,
        history: bool,
        on_url: &mut dyn FnMut(String),
    ) -> Result<AccountSummary, BackendError> {
        self.check()?;
        on_url(FAKE_LINK_URL.to_owned());
        if self.link != LinkBehaviour::Succeed {
            std::future::pending::<()>().await;
        }
        if self.live {
            // As long as a person takes to scan the code, so the UI's waiting screen and
            // its Cancel button can be seen.
            tokio::time::sleep(DEMO_LINK_DELAY).await;
        }
        let account = self.add_linked_account()?;
        if self.live && history {
            self.schedule_history_import(&account.id);
        }
        Ok(account)
    }

    async fn relink_device(
        &self,
        account: &AccountId,
        _device_name: &str,
        history: bool,
        on_url: &mut dyn FnMut(String),
    ) -> Result<AccountSummary, BackendError> {
        self.check_account(account)?;
        on_url(FAKE_LINK_URL.to_owned());
        if self.link != LinkBehaviour::Succeed {
            std::future::pending::<()>().await;
        }
        if self.live {
            tokio::time::sleep(DEMO_LINK_DELAY).await;
        }
        // The same account, linked again: its chats and history stay as they were.
        self.connection
            .borrow_mut()
            .insert(account.clone(), ConnectionState::Connected);
        self.schedule(
            Duration::ZERO,
            Pending::Connection {
                account: account.clone(),
                state: ConnectionState::Connected,
            },
        );
        if self.live && history {
            self.schedule_history_import(account);
        }
        self.accounts
            .borrow()
            .iter()
            .find(|a| &a.id == account)
            .cloned()
            .ok_or_else(|| BackendError::not_found(format!("no account {account}")))
    }

    async fn link_abandoned(&self) -> Option<AccountSummary> {
        if self.link == LinkBehaviour::LinkedAsCancelled {
            self.add_linked_account().ok()
        } else {
            None
        }
    }

    async fn chats(&self, account: &AccountId) -> Result<Vec<ChatSummary>, BackendError> {
        self.check_account(account)?;
        let mut rows: Vec<ChatSummary> = self
            .chats
            .borrow()
            .iter()
            .filter(|c| &c.account == account)
            .map(|c| c.summary.clone())
            .collect();
        rows.sort_by(|a, b| {
            b.last_activity_ms
                .cmp(&a.last_activity_ms)
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(rows)
    }

    async fn messages(
        &self,
        account: &AccountId,
        chat: &ChatId,
        before: Option<&MessageId>,
        limit: u32,
    ) -> Result<MessagePage, BackendError> {
        self.check_account(account)?;
        let chats = self.chats.borrow();
        let c = chats
            .iter()
            .find(|c| &c.account == account && &c.summary.id == chat)
            .ok_or_else(|| BackendError::not_found(format!("no chat {chat}")))?;
        let end = match before {
            None => c.messages.len(),
            Some(id) => c
                .messages
                .iter()
                .position(|m| &m.id == id)
                .ok_or_else(|| BackendError::not_found(format!("no message {id} in {chat}")))?,
        };
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        let start = end.saturating_sub(limit);
        Ok(MessagePage {
            messages: c.messages.get(start..end).unwrap_or_default().to_vec(),
            has_more: start > 0,
        })
    }

    async fn messages_from(
        &self,
        account: &AccountId,
        chat: &ChatId,
        from: &MessageId,
        limit: u32,
    ) -> Result<NewerPage, BackendError> {
        self.check_account(account)?;
        let chats = self.chats.borrow();
        let c = chats
            .iter()
            .find(|c| &c.account == account && &c.summary.id == chat)
            .ok_or_else(|| BackendError::not_found(format!("no chat {chat}")))?;
        let start = c
            .messages
            .iter()
            .position(|m| &m.id == from)
            .ok_or_else(|| BackendError::not_found(format!("no message {from} in {chat}")))?;
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        let end = start.saturating_add(limit).min(c.messages.len());
        Ok(NewerPage {
            messages: c.messages.get(start..end).unwrap_or_default().to_vec(),
            has_newer: end < c.messages.len(),
        })
    }

    async fn send_text(
        &self,
        account: &AccountId,
        chat: &ChatId,
        text: &str,
    ) -> Result<Message, BackendError> {
        self.send(account, chat, text, None)
    }

    async fn send_reply(
        &self,
        account: &AccountId,
        chat: &ChatId,
        text: &str,
        quote: &MessageId,
    ) -> Result<Message, BackendError> {
        self.check_account(account)?;
        let quoted = {
            let mut chats = self.chats.borrow_mut();
            quote_of(find_message(&mut chats, account, chat, quote)?)
        };
        self.send(account, chat, text, Some(quoted))
    }

    fn demo_scheduled(&self) -> Vec<(AccountId, ScheduledSend)> {
        let account = AccountId::new_unchecked(DEMO_ACCOUNT);
        if !self.accounts.borrow().iter().any(|a| a.id == account) {
            return Vec::new();
        }
        if let Some(sends) = &self.scheduled {
            return sends.iter().map(|s| (account.clone(), s.clone())).collect();
        }
        const DAY_MS: u64 = 24 * 60 * 60 * 1000;
        let now = crate::schedule::now_ms();
        [
            (DEMO_SCHEDULED, "Feliz cumple, Ana 🎂", 1),
            (DEMO_SCHEDULED_SECOND, "¿Asado el domingo?", 2),
        ]
        .into_iter()
        .map(|(id, text, days)| {
            let send = ScheduledSend {
                id: ScheduleId::new_unchecked(id),
                chat: ChatId::new_unchecked(DEMO_EXAMPLE_CHAT),
                text: text.to_owned(),
                files: Vec::new(),
                quote: None,
                send_at_ms: now.saturating_add(days * DAY_MS),
                state: ScheduleState::Waiting,
            };
            (account.clone(), send)
        })
        .collect()
    }

    async fn send_files(
        &self,
        account: &AccountId,
        chat: &ChatId,
        text: &str,
        files: Vec<OutgoingFile>,
        quote: Option<&MessageId>,
    ) -> Result<Message, BackendError> {
        self.check_account(account)?;
        let quoted = match quote {
            Some(quote) => {
                let mut chats = self.chats.borrow_mut();
                Some(quote_of(find_message(&mut chats, account, chat, quote)?))
            }
            None => None,
        };
        self.send_with(account, chat, text, quoted, files)
    }

    async fn send_view_once(
        &self,
        account: &AccountId,
        chat: &ChatId,
        file: OutgoingFile,
        quote: Option<&MessageId>,
    ) -> Result<Message, BackendError> {
        let mut sent = self
            .send_files(account, chat, "", vec![file], quote)
            .await?;
        // We can't open our own: it reads viewed from the start, with nothing kept.
        for attachment in &sent.attachments {
            self.sent_files.borrow_mut().remove(&attachment.id);
        }
        let mut chats = self.chats.borrow_mut();
        let m = find_message(&mut chats, account, chat, &sent.id)?;
        m.extras.view_once = true;
        m.extras.viewed = true;
        m.attachments.clear();
        sent = m.clone();
        Ok(sent)
    }

    /// The demo has one made-up backup, at
    /// [`DEMO_BACKUP_PATH`](crate::backup::DEMO_BACKUP_PATH), that any well-formed key
    /// opens. Its import adds nothing: the demo's chats are already there. Copying
    /// its media ([`crate::backup::demo_inspected`]) takes three steps, and leaves one
    /// file in the folder.
    async fn import_backup(
        &self,
        account: &AccountId,
        folder: &std::path::Path,
        key: &crate::backup::RecoveryKey,
        media: crate::backup::BackupMedia,
    ) -> Result<crate::backup::BackupFound, BackendError> {
        let _ = key;
        self.check_account(account)?;
        if folder != std::path::Path::new(crate::backup::DEMO_BACKUP_PATH) {
            return Err(BackendError::not_found("no Signal backup in that folder"));
        }
        let inspected = crate::backup::demo_inspected();
        let (files, bytes) = (inspected.media_files, inspected.media_bytes);
        let copying = |part: u64, left: u64| HistoryImport::CopyingMedia {
            copied_files: files * part / 3 - left,
            left_files: left,
            total_files: files,
            copied_bytes: bytes * part / 3,
            total_bytes: bytes,
        };
        let mut steps = vec![HistoryImport::Importing { messages: 0 }];
        if media == crate::backup::BackupMedia::Copy {
            steps.extend([copying(1, 0), copying(2, 0), copying(3, 1)]);
        }
        steps.extend([HistoryImport::Done {
            chats: 0,
            messages: 0,
            skipped: 0,
        }]);
        if !self.backups.borrow_mut().insert(account.clone()) {
            return Err(BackendError::not_allowed(
                "a backup import is already running for this account",
            ));
        }
        for (n, progress) in (1_u32..).zip(steps) {
            self.schedule(
                HISTORY_STEP * n,
                Pending::BackupStep {
                    account: account.clone(),
                    progress,
                },
            );
        }
        Ok(crate::backup::BackupFound {
            snapshot: crate::backup::DEMO_BACKUP_SNAPSHOT.to_owned(),
        })
    }

    async fn inspect_backup(
        &self,
        folder: &std::path::Path,
    ) -> Result<crate::backup::BackupInspected, BackendError> {
        if folder == std::path::Path::new(crate::backup::DEMO_BACKUP_PATH) {
            Ok(crate::backup::demo_inspected())
        } else {
            Err(BackendError::not_found("no Signal backup in that folder"))
        }
    }

    async fn cancel_backup_import(&self, account: &AccountId) -> Result<bool, BackendError> {
        self.check_account(account)?;
        Ok(self.backups.borrow_mut().remove(account))
    }

    /// Pretends to write a backup of the demo account's chats: nothing is written.
    async fn create_backup(
        &self,
        account: &AccountId,
        folder: &std::path::Path,
    ) -> Result<(), BackendError> {
        use crate::backup::BackupCreation;
        self.check_account(account)?;
        if folder != std::path::Path::new(crate::backup::DEMO_BACKUP_TARGET) {
            return Err(BackendError::not_allowed(
                "the demo writes no backups: pick the demo's folder",
            ));
        }
        let (chats, messages, files) = {
            let chats = self.chats.borrow();
            let mine = chats.iter().filter(|c| &c.account == account);
            let count = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
            mine.fold((0_u64, 0_u64, 0_u64), |(n, m, f), c| {
                (
                    n + 1,
                    m + count(c.messages.len()),
                    f + c
                        .messages
                        .iter()
                        .map(|m| count(m.attachments.len()))
                        .sum::<u64>(),
                )
            })
        };
        if !self.making_backups.borrow_mut().insert(account.clone()) {
            return Err(BackendError::not_allowed(
                "a backup is already being made for this account",
            ));
        }
        let writing = |done_messages| BackupCreation::Writing {
            done_messages,
            total_messages: messages,
        };
        let steps = [
            writing(0),
            writing(messages / 2),
            writing(messages),
            BackupCreation::Checking,
            BackupCreation::Done {
                snapshot: crate::backup::DEMO_BACKUP_SNAPSHOT.to_owned(),
                folder: format!("{}/SignalBackups", crate::backup::DEMO_BACKUP_TARGET),
                chats,
                messages,
                skipped: 0,
                files,
                files_left_out: 0,
            },
        ];
        for (n, progress) in (1_u32..).zip(steps) {
            self.schedule(
                HISTORY_STEP * n,
                Pending::BackupMade {
                    account: account.clone(),
                    progress,
                },
            );
        }
        Ok(())
    }

    async fn open_view_once(
        &self,
        account: &AccountId,
        chat: &ChatId,
        message: &MessageId,
    ) -> Result<AttachmentBytes, BackendError> {
        self.check_account(account)?;
        let attachment = {
            let mut chats = self.chats.borrow_mut();
            let m = find_message(&mut chats, account, chat, message)?;
            if !m.extras.view_once {
                return Err(BackendError::not_allowed(format!(
                    "{message} is not view-once media"
                )));
            }
            match m.attachments.first() {
                Some(a) if !m.extras.viewed && !m.from_me => a.id.clone(),
                _ => {
                    return Err(BackendError::not_found(format!(
                        "{message} was already viewed"
                    )));
                }
            }
        };
        let media = demo_media(attachment.as_str())
            .ok_or_else(|| BackendError::not_found(format!("no demo bytes for {attachment}")))?;
        tokio::time::sleep(DEMO_FETCH_DELAY).await;
        let bytes = media.bytes(AttachmentVariant::Full);
        let mut chats = self.chats.borrow_mut();
        let m = find_message(&mut chats, account, chat, message)?;
        m.extras.viewed = true;
        m.attachments.clear();
        let updated = m.clone();
        drop(chats);
        self.schedule(
            Duration::ZERO,
            Pending::Ready(Box::new(Update::MessageUpdated {
                account: account.clone(),
                message: updated,
            })),
        );
        Ok(bytes)
    }

    async fn react(
        &self,
        account: &AccountId,
        chat: &ChatId,
        message: &MessageId,
        emoji: &str,
        remove: bool,
    ) -> Result<Message, BackendError> {
        self.check_account(account)?;
        let now = self.now_ms();
        let mut chats = self.chats.borrow_mut();
        let m = find_message(&mut chats, account, chat, message)?;
        if m.extras.deleted || matches!(m.extras.kind, MessageKind::GroupUpdate | MessageKind::Call)
        {
            return Err(BackendError::not_allowed(
                "a deleted message, group change or call can't take reactions",
            ));
        }
        if remove {
            m.extras.reactions.retain(|r| !r.from_me);
        } else {
            set_reaction(
                &mut m.extras.reactions,
                None,
                Reaction {
                    emoji: emoji.to_owned(),
                    from_me: true,
                    sender_name: None,
                    sent_at_ms: now,
                },
            );
        }
        let updated = m.clone();
        drop(chats);
        self.schedule(
            Duration::ZERO,
            Pending::Ready(Box::new(Update::MessageUpdated {
                account: account.clone(),
                message: updated.clone(),
            })),
        );
        Ok(updated)
    }

    async fn delete_message(
        &self,
        account: &AccountId,
        chat: &ChatId,
        message: &MessageId,
        for_everyone: bool,
    ) -> Result<(), BackendError> {
        self.check_account(account)?;
        let now = self.now_ms();
        let mut chats = self.chats.borrow_mut();
        let c = chats
            .iter_mut()
            .find(|c| &c.account == account && &c.summary.id == chat)
            .ok_or_else(|| BackendError::not_found(format!("no chat {chat}")))?;
        let index = c
            .messages
            .iter()
            .position(|m| &m.id == message)
            .ok_or_else(|| BackendError::not_found(format!("no message {message} in {chat}")))?;
        let newest = index.saturating_add(1) == c.messages.len();
        let mut updates = Vec::new();
        if for_everyone {
            let m = c
                .messages
                .get_mut(index)
                .ok_or_else(|| BackendError::not_found(format!("no message {message}")))?;
            check_deletable(m, now)?;
            m.text.clear();
            m.attachments.clear();
            m.extras = MessageExtras {
                kind: m.extras.kind,
                deleted: true,
                ..MessageExtras::default()
            };
            updates.push(Update::MessageUpdated {
                account: account.clone(),
                message: m.clone(),
            });
        } else {
            c.messages.remove(index);
            updates.push(Update::MessageRemoved {
                account: account.clone(),
                chat: chat.clone(),
                message: message.clone(),
            });
        }
        if newest {
            match c.messages.last().cloned() {
                Some(last) if last.extras.deleted => {
                    c.summary.last_message_preview = Some(DELETED_PREVIEW.to_owned());
                }
                Some(last) => touch(&mut c.summary, &last),
                None => c.summary.last_message_preview = None,
            }
            updates.push(Update::ChatUpdated {
                account: account.clone(),
                chat: c.summary.clone(),
            });
        }
        drop(chats);
        for update in updates {
            self.schedule(Duration::ZERO, Pending::Ready(Box::new(update)));
        }
        Ok(())
    }

    async fn set_chat_timer(
        &self,
        account: &AccountId,
        chat: &ChatId,
        seconds: Option<u32>,
    ) -> Result<(), BackendError> {
        self.check_account(account)?;
        let notice = Message {
            id: self.new_message_id(),
            chat: chat.clone(),
            from_me: true,
            sender_name: None,
            text: crate::chat::timer_change_text(None, seconds),
            sent_at_ms: self.now_ms(),
            status: Some(MessageStatus::Sent),
            attachments: Vec::new(),
            extras: MessageExtras {
                kind: MessageKind::TimerChange,
                expire_timer_s: seconds,
                ..MessageExtras::default()
            },
        };
        let mut chats = self.chats.borrow_mut();
        let c = chats
            .iter_mut()
            .find(|c| &c.account == account && &c.summary.id == chat)
            .ok_or_else(|| BackendError::not_found(format!("no chat {chat}")))?;
        c.summary.expire_timer_s = seconds;
        c.messages.push(notice.clone());
        touch(&mut c.summary, &notice);
        let row = c.summary.clone();
        drop(chats);
        for update in [
            Update::MessageAdded {
                account: account.clone(),
                message: notice,
            },
            Update::ChatUpdated {
                account: account.clone(),
                chat: row,
            },
        ] {
            self.schedule(Duration::ZERO, Pending::Ready(Box::new(update)));
        }
        Ok(())
    }

    async fn closed_to_sends(&self, account: &AccountId, chat: &ChatId) -> Option<&'static str> {
        let chats = self.chats.borrow();
        let c = chats
            .iter()
            .find(|c| &c.account == account && &c.summary.id == chat)?;
        c.summary.closed_to_sends()
    }

    async fn read_receipts(&self, account: &AccountId) -> Result<ReadReceipts, BackendError> {
        self.check_account(account)?;
        Ok(ReadReceipts {
            signal: Some(!self.receipts_off),
            people: self
                .receipt_people
                .borrow()
                .get(account)
                .map(|people| people.iter().cloned().collect())
                .unwrap_or_default(),
        })
    }

    async fn set_read_receipts(
        &self,
        account: &AccountId,
        chat: &ChatId,
        on: bool,
    ) -> Result<(), BackendError> {
        self.check_account(account)?;
        let kind = self
            .chats
            .borrow()
            .iter()
            .find(|c| &c.account == account && &c.summary.id == chat)
            .map(|c| c.summary.kind)
            .ok_or_else(|| BackendError::not_found(format!("no chat {chat}")))?;
        if kind != ChatKind::Direct {
            return Err(BackendError::not_allowed(
                "the read-receipt list holds people, not groups or Note to Self",
            ));
        }
        let mut lists = self.receipt_people.borrow_mut();
        let people = lists.entry(account.clone()).or_default();
        if on {
            people.insert(chat.clone());
        } else {
            people.remove(chat);
        }
        Ok(())
    }

    async fn safety_number(
        &self,
        account: &AccountId,
        chat: &ChatId,
    ) -> Result<crate::SafetyNumber, BackendError> {
        let record = self.identity(account, chat)?;
        // Not a real fingerprint: 60 digits from the key, so a change shows.
        let digits: String = (0..60)
            .map(|i| {
                let byte = record
                    .key
                    .get(i % record.key.len().max(1))
                    .copied()
                    .unwrap_or(0);
                char::from(b'0' + (byte.wrapping_add(u8::try_from(i).unwrap_or(0)) % 10))
            })
            .collect();
        Ok(crate::SafetyNumber {
            scannable: crate::base64::encode(&record.key),
            digits,
            verified: record.verified,
            changed: record.changed_at_ms.is_some(),
        })
    }

    async fn held_people(
        &self,
        account: &AccountId,
        chat: &ChatId,
    ) -> Result<Vec<crate::safety::HeldPerson>, BackendError> {
        self.check_account(account)?;
        if !self
            .chats
            .borrow()
            .iter()
            .any(|c| &c.account == account && &c.summary.id == chat)
        {
            return Err(BackendError::not_found(format!("no chat {chat}")));
        }
        Ok(self.held_in(account, chat))
    }

    async fn accept_safety_number(
        &self,
        account: &AccountId,
        chat: &ChatId,
    ) -> Result<(), BackendError> {
        let record = self.identity(account, chat)?.accept();
        self.identities
            .borrow_mut()
            .insert((account.clone(), chat.clone()), record);
        Ok(())
    }

    async fn respond_to_chat(
        &self,
        account: &AccountId,
        chat: &ChatId,
        response: ChatResponse,
    ) -> Result<(), BackendError> {
        self.check_account(account)?;
        let mut chats = self.chats.borrow_mut();
        let index = chats
            .iter()
            .position(|c| &c.account == account && &c.summary.id == chat)
            .ok_or_else(|| BackendError::not_found(format!("no chat {chat}")))?;
        let update = if response == ChatResponse::Delete {
            chats.remove(index);
            Update::ChatRemoved {
                account: account.clone(),
                chat: chat.clone(),
            }
        } else {
            let c = chats
                .get_mut(index)
                .ok_or_else(|| BackendError::not_found(format!("no chat {chat}")))?;
            if c.summary.kind != ChatKind::Direct {
                return Err(BackendError::unsupported(
                    "only one-to-one chats take message requests for now",
                ));
            }
            match response {
                // Blocking a request also answers it, as Signal does.
                ChatResponse::Accept => c.summary.request = false,
                ChatResponse::Block => {
                    c.summary.blocked = true;
                    c.summary.request = false;
                }
                ChatResponse::Unblock | ChatResponse::Delete => c.summary.blocked = false,
            }
            Update::ChatUpdated {
                account: account.clone(),
                chat: c.summary.clone(),
            }
        };
        drop(chats);
        // Blocking or deleting someone takes them off the read-receipt list (#85).
        if matches!(response, ChatResponse::Block | ChatResponse::Delete)
            && let Some(people) = self.receipt_people.borrow_mut().get_mut(account)
        {
            people.remove(chat);
        }
        self.schedule(Duration::ZERO, Pending::Ready(Box::new(update)));
        Ok(())
    }

    /// The demo's search: plain word-prefix matching over the chats in memory, newest
    /// first; `next` is how many hits came before.
    async fn search(&self, request: &SearchRequest) -> Result<SearchResults, BackendError> {
        let skip: usize = match &request.before {
            Some(text) => text.parse().map_err(|_| {
                BackendError::not_found("before is not a next from an earlier page")
            })?,
            None => 0,
        };
        let query = words(&request.query);
        if query.is_empty() && request.filters.is_empty() {
            return Ok(SearchResults::default());
        }
        let filters = &request.filters;
        let now = self.now_ms();
        let chats = self.chats.borrow();
        let wanted = chats.iter().filter(|c| {
            request.account.as_ref().is_none_or(|a| *a == c.account)
                && filters.chat.as_ref().is_none_or(|id| *id == c.summary.id)
        });
        let mut hits: Vec<SearchHit> = Vec::new();
        for chat in wanted.clone() {
            for m in &chat.messages {
                let kind_ok = match filters.kind {
                    None => true,
                    Some(SearchKind::Media) => m.attachments.iter().any(|a| {
                        a.content_type.starts_with("image/") || a.content_type.starts_with("video/")
                    }),
                    Some(SearchKind::Voice) => m.attachments.iter().any(|a| a.voice_note),
                    Some(SearchKind::Files) => m.attachments.iter().any(|a| {
                        !a.voice_note
                            && !a.content_type.starts_with("image/")
                            && !a.content_type.starts_with("video/")
                    }),
                    Some(SearchKind::Links) => {
                        m.text.contains("http://") || m.text.contains("https://")
                    }
                };
                let shown = !m.extras.deleted
                    && !m.extras.view_once
                    && !matches!(m.extras.kind, MessageKind::GroupUpdate | MessageKind::Call)
                    && m.extras.expires_at_ms.is_none_or(|at| at > now)
                    && kind_ok
                    && filters.sender.as_ref().is_none_or(|person| {
                        !m.from_me
                            && chat.summary.kind == ChatKind::Direct
                            && *person == chat.summary.id
                    })
                    && filters.from_ms.is_none_or(|t| m.sent_at_ms >= t)
                    && filters.to_ms.is_none_or(|t| m.sent_at_ms <= t)
                    && (query.is_empty() || text_matches(&m.text, &query));
                if !shown {
                    continue;
                }
                let snippet = opening(&m.text);
                hits.push(SearchHit {
                    account: chat.account.clone(),
                    chat: chat.summary.id.clone(),
                    chat_title: chat.summary.title.clone(),
                    message: m.id.clone(),
                    sender_name: m.sender_name.clone().filter(|_| !m.from_me),
                    from_me: m.from_me,
                    sent_at_ms: m.sent_at_ms,
                    highlights: mark_words(&snippet, &query),
                    snippet,
                });
            }
        }
        hits.sort_by_key(|hit| std::cmp::Reverse(hit.sent_at_ms));
        let limit = usize::try_from(request.limit).unwrap_or(usize::MAX);
        let more = hits.len() > skip.saturating_add(limit);
        let hits: Vec<SearchHit> = hits.into_iter().skip(skip).take(limit).collect();
        let next = more.then(|| (skip + hits.len()).to_string());
        let found = if skip == 0 && !query.is_empty() {
            wanted
                .filter(|c| title_matches(&c.summary.title, &query))
                .take(crate::SEARCH_CHATS_MAX)
                .map(|c| SearchChat {
                    account: c.account.clone(),
                    chat: c.summary.clone(),
                })
                .collect()
        } else {
            Vec::new()
        };
        Ok(SearchResults {
            chats: found,
            page: SearchPage { hits, next },
        })
    }

    async fn add_imported(
        &self,
        account: &AccountId,
        batch: &str,
        chats: Vec<ImportedChat>,
    ) -> Result<(), BackendError> {
        self.check_account(account)?;
        let mut import = FakeImport {
            account: account.clone(),
            batch: batch.to_owned(),
            messages: Vec::new(),
            made: Vec::new(),
        };
        let mut all = self.chats.borrow_mut();
        for ImportedChat { chat, messages } in chats {
            let found = all
                .iter()
                .position(|c| &c.account == account && c.summary.id == chat.id);
            let index = if let Some(index) = found {
                index
            } else {
                import.made.push(chat.id.clone());
                all.push(FakeChat {
                    account: account.clone(),
                    summary: chat,
                    messages: Vec::new(),
                    people: Vec::new(),
                });
                all.len() - 1
            };
            let Some(target) = all.get_mut(index) else {
                continue;
            };
            for message in messages {
                if target.messages.iter().any(|m| m.id == message.id) {
                    continue;
                }
                import.messages.push(message.id.clone());
                target.messages.push(message);
            }
            target.messages.sort_by_key(|m| m.sent_at_ms);
            refresh_row(target);
        }
        self.imported.borrow_mut().push(import);
        Ok(())
    }

    async fn remove_imported(
        &self,
        account: &AccountId,
        batch: &str,
    ) -> Result<RemovedImport, BackendError> {
        self.check_account(account)?;
        let mut imports = self.imported.borrow_mut();
        let Some(index) = imports
            .iter()
            .position(|i| &i.account == account && i.batch == batch)
        else {
            return Ok(RemovedImport::default());
        };
        let import = imports.remove(index);
        let mut removed = RemovedImport::default();
        let mut all = self.chats.borrow_mut();
        for chat in all.iter_mut().filter(|c| &c.account == account) {
            let before = chat.messages.len();
            chat.messages.retain(|m| !import.messages.contains(&m.id));
            let gone = before - chat.messages.len();
            if gone > 0 {
                removed.messages += u64::try_from(gone).unwrap_or(u64::MAX);
                if import.made.contains(&chat.summary.id) && chat.messages.is_empty() {
                    removed.removed.push(chat.summary.id.clone());
                } else {
                    refresh_row(chat);
                    removed.changed.push(chat.summary.id.clone());
                }
            }
        }
        all.retain(|c| !(&c.account == account && removed.removed.contains(&c.summary.id)));
        Ok(removed)
    }

    /// The demo's Sofía has the number of the demo Telegram export's Sofía (#81).
    async fn contact_phones(
        &self,
        account: &AccountId,
    ) -> Result<Vec<(ChatId, String)>, BackendError> {
        Ok(if account.as_str() == DEMO_ACCOUNT {
            crate::telegram::stage::demo_phones()
        } else {
            Vec::new()
        })
    }

    async fn set_typing(
        &self,
        account: &AccountId,
        chat: &ChatId,
        _typing: bool,
    ) -> Result<(), BackendError> {
        self.check_account(account)?;
        // Nobody sees it: the demo's people only reply.
        let known = self
            .chats
            .borrow()
            .iter()
            .any(|c| &c.account == account && &c.summary.id == chat);
        if known {
            Ok(())
        } else {
            Err(BackendError::not_found(format!("no chat {chat}")))
        }
    }

    async fn edit_text(
        &self,
        account: &AccountId,
        chat: &ChatId,
        message: &MessageId,
        text: &str,
    ) -> Result<Message, BackendError> {
        self.edit(account, chat, message, text, Vec::new())
    }

    async fn contacts(
        &self,
        account: &AccountId,
    ) -> Result<Vec<crate::chat::Contact>, BackendError> {
        self.check_account(account)?;
        let chats = self.chats.borrow();
        let mine: Vec<&FakeChat> = chats.iter().filter(|c| &c.account == account).collect();
        let mut names: Vec<&str> = mine.iter().flat_map(|c| c.people.iter().copied()).collect();
        names.extend(DEMO_NEW_CONTACTS);
        names.sort_unstable();
        names.dedup();
        // Requests and blocked people are answered in their own chat, as in presage.
        let closed = |id: &ChatId| {
            mine.iter()
                .any(|c| &c.summary.id == id && (c.summary.request || c.summary.blocked))
        };
        Ok(names
            .into_iter()
            .map(|name| (name, person_chat(&mine, name)))
            .filter(|(_, recipient)| !closed(recipient))
            .map(|(name, recipient)| {
                let has_chat = mine.iter().any(|c| c.summary.id == recipient);
                crate::chat::Contact {
                    recipient,
                    name: name.to_owned(),
                    has_chat,
                }
            })
            .collect())
    }

    async fn open_direct_chat(
        &self,
        account: &AccountId,
        recipient: &ChatId,
    ) -> Result<ChatSummary, BackendError> {
        self.check_account(account)?;
        let name: Option<&'static str> = self
            .chats
            .borrow()
            .iter()
            .filter(|c| &c.account == account)
            .flat_map(|c| c.people.iter().copied())
            .chain(DEMO_NEW_CONTACTS)
            .find(|n| {
                let chats = self.chats.borrow();
                let mine: Vec<&FakeChat> = chats.iter().filter(|c| &c.account == account).collect();
                &person_chat(&mine, n) == recipient
            });
        let Some(name) = name else {
            return Err(BackendError::not_found(format!("no contact {recipient}")));
        };
        let mut chats = self.chats.borrow_mut();
        if let Some(c) = chats
            .iter()
            .find(|c| &c.account == account && &c.summary.id == recipient)
        {
            if c.summary.kind != ChatKind::Direct {
                return Err(BackendError::not_allowed(
                    "only one-to-one chats are opened by contact",
                ));
            }
            return Ok(c.summary.clone());
        }
        let mut row = summary(recipient.as_str(), ChatKind::Direct, name);
        row.last_activity_ms = self.now_ms();
        chats.push(FakeChat {
            account: account.clone(),
            summary: row.clone(),
            messages: Vec::new(),
            people: vec![name],
        });
        drop(chats);
        self.schedule(
            Duration::ZERO,
            Pending::Ready(Box::new(Update::ChatUpdated {
                account: account.clone(),
                chat: row.clone(),
            })),
        );
        Ok(row)
    }

    async fn group_members(
        &self,
        account: &AccountId,
        chat: &ChatId,
    ) -> Result<Vec<crate::chat::GroupMember>, BackendError> {
        self.check_account(account)?;
        let chats = self.chats.borrow();
        let c = chats
            .iter()
            .find(|c| &c.account == account && &c.summary.id == chat)
            .ok_or_else(|| BackendError::not_found(format!("no chat {chat}")))?;
        if c.summary.kind != ChatKind::Group {
            return Err(BackendError::not_allowed("only groups have members"));
        }
        Ok(c.people
            .iter()
            .map(|name| crate::chat::GroupMember {
                recipient: demo_person_chat(name),
                name: (*name).to_owned(),
            })
            .collect())
    }

    async fn send_with_mentions(
        &self,
        account: &AccountId,
        chat: &ChatId,
        text: &str,
        quote: Option<&MessageId>,
        mentions: &[crate::chat::OutgoingMention],
    ) -> Result<Message, BackendError> {
        let people = Backend::group_members(self, account, chat).await?;
        let mut shown = Vec::with_capacity(mentions.len());
        for mention in mentions {
            let person = people
                .iter()
                .find(|p| p.recipient == mention.recipient)
                .ok_or_else(|| {
                    BackendError::not_allowed(format!("{} isn't in this group", mention.recipient))
                })?;
            shown.push(Mention {
                start: mention.start,
                length: mention.length,
                name: person.name.clone(),
                is_me: false,
                recipient: Some(mention.recipient.clone()),
            });
        }
        let mut sent = match quote {
            Some(quote) => Backend::send_reply(self, account, chat, text, quote).await?,
            None => Backend::send_text(self, account, chat, text).await?,
        };
        sent.extras.mentions = shown;
        let mut chats = self.chats.borrow_mut();
        if let Some(c) = chats
            .iter_mut()
            .find(|c| &c.account == account && &c.summary.id == chat)
        {
            if let Some(kept) = c.messages.iter_mut().find(|m| m.id == sent.id) {
                kept.extras.mentions.clone_from(&sent.extras.mentions);
            }
            touch(&mut c.summary, &sent);
            // The send pushed the row before the mentions were known: push it again,
            // with their names in the preview.
            let row = c.summary.clone();
            drop(chats);
            self.schedule(
                Duration::ZERO,
                Pending::Ready(Box::new(Update::ChatUpdated {
                    account: account.clone(),
                    chat: row,
                })),
            );
        }
        Ok(sent)
    }

    async fn edit_with_mentions(
        &self,
        account: &AccountId,
        chat: &ChatId,
        message: &MessageId,
        text: &str,
        mentions: &[crate::chat::OutgoingMention],
    ) -> Result<Message, BackendError> {
        let people = Backend::group_members(self, account, chat).await?;
        let mut shown = Vec::with_capacity(mentions.len());
        for mention in mentions {
            let person = people
                .iter()
                .find(|p| p.recipient == mention.recipient)
                .ok_or_else(|| {
                    BackendError::not_allowed(format!("{} isn't in this group", mention.recipient))
                })?;
            shown.push(Mention {
                start: mention.start,
                length: mention.length,
                name: person.name.clone(),
                is_me: false,
                recipient: Some(mention.recipient.clone()),
            });
        }
        self.edit(account, chat, message, text, shown)
    }

    async fn retry_send(
        &self,
        account: &AccountId,
        chat: &ChatId,
        message: &MessageId,
    ) -> Result<Message, BackendError> {
        self.check_account(account)?;
        let mut chats = self.chats.borrow_mut();
        let c = chats
            .iter_mut()
            .find(|c| &c.account == account && &c.summary.id == chat)
            .ok_or_else(|| BackendError::not_found(format!("no chat {chat}")))?;
        let m = c
            .messages
            .iter_mut()
            .find(|m| &m.id == message)
            .ok_or_else(|| BackendError::not_found(format!("no message {message} in {chat}")))?;
        if m.extras.deleted {
            return Err(BackendError::not_allowed(
                "a deleted message can't be sent again",
            ));
        }
        if m.extras.edited_at_ms.is_some() {
            return Err(BackendError::not_allowed(
                "an edited message can't be sent again",
            ));
        }
        // We keep no copy of view-once media once it's sent (#38).
        if m.extras.view_once {
            return Err(BackendError::not_allowed(
                "view-once media can't be sent again",
            ));
        }
        // The demo's retries always get through.
        match &mut m.extras.group_delivery {
            Some(delivery) if m.from_me && !delivery.failed.is_empty() => {
                delivery.sent = delivery.total;
                delivery.failed.clear();
            }
            _ => {
                return Err(BackendError::not_allowed("this message didn't miss anyone"));
            }
        }
        let retried = m.clone();
        drop(chats);
        self.schedule(
            Duration::ZERO,
            Pending::Ready(Box::new(Update::MessageUpdated {
                account: account.clone(),
                message: retried.clone(),
            })),
        );
        Ok(retried)
    }

    async fn set_draft(
        &self,
        account: &AccountId,
        chat: &ChatId,
        text: Option<&str>,
    ) -> Result<(), BackendError> {
        self.check_account(account)?;
        let mut chats = self.chats.borrow_mut();
        let c = chats
            .iter_mut()
            .find(|c| &c.account == account && &c.summary.id == chat)
            .ok_or_else(|| BackendError::not_found(format!("no chat {chat}")))?;
        c.summary.draft = text.filter(|text| !text.is_empty()).map(str::to_owned);
        Ok(())
    }

    async fn set_scroll_anchor(
        &self,
        account: &AccountId,
        chat: &ChatId,
        anchor: Option<(&MessageId, i32)>,
    ) -> Result<(), BackendError> {
        self.check_account(account)?;
        let mut chats = self.chats.borrow_mut();
        let c = chats
            .iter_mut()
            .find(|c| &c.account == account && &c.summary.id == chat)
            .ok_or_else(|| BackendError::not_found(format!("no chat {chat}")))?;
        c.summary.scroll_anchor = anchor.map(|(message, offset)| (message.clone(), offset));
        Ok(())
    }

    async fn mark_read(
        &self,
        account: &AccountId,
        chat: &ChatId,
        up_to: &MessageId,
    ) -> Result<(), BackendError> {
        self.check_account(account)?;
        let mut chats = self.chats.borrow_mut();
        let c = chats
            .iter_mut()
            .find(|c| &c.account == account && &c.summary.id == chat)
            .ok_or_else(|| BackendError::not_found(format!("no chat {chat}")))?;
        let read = c
            .messages
            .iter()
            .position(|m| &m.id == up_to)
            .ok_or_else(|| BackendError::not_found(format!("no message {up_to} in {chat}")))?;
        // What is still unread: messages from others after `up_to`. Never more than
        // before: reading older messages leaves newer read ones read.
        let after = c
            .messages
            .get(read.saturating_add(1)..)
            .unwrap_or_default()
            .iter()
            .filter(|m| !m.from_me)
            .count();
        let after = u32::try_from(after).unwrap_or(u32::MAX);
        c.summary.unread_count = c.summary.unread_count.min(after);
        let row = c.summary.clone();
        drop(chats);
        self.schedule(
            Duration::ZERO,
            Pending::Ready(Box::new(Update::ChatUpdated {
                account: account.clone(),
                chat: row,
            })),
        );
        Ok(())
    }

    /// Makes the bytes up (in `fake/media.rs`). The core runs one command at a time, so the
    /// fetch's `downloading` state is never pushed here: the UI keeps its placeholder
    /// until the answer, then gets `ready` (or `failed`) as `message_updated`.
    async fn load_attachment(
        &self,
        account: &AccountId,
        chat: &ChatId,
        message: &MessageId,
        attachment: &AttachmentId,
        variant: AttachmentVariant,
    ) -> Result<AttachmentBytes, BackendError> {
        self.check_account(account)?;
        if self.is_view_once(account, chat, message) {
            return Err(BackendError::not_allowed(
                "view-once media opens only with open_view_once",
            ));
        }
        let summary = self.attachment(account, chat, message, attachment)?;
        let sent = self.sent_files.borrow().get(attachment).cloned();
        if let Some(bytes) = sent {
            // A file we sent: its thumbnail is the picture itself, as the UI scales it.
            if variant == AttachmentVariant::Thumbnail && !summary.is_image() {
                return Err(BackendError::unsupported(format!(
                    "{attachment} is not an image, so it has no thumbnail"
                )));
            }
            tokio::time::sleep(DEMO_LOAD_DELAY).await;
            return Ok(bytes);
        }
        let media = demo_media(attachment.as_str())
            .ok_or_else(|| BackendError::not_found(format!("no demo bytes for {attachment}")))?;
        if variant == AttachmentVariant::Thumbnail && !summary.is_image() {
            return Err(BackendError::unsupported(format!(
                "{attachment} is not an image, so it has no thumbnail"
            )));
        }
        if summary.state == AttachmentState::Ready {
            tokio::time::sleep(DEMO_LOAD_DELAY).await;
        } else {
            tokio::time::sleep(DEMO_FETCH_DELAY).await;
            let fails = attachment.as_str() == DEMO_FAILS_ONCE
                && summary.state == AttachmentState::NotDownloaded;
            let state = if fails {
                AttachmentState::Failed
            } else {
                AttachmentState::Ready
            };
            self.set_attachment_state(account, chat, message, attachment, state);
            if fails {
                return Err(BackendError::new(format!(
                    "the download of {attachment} failed (the demo fails it once: try again)"
                )));
            }
        }
        Ok(media.bytes(variant))
    }

    /// The demo's video message answers with the UI's clip; any other attachment is
    /// refused as not a video.
    async fn load_video(
        &self,
        account: &AccountId,
        chat: &ChatId,
        message: &MessageId,
        attachment: &AttachmentId,
    ) -> Result<AttachmentBytes, BackendError> {
        self.check_account(account)?;
        let summary = self.attachment(account, chat, message, attachment)?;
        if !summary.content_type.starts_with("video/") {
            return Err(BackendError::unsupported(format!(
                "{attachment} is not a video"
            )));
        }
        self.load_attachment(account, chat, message, attachment, AttachmentVariant::Full)
            .await
    }

    /// The demo's video plays while it "downloads" (#238): its bytes arrive in
    /// ten pieces, 150 ms apart.
    async fn stream_video(
        &self,
        account: &AccountId,
        chat: &ChatId,
        message: &MessageId,
        attachment: &AttachmentId,
    ) -> Result<Option<crate::StreamedVideo>, BackendError> {
        let bytes = Backend::load_video(self, account, chat, message, attachment).await?;
        let feed = crate::media_server::VideoFeed::new(bytes.data.len());
        let filling = std::sync::Arc::clone(&feed);
        let data = bytes.data;
        let piece = data.len().div_ceil(DEMO_STREAM_PIECES).max(1);
        let spawned = std::thread::Builder::new()
            .name(String::from("lunfa-demo-stream"))
            .spawn(move || {
                for chunk in data.chunks(piece) {
                    std::thread::sleep(DEMO_STREAM_STEP);
                    if !filling.push(chunk) {
                        return;
                    }
                }
                filling.finish();
            });
        if spawned.is_err() {
            return Ok(None);
        }
        Ok(Some(crate::StreamedVideo {
            content_type: bytes.content_type,
            feed,
        }))
    }

    async fn catch_up(&self, seen: Option<CatchUp>) -> Result<CatchUp, BackendError> {
        self.check()?;
        match self.catch_up {
            CatchUpScript::NeverDrains => {
                if seen == Some(CatchUp::Draining) {
                    std::future::pending::<()>().await;
                }
                return Ok(match seen {
                    None => CatchUp::Connecting,
                    Some(_) => CatchUp::Draining,
                });
            }
            CatchUpScript::Demo if !self.catch_up_started.get() && seen.is_none() => {
                if self.connect_fails.replace(false) {
                    return Err(BackendError::new(
                        "could not reach Signal (the demo fails its first connection: press Retry)",
                    ));
                }
                self.catch_up_started.set(true);
                self.start_demo_connection();
            }
            CatchUpScript::Demo | CatchUpScript::FollowConnection => {}
        }
        // Cancellation safe: the connection only changes when a scheduled happening fires
        // in `next_update`, which the core polls first; this just waits for that time.
        loop {
            let stage = self.catch_up_stage();
            if Some(stage) != seen {
                return Ok(stage);
            }
            let due = self.queue.borrow().front().map(|(at, _)| *at);
            match due {
                Some(at) if at > Instant::now() => tokio::time::sleep_until(at).await,
                // Due now: let `next_update` fire it first.
                Some(_) => tokio::task::yield_now().await,
                None => std::future::pending::<()>().await,
            }
        }
    }

    async fn next_update(&self) -> Update {
        loop {
            let due = self.queue.borrow().front().map(|(at, _)| *at);
            let Some(at) = due else {
                // Nothing scheduled: a quiet fake never pushes anything.
                std::future::pending::<()>().await;
                continue;
            };
            // Cancellation safe: nothing changes until the sleep has finished.
            tokio::time::sleep_until(at).await;
            let Some((_, pending)) = self.queue.borrow_mut().pop_front() else {
                continue;
            };
            let mut updates = self.fire(pending).into_iter();
            let Some(first) = updates.next() else {
                continue;
            };
            // Hand the rest out next, in order, before anything scheduled later.
            for (i, rest) in updates.enumerate() {
                self.queue
                    .borrow_mut()
                    .insert(i, (Instant::now(), Pending::Ready(Box::new(rest))));
            }
            return first;
        }
    }
}

// ------------------------------------------------------------------ demo data

const ANA_LINES: &[(bool, &str)] = &[
    (false, "¿Llegaste bien?"),
    (true, "Sí, recién. El tren venía lleno"),
    (false, "Clásico de viernes 😅"),
    (true, "¿Mañana seguimos con lo del viaje?"),
    (
        false,
        "Dale. Miré pasajes a Bariloche y en marzo están más baratos",
    ),
    (true, "Pasame el link cuando puedas"),
    (false, "https://example.com/vuelos/bariloche-marzo"),
    (true, "Buenísimo, lo veo a la noche"),
    (
        false,
        "¿Vos te acordás cómo se llamaba la cabaña del año pasado?",
    ),
    (true, "Ni idea, era algo con «Lago». Lo busco en las fotos"),
    (false, "jajaja todas se llaman algo con Lago"),
    (
        true,
        "Ok, encontré: Cabañas Lago Escondido. Te paso el contacto",
    ),
];

const ANA_LONG: &str = "Te cuento cómo quedó: el martes fui a ver el departamento de Palermo y \
    la verdad que está muy bien. Tiene mucha luz, el balcón da a un pulmón de manzana y la \
    cocina está renovada. Lo malo es que el edificio no tiene ascensor y es un tercer piso.\n\n\
    El de Villa Crespo es más chico pero está a dos cuadras del subte. No sé, mañana te llamo \
    y lo charlamos con calma.";

const LIVE_LINES: &[&str] = &[
    "¿Estás?",
    "Te mandé un mail, fijate cuando puedas",
    "Llego en 10",
    "jajaja no puedo más",
    "¿Quién lleva el carbón?",
    "Mañana a las 9 entonces 👍",
    "Che, ¿viste el partido?",
    "Perfecto, gracias!",
];

const REACTION_EMOJI: &[&str] = &["❤️", "😂", "👍", "🔥"];
const REPLY_LINES: &[&str] = &["Dale 👍", "jaja sí", "Ahí te contesto", "Buenísimo", "Ok!"];

/// The demo's one-to-one chat id for a person: `chat-` and their name in plain lower-case
/// letters ("Martín" is `chat-martin`), whether or not that chat exists.
/// A demo person's one-to-one chat: the one they have, else the id a new one gets.
fn person_chat(chats: &[&FakeChat], name: &str) -> ChatId {
    chats
        .iter()
        .find(|c| c.summary.kind == ChatKind::Direct && c.people == [name])
        .map_or_else(|| demo_person_chat(name), |c| c.summary.id.clone())
}

fn demo_person_chat(name: &str) -> ChatId {
    let plain: String = name
        .chars()
        .map(|c| match c {
            'á' | 'Á' => 'a',
            'é' | 'É' => 'e',
            'í' | 'Í' => 'i',
            'ó' | 'Ó' => 'o',
            'ú' | 'Ú' | 'ü' => 'u',
            'ñ' | 'Ñ' => 'n',
            other => other.to_ascii_lowercase(),
        })
        .filter(char::is_ascii_alphanumeric)
        .collect();
    ChatId::new_unchecked(&format!("chat-{plain}"))
}

/// A demo chat's row after its messages changed: its newest message and time.
fn refresh_row(chat: &mut FakeChat) {
    if let Some(last) = chat.messages.last() {
        chat.summary.last_message_preview = Some(crate::chat::with_mention_names(
            &last.text,
            &last.extras.mentions,
        ));
        chat.summary.last_activity_ms = last.sent_at_ms;
    } else {
        chat.summary.last_message_preview = None;
    }
}

pub(crate) fn summary(id: &str, kind: ChatKind, title: &str) -> ChatSummary {
    ChatSummary {
        id: ChatId::new_unchecked(id),
        kind,
        title: title.to_owned(),
        last_message_preview: None,
        last_activity_ms: 0,
        unread_count: 0,
        muted_until_ms: None,
        draft: None,
        scroll_anchor: None,
        request: false,
        blocked: false,
        expire_timer_s: None,
        send_blocked: None,
        local_only: false,
    }
}

#[derive(Debug)]
struct ChatBuilder {
    chat: FakeChat,
}

impl ChatBuilder {
    fn new(account: &AccountId, summary: ChatSummary, people: &[&'static str]) -> Self {
        Self {
            chat: FakeChat {
                account: account.clone(),
                summary,
                messages: Vec::new(),
                people: people.to_vec(),
            },
        }
    }

    fn say(mut self, from: Option<&'static str>, text: &str, at_ms: u64) -> Self {
        let n = self.chat.messages.len();
        let message = Message {
            id: MessageId::new_unchecked(&format!("{}-{n:04}", self.chat.summary.id)),
            chat: self.chat.summary.id.clone(),
            from_me: from.is_none(),
            sender_name: from.map(str::to_owned),
            text: text.to_owned(),
            sent_at_ms: at_ms,
            status: from.is_none().then_some(MessageStatus::Read),
            attachments: Vec::new(),
            extras: MessageExtras::default(),
        };
        touch(&mut self.chat.summary, &message);
        self.chat.messages.push(message);
        self
    }

    /// Adds demo attachments to the last message said.
    fn attach(mut self, ids: &[&str]) -> Self {
        let Some(message) = self.chat.messages.last_mut() else {
            return self;
        };
        message.attachments = ids
            .iter()
            .filter_map(|id| demo_media(id).map(|media| media.summary(id)))
            .collect();
        touch(&mut self.chat.summary, message);
        self
    }

    /// Adds a centred line (a group change or a call) written by the core.
    fn event(self, kind: MessageKind, text: &str, at_ms: u64) -> Self {
        let mut this = self.say(Some(""), text, at_ms);
        if let Some(message) = this.chat.messages.last_mut() {
            message.sender_name = None;
            message.extras.kind = kind;
        }
        this
    }

    /// Changes the extras of the last message said.
    fn with(mut self, change: impl FnOnce(&mut Message)) -> Self {
        if let Some(message) = self.chat.messages.last_mut() {
            change(message);
        }
        self
    }

    /// The id of the message `back` places before the last one (0 is the last).
    fn id_back(&self, back: usize) -> Option<MessageId> {
        let messages = &self.chat.messages;
        let index = messages.len().checked_sub(back + 1)?;
        messages.get(index).map(|m| m.id.clone())
    }

    fn unread(mut self, count: u32) -> Self {
        self.chat.summary.unread_count = count;
        self
    }

    fn build(self) -> FakeChat {
        self.chat
    }
}

fn reaction(emoji: &str, from: Option<&str>, at_ms: u64) -> Reaction {
    Reaction {
        emoji: emoji.to_owned(),
        from_me: from.is_none(),
        sender_name: from.map(str::to_owned),
        sent_at_ms: at_ms,
    }
}

/// The second demo account's chats. Their ids differ from the first account's, so the
/// demo can find a chat by id alone.
/// The chats a demo history import brings to a newly linked `account`: the second demo
/// account's, under ids of its own.
fn imported_chats(account: &AccountId, now: u64) -> Vec<FakeChat> {
    let mut chats = second_account_chats(account, now);
    for c in &mut chats {
        c.summary.id = ChatId::new_unchecked(&format!("{account}-{}", c.summary.id));
        for m in &mut c.messages {
            m.chat = c.summary.id.clone();
            m.id = MessageId::new_unchecked(&format!("{account}-{}", m.id));
        }
        // Quiet: an import brings no new messages to answer.
        c.people.clear();
    }
    chats
}

fn second_account_chats(account: &AccountId, now: u64) -> Vec<FakeChat> {
    let ago = |minutes: u64| now.saturating_sub(minutes.saturating_mul(MINUTE_MS));
    let notes = ChatBuilder::new(
        account,
        summary("two-note-to-self", ChatKind::NoteToSelf, "Note to Self"),
        &[],
    )
    .say(None, "Pagar la cuota del club", ago(60 * 30))
    .build();
    let lucas = ChatBuilder::new(
        account,
        summary("two-lucas", ChatKind::Direct, "Lucas"),
        &["Lucas"],
    )
    .say(None, "¿Venís el sábado?", ago(90))
    .say(Some("Lucas"), "Sí, llevo la pelota", ago(40))
    .say(Some("Lucas"), "¿A qué hora era?", ago(38))
    .say(Some("Lucas"), "Avisame así le digo a Tomi", ago(12))
    .unread(3)
    .build();
    let futbol = ChatBuilder::new(
        account,
        // Muted for good, so the UI has a muted chat to draw (#70), and only admins may
        // send (#255), so it has a closed composer to draw too.
        ChatSummary {
            muted_until_ms: Some(crate::chat::MUTED_FOREVER_MS),
            send_blocked: Some(crate::chat::SendBlocked::AdminsOnly),
            ..summary("two-futbol", ChatKind::Group, "Fútbol de los sábados")
        },
        &["Lucas", "Tomi", "Nacho"],
    )
    .say(Some("Nacho"), "Cancha reservada para las 10", ago(60 * 5))
    .say(Some("Tomi"), "Voy", ago(60 * 4))
    .say(Some("Lucas"), "Yo también", ago(60 * 4 - 2))
    .say(Some("Nacho"), "Faltan dos para completar", ago(25))
    .say(Some("Tomi"), "Le pregunto a mi primo", ago(8))
    .unread(5)
    .build();
    vec![notes, lucas, futbol]
}

fn demo_chats(account: &AccountId, now: u64) -> Vec<FakeChat> {
    let ago = |minutes: u64| now.saturating_sub(minutes.saturating_mul(MINUTE_MS));

    let notes = ChatBuilder::new(
        account,
        summary("note-to-self", ChatKind::NoteToSelf, "Note to Self"),
        &[],
    )
    .say(None, "Comprar yerba", ago(60 * 26))
    .say(None, "Turno dentista: jueves 10:30", ago(60 * 25))
    .say(
        None,
        "Ideas Lunfa: modo compacto, atajos de teclado",
        ago(60 * 3),
    )
    .build();

    // 300 messages, seven minutes apart, ending ten minutes ago: for scrolling.
    let mut ana = ChatBuilder::new(
        account,
        summary(DEMO_EXAMPLE_CHAT, ChatKind::Direct, "Ana"),
        &["Ana"],
    );
    for i in 0..300_u64 {
        let at = ago(10 + (299 - i) * 7);
        let line = pick(ANA_LINES, i).copied().unwrap_or((false, "hola"));
        let text = if i % 50 == 25 { ANA_LONG } else { line.1 };
        ana = ana.say(if line.0 { None } else { Some("Ana") }, text, at);
    }
    let ana = ana.build();

    let martin = ChatBuilder::new(
        account,
        summary("chat-martin", ChatKind::Direct, "Martín"),
        &["Martín"],
    )
    .say(None, "¿Pudiste ver el PR?", ago(95))
    .say(Some("Martín"), "Sí, dejé un par de comentarios", ago(80))
    .say(None, "Gracias, los miro ahora", ago(79))
    .say(Some("Martín"), "Otra cosa: ¿el viernes hay asado?", ago(4))
    .say(Some("Martín"), "Si hay, llevo el vino 🍷", ago(3))
    .unread(2)
    .build();

    // Every kind of message (#32): group changes, a call, reactions, a reply, an edit, a
    // delete and mentions. The newest three stay plain, so the chat list looks as before.
    let mut asado = ChatBuilder::new(
        account,
        summary("group-asado", ChatKind::Group, "Asado del domingo"),
        &["Ana", "Martín", "Lucía"],
    )
    .event(
        MessageKind::GroupUpdate,
        "Lucía created the group",
        ago(300),
    )
    .event(
        MessageKind::GroupUpdate,
        "Lucía added Ana, Martín and you",
        ago(299),
    )
    .say(
        Some("Lucía"),
        "¿Confirmamos para el domingo a las 13?",
        ago(240),
    );
    let question = asado.id_back(0);
    asado = asado
        .say(None, "Yo voy", ago(235))
        .with(|m| {
            m.extras.reactions = vec![
                reaction("👍", Some("Lucía"), ago(234)),
                reaction("🎉", Some("Martín"), ago(233)),
            ];
            // It missed Ana (#255): the UI's "Sent to 2 of 3" line and retry.
            m.extras.group_delivery = Some(GroupDelivery {
                sent: 2,
                total: 3,
                failed: vec![DeliveryMiss {
                    recipient: ChatId::new_unchecked(DEMO_EXAMPLE_CHAT),
                    name: "Ana".to_owned(),
                }],
            });
        })
        .say(Some("Martín"), "Voy, llevo el vino", ago(200))
        .with(|m| {
            m.extras.quote = Some(Quote {
                message: question,
                from_me: false,
                sender_name: Some("Lucía".to_owned()),
                text: "¿Confirmamos para el domingo a las 13?".to_owned(),
                has_attachments: false,
            });
            m.extras.reactions = vec![reaction("🍷", None, ago(199))];
        })
        .event(MessageKind::Call, "Martín started a group call", ago(120))
        // Still running (#32): the live demo ends it soon after start.
        .with(|m| m.extras.call_active = true)
        .say(Some("Ana"), "Yo llevo ensalada y postre", ago(30))
        .with(|m| m.extras.edited_at_ms = Some(ago(29)))
        .say(Some("Martín"), "", ago(27))
        .with(|m| m.extras.deleted = true)
        // U+FFFC is where Signal puts a mention; the range covers it.
        .say(Some("Lucía"), "\u{FFFC} ¿vos tenés parrilla portátil?", ago(25))
        .with(|m| {
            m.extras.mentions = vec![Mention {
                start: 0,
                length: 1,
                name: "You".to_owned(),
                is_me: true,
                recipient: None,
            }];
        })
        .say(Some("Martín"), "La mía está rota 😬", ago(24))
        .say(Some("Ana"), "Pregunto en casa", ago(20))
        .say(Some("Lucía"), "Genial, ¡gracias!", ago(19));
    let asado = asado.unread(4).build();

    // The attachments (#61), two days back, so the chat list keeps its order.
    let sofia = ChatBuilder::new(
        account,
        summary(DEMO_ATTACHMENT_CHAT, ChatKind::Direct, "Sofía"),
        &["Sofía"],
    )
    .say(
        Some("Sofía"),
        "Mirá el atardecer en la costanera",
        ago(60 * 50),
    )
    .attach(&[DEMO_ATTACHMENT])
    .say(None, "¡Qué lindo!", ago(60 * 50 - 2))
    .say(Some("Sofía"), "", ago(60 * 49))
    .attach(&["sofia-tower", DEMO_NO_SIZE])
    .say(Some("Sofía"), "La receta que te dije", ago(60 * 48 + 30))
    .attach(&["sofia-receta"])
    .say(Some("Sofía"), "", ago(60 * 48 + 20))
    .attach(&["sofia-voice"])
    .say(Some("Sofía"), "", ago(60 * 48 + 10))
    .attach(&["sofia-plaza"])
    .with(|m| m.extras.view_once = true)
    .say(Some("Sofía"), "Mirá las olas", ago(60 * 48 + 10))
    .attach(&[DEMO_VIDEO_ATTACHMENT])
    .say(None, "La vista desde el cerro", ago(60 * 48))
    .attach(&[DEMO_FAILS_ONCE])
    .say(Some("Sofía"), "", ago(60 * 47 + 50))
    .attach(&[DEMO_GIF_ATTACHMENT])
    .build();

    // A message request (#208), from someone we never wrote to.
    let diego = ChatBuilder::new(
        account,
        ChatSummary {
            request: true,
            ..summary(DEMO_REQUEST_CHAT, ChatKind::Direct, "Diego")
        },
        &["Diego"],
    )
    .say(
        Some("Diego"),
        "Hola, ¿sos el del aviso de la bici?",
        ago(60 * 6),
    )
    .unread(1)
    .build();

    vec![notes, ana, martin, asado, sofia, diego]
}

/// What a demo attachment is made of.
#[derive(Debug, Clone, Copy)]
enum Media {
    Picture(media::Picture),
    Voice {
        ms: u32,
    },
    File {
        name: &'static str,
        text: &'static str,
    },
    /// The demo clip.
    Video,
}

const RECETA: &str = "Empanadas salteñas (12)\n\n\
    - 500 g de carne cortada a cuchillo\n\
    - 2 cebollas, 1 morrón, 2 papas chicas\n\
    - comino, pimentón, ají molido\n\
    - 12 tapas, 2 huevos duros, aceitunas\n\n\
    Horno fuerte, 15 minutos. ¡No te olvides del repulgue!\n";

/// The demo attachments: three pictures of different shapes, a very wide one, a file
/// and a voice note.
fn demo_media(id: &str) -> Option<Media> {
    let picture = |width, height, palette| {
        Some(Media::Picture(media::Picture {
            width,
            height,
            palette,
        }))
    };
    match id {
        DEMO_ATTACHMENT => picture(
            480,
            320,
            [[40, 52, 120], [250, 150, 90], [30, 60, 70], [255, 220, 120]],
        ),
        "sofia-tower" => picture(
            240,
            400,
            [
                [90, 160, 230],
                [200, 230, 250],
                [90, 90, 80],
                [255, 250, 210],
            ],
        ),
        "sofia-plaza" => picture(
            320,
            320,
            [
                [120, 190, 240],
                [220, 240, 255],
                [70, 140, 60],
                [255, 240, 150],
            ],
        ),
        DEMO_FAILS_ONCE => picture(
            640,
            160,
            [
                [60, 110, 180],
                [180, 210, 230],
                [110, 100, 80],
                [255, 245, 200],
            ],
        ),
        "sofia-receta" => Some(Media::File {
            name: "receta-empanadas.txt",
            text: RECETA,
        }),
        "sofia-voice" => Some(Media::Voice { ms: 3_500 }),
        DEMO_VIDEO_ATTACHMENT | DEMO_GIF_ATTACHMENT => Some(Media::Video),
        _ => None,
    }
}

impl Media {
    /// How the timeline sees it, before any download.
    fn summary(self, id: &str) -> AttachmentSummary {
        let (content_type, size_bytes) = match self {
            Self::Picture(p) => ("image/png", p.png_len()),
            Self::Voice { ms } => ("audio/wav", media::wav_len(ms)),
            Self::File { text, .. } => ("text/plain", u64::try_from(text.len()).unwrap_or(0)),
            Self::Video => ("video/mp4", u64::try_from(DEMO_CLIP.len()).unwrap_or(0)),
        };
        let picture = match self {
            Self::Picture(p) => Some(p),
            _ => None,
        };
        let (width, height) = match self {
            Self::Video => (Some(320), Some(240)),
            _ => (
                picture.filter(|_| id != DEMO_NO_SIZE).map(|p| p.width),
                picture.filter(|_| id != DEMO_NO_SIZE).map(|p| p.height),
            ),
        };
        AttachmentSummary {
            id: AttachmentId::new_unchecked(id),
            content_type: content_type.to_owned(),
            size_bytes,
            width,
            height,
            blurhash: picture.map(|p| p.blurhash()),
            file_name: match self {
                Self::File { name, .. } => Some(name.to_owned()),
                _ => None,
            },
            voice_note: matches!(self, Self::Voice { .. }),
            gif: id == DEMO_GIF_ATTACHMENT,
            state: AttachmentState::NotDownloaded,
        }
    }

    /// The bytes. A thumbnail is only asked of a picture (the caller checks).
    fn bytes(self, variant: AttachmentVariant) -> AttachmentBytes {
        let (content_type, data) = match (self, variant) {
            (Self::Picture(p), AttachmentVariant::Thumbnail) => {
                ("image/png", p.png(DEMO_THUMBNAIL_PX))
            }
            (Self::Picture(p), AttachmentVariant::Full) => ("image/png", p.png(u32::MAX)),
            (Self::Voice { ms }, _) => ("audio/wav", media::wav(ms)),
            (Self::File { text, .. }, _) => ("text/plain", text.as_bytes().to_vec()),
            (Self::Video, _) => ("video/mp4", DEMO_CLIP.to_vec()),
        };
        AttachmentBytes {
            content_type: content_type.to_owned(),
            data,
        }
    }
}

/// A PNG's, GIF's or JPEG's size in pixels, read from its header, so pictures sent in
/// the demo keep their shape (the real backend decodes them). `None` for anything else.
fn picture_size(data: &[u8]) -> Option<(u32, u32)> {
    let be16 = |at: usize| {
        Some(u32::from(u16::from_be_bytes([
            *data.get(at)?,
            *data.get(at + 1)?,
        ])))
    };
    let be32 = |at: usize| Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?));
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some((be32(16)?, be32(20)?));
    }
    if data.starts_with(b"GIF8") {
        let le16 = |at: usize| {
            Some(u32::from(u16::from_le_bytes([
                *data.get(at)?,
                *data.get(at + 1)?,
            ])))
        };
        return Some((le16(6)?, le16(8)?));
    }
    if !data.starts_with(&[0xff, 0xd8]) {
        return None;
    }
    // JPEG: walk the segments to the first start-of-frame.
    let mut at = 2;
    while *data.get(at)? == 0xff {
        let marker = *data.get(at + 1)?;
        let len = usize::try_from(be16(at + 2)?).ok()?;
        if matches!(marker, 0xc0..=0xcf) && !matches!(marker, 0xc4 | 0xc8 | 0xcc) {
            return Some((be16(at + 7)?, be16(at + 5)?));
        }
        at = at.checked_add(2)?.checked_add(len)?;
    }
    None
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_picture_s_size_is_read_from_its_header() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend_from_slice(&320_u32.to_be_bytes());
        png.extend_from_slice(&200_u32.to_be_bytes());
        assert_eq!(super::picture_size(&png), Some((320, 200)));
        let gif = b"GIF89a\x40\x01\xc8\x00";
        assert_eq!(super::picture_size(gif), Some((320, 200)));
        // SOI, an APP0 of 2 bytes, then SOF0: precision, height 200, width 320.
        let jpeg = [
            0xff, 0xd8, 0xff, 0xe0, 0, 2, 0xff, 0xc0, 0, 17, 8, 0, 200, 1, 64, 3,
        ];
        assert_eq!(super::picture_size(&jpeg), Some((320, 200)));
        assert_eq!(super::picture_size(b"hola"), None);
    }

    use super::*;

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap()
    }

    fn account() -> AccountId {
        AccountId::try_from(DEMO_ACCOUNT).unwrap()
    }

    fn chat(id: &str) -> ChatId {
        ChatId::try_from(id).unwrap()
    }

    #[test]
    fn built_in_ids_are_valid() {
        assert!(AccountId::try_from(DEMO_ACCOUNT).is_ok());
        assert!(ChatId::try_from(DEMO_EXAMPLE_CHAT).is_ok());
        for c in demo_chats(&account(), DEMO_STATIC_NOW_MS) {
            assert!(ChatId::try_from(c.summary.id.as_str()).is_ok());
            for m in &c.messages {
                assert!(MessageId::try_from(m.id.as_str()).is_ok(), "{}", m.id);
            }
        }
    }

    #[test]
    fn chats_come_most_recent_first() {
        let fake = FakeBackend::demo_static();
        let chats = rt().block_on(fake.chats(&account())).unwrap();
        let titles: Vec<_> = chats.iter().map(|c| c.title.as_str()).collect();
        assert_eq!(
            titles,
            [
                "Martín",
                "Ana",
                "Asado del domingo",
                "Note to Self",
                "Diego",
                "Sofía"
            ]
        );
        assert!(
            chats
                .windows(2)
                .all(|w| w[0].last_activity_ms >= w[1].last_activity_ms)
        );
    }

    #[test]
    fn paging_walks_back_through_history_without_gaps() {
        let fake = FakeBackend::demo_static();
        let rt = rt();
        let ana = chat(DEMO_EXAMPLE_CHAT);
        let mut before: Option<MessageId> = None;
        let mut seen = Vec::new();
        loop {
            let page = rt
                .block_on(fake.messages(&account(), &ana, before.as_ref(), 64))
                .unwrap();
            assert!(
                page.messages
                    .windows(2)
                    .all(|w| w[0].sent_at_ms <= w[1].sent_at_ms)
            );
            let mut ids: Vec<_> = page.messages.iter().map(|m| m.id.clone()).collect();
            ids.append(&mut seen);
            seen = ids;
            if !page.has_more {
                break;
            }
            before = page.messages.first().map(|m| m.id.clone());
        }
        assert_eq!(seen.len(), 300);
        let unique: std::collections::HashSet<_> = seen.iter().collect();
        assert_eq!(unique.len(), 300);
    }

    #[test]
    fn unknown_things_are_not_found() {
        let fake = FakeBackend::demo_static();
        let rt = rt();
        let nobody = AccountId::try_from("nobody").unwrap();
        let err = rt.block_on(fake.chats(&nobody)).unwrap_err();
        assert_eq!(err.kind, crate::BackendErrorKind::NotFound);
        let err = rt
            .block_on(fake.messages(&account(), &chat("chat-x"), None, 10))
            .unwrap_err();
        assert_eq!(err.kind, crate::BackendErrorKind::NotFound);
    }

    #[test]
    fn sending_updates_the_chat_row_at_once() {
        let fake = FakeBackend::demo_static();
        let rt = rt();
        let sofia = chat("chat-sofia");
        let sent = rt
            .block_on(fake.send_text(&account(), &sofia, "hola"))
            .unwrap();
        assert!(sent.from_me);
        assert_eq!(sent.status, Some(MessageStatus::Sent));
        let update = rt.block_on(fake.next_update());
        let Update::ChatUpdated { chat, .. } = update else {
            panic!("{update:?}");
        };
        assert_eq!(chat.last_message_preview.as_deref(), Some("hola"));
    }

    #[test]
    fn a_file_send_pushes_its_upload_progress_before_it_is_sent() {
        let fake = FakeBackend::demo_static();
        let rt = rt();
        let sofia = chat("chat-sofia");
        let file = |n: usize| OutgoingFile {
            file_name: format!("notes-{n}.txt"),
            content_type: "text/plain".to_owned(),
            data: vec![b'a'; 1_000 * n],
            voice_note: false,
        };
        let sent = rt
            .block_on(fake.send_files(&account(), &sofia, "", vec![file(1), file(2)], None))
            .unwrap();
        assert_eq!(sent.status, Some(MessageStatus::Sending));
        let mut seen = Vec::new();
        loop {
            match rt.block_on(fake.next_update()) {
                Update::UploadProgress {
                    message,
                    sent_bytes,
                    total_bytes,
                    ..
                } => {
                    assert_eq!(message, sent.id);
                    assert_eq!(total_bytes, 3_000);
                    seen.push(sent_bytes);
                }
                Update::MessageUpdated { message, .. } => {
                    assert_eq!(message.status, Some(MessageStatus::Sent));
                    break;
                }
                Update::ChatUpdated { .. } => {}
                other => panic!("unexpected {other:?}"),
            }
        }
        assert_eq!(seen, [750, 1_500, 2_250, 3_000]);
    }

    #[test]
    fn mark_read_clears_what_was_read_and_pushes_the_row() {
        let fake = FakeBackend::demo_static();
        let rt = rt();
        let martin = chat("chat-martin");
        let unread = |fake: &FakeBackend| {
            rt.block_on(fake.chats(&account()))
                .unwrap()
                .into_iter()
                .find(|c| c.id == martin)
                .unwrap()
                .unread_count
        };
        assert_eq!(unread(&fake), 2);

        // Up to the first of the two unread: one is left.
        let id = |n: &str| MessageId::try_from(n).unwrap();
        rt.block_on(fake.mark_read(&account(), &martin, &id("chat-martin-0003")))
            .unwrap();
        let Update::ChatUpdated { chat: row, .. } = rt.block_on(fake.next_update()) else {
            panic!("expected the chat row");
        };
        assert_eq!(row.unread_count, 1);

        // Reading something older never makes messages unread again.
        rt.block_on(fake.mark_read(&account(), &martin, &id("chat-martin-0000")))
            .unwrap();
        assert_eq!(unread(&fake), 1);

        rt.block_on(fake.mark_read(&account(), &martin, &id("chat-martin-0004")))
            .unwrap();
        assert_eq!(unread(&fake), 0);
    }

    #[test]
    fn mark_read_of_unknown_things_is_not_found() {
        let fake = FakeBackend::demo_static();
        let rt = rt();
        let id = MessageId::try_from("chat-martin-0004").unwrap();
        for (chat_id, message) in [("chat-nope", id.clone()), ("chat-sofia", id)] {
            let err = rt
                .block_on(fake.mark_read(&account(), &chat(chat_id), &message))
                .unwrap_err();
            assert_eq!(err.kind, crate::BackendErrorKind::NotFound, "{chat_id}");
        }
    }

    #[test]
    fn the_demo_group_call_runs_until_it_ends() {
        let rt = rt();
        let fake = FakeBackend::demo_static();
        let call = |fake: &FakeBackend| {
            rt.block_on(fake.messages(&account(), &chat(DEMO_CALL_CHAT), None, 50))
                .unwrap()
                .messages
                .into_iter()
                .find(|m| m.extras.kind == MessageKind::Call)
                .unwrap()
        };
        assert!(call(&fake).extras.call_active);
        let updates = fake.fire(Pending::CallEnds {
            chat: chat(DEMO_CALL_CHAT),
        });
        let [Update::MessageUpdated { message, .. }] = updates.as_slice() else {
            panic!("one update: {updates:?}");
        };
        assert!(!message.extras.call_active);
        assert!(message.extras.call_ended_at_ms.is_some());
        assert!(message.text.starts_with("Group call, "), "{}", message.text);
        assert_eq!(call(&fake).text, message.text);
        assert!(
            fake.fire(Pending::CallEnds {
                chat: chat(DEMO_CALL_CHAT),
            })
            .is_empty(),
            "it ends once"
        );
    }

    #[test]
    fn the_group_shows_every_kind_of_message_and_keeps_its_plain_tail() {
        let rt = rt();
        let fake = FakeBackend::demo_static();
        let page = rt
            .block_on(fake.messages(&account(), &chat("group-asado"), None, 50))
            .unwrap();
        let all = &page.messages;
        let has = |f: &dyn Fn(&Message) -> bool| all.iter().any(f);
        assert!(has(
            &|m| m.extras.kind == MessageKind::GroupUpdate && m.sender_name.is_none()
        ));
        assert!(has(&|m| m.extras.kind == MessageKind::Call));
        assert!(has(&|m| m.extras.reactions.len() == 2));
        assert!(has(&|m| m.extras.edited_at_ms.is_some()));
        assert!(has(&|m| m.extras.deleted && m.text.is_empty()));
        assert!(has(&|m| m.extras.mentions.iter().any(|x| x.is_me)));
        let reply = all.iter().find(|m| m.extras.quote.is_some()).unwrap();
        let quoted = reply
            .extras
            .quote
            .as_ref()
            .unwrap()
            .message
            .clone()
            .unwrap();
        assert!(
            all.iter().any(|m| m.id == quoted),
            "the quote points into the chat"
        );
        let tail = &all[all.len() - 3..];
        assert!(tail.iter().all(|m| m.extras == MessageExtras::default()));
    }

    #[test]
    fn live_demo_ticks_reacts_then_replies_then_keeps_talking() {
        let rt = rt();
        let fake = rt.block_on(async { FakeBackend::demo() });
        let martin = chat("chat-martin");
        let sent = rt
            .block_on(fake.send_text(&account(), &martin, "dale"))
            .unwrap();
        let mut kinds = Vec::new();
        for _ in 0..10 {
            let update = rt.block_on(fake.next_update());
            kinds.push(match &update {
                Update::ChatUpdated { .. } => "chat".to_owned(),
                Update::MessageUpdated { message, .. } => {
                    assert_eq!(message.id, sent.id);
                    match message.extras.reactions.as_slice() {
                        [] => format!("{:?}", message.status.unwrap()),
                        [reaction] => {
                            assert!(!reaction.from_me);
                            assert_eq!(reaction.sender_name.as_deref(), Some("Martín"));
                            "reaction".to_owned()
                        }
                        more => panic!("one reaction expected: {more:?}"),
                    }
                }
                Update::MessageAdded { message, .. } => {
                    assert!(!message.from_me);
                    "added".to_owned()
                }
                Update::ConnectionState { .. } => "connection".to_owned(),
                Update::HistoryImport { .. } => "history".to_owned(),
                Update::BackupImport { .. } => "backup".to_owned(),
                Update::BackupCreate { .. } => "backup made".to_owned(),
                Update::AccountUpdated { .. } => "account".to_owned(),
                Update::MessageRemoved { .. } => "removed".to_owned(),
                Update::ChatRemoved { .. } => "chat removed".to_owned(),
                Update::Typing { typing, name, .. } => {
                    assert_eq!(name.as_deref(), Some("Martín"));
                    if *typing { "typing" } else { "stopped" }.to_owned()
                }
                Update::UploadProgress { .. } => "upload".to_owned(),
            });
        }
        assert_eq!(
            kinds,
            [
                "chat",
                "Delivered",
                "Read",
                "typing",
                "reaction",
                "stopped",
                "added",
                "chat",
                "added",
                "chat"
            ],
            "ticks, typing and a reaction, the reply, then the next live message"
        );
    }

    fn attachment_args() -> (ChatId, MessageId, AttachmentId) {
        (
            chat(DEMO_ATTACHMENT_CHAT),
            MessageId::try_from(DEMO_ATTACHMENT_MESSAGE).unwrap(),
            AttachmentId::try_from(DEMO_ATTACHMENT).unwrap(),
        )
    }

    #[test]
    fn the_demo_has_pictures_of_several_shapes_a_file_and_a_voice_note() {
        let fake = FakeBackend::demo_static();
        let page = rt()
            .block_on(fake.messages(&account(), &chat(DEMO_ATTACHMENT_CHAT), None, 50))
            .unwrap();
        let all: Vec<_> = page.messages.iter().flat_map(|m| &m.attachments).collect();
        let shapes: std::collections::HashSet<_> = all
            .iter()
            .filter(|a| a.is_image())
            .map(|a| a.width.zip(a.height).map(|(w, h)| w.cmp(&h)))
            .collect();
        assert_eq!(shapes.len(), 3, "landscape, portrait, and one with no size");
        assert!(shapes.contains(&None));
        assert!(all.iter().any(|a| a.voice_note && a.file_name.is_none()));
        assert!(all.iter().any(|a| !a.is_image() && a.file_name.is_some()));
        assert!(
            all.iter()
                .filter(|a| a.is_image())
                .all(|a| a.file_name.is_none())
        );
        assert!(
            all.iter()
                .all(|a| a.state == AttachmentState::NotDownloaded)
        );
        for a in all {
            assert!(AttachmentId::try_from(a.id.as_str()).is_ok());
            let bytes = demo_media(a.id.as_str())
                .unwrap()
                .bytes(AttachmentVariant::Full);
            assert_eq!(
                u64::try_from(bytes.data.len()).unwrap(),
                a.size_bytes,
                "{}",
                a.id
            );
            assert_eq!(bytes.content_type, a.content_type);
        }
    }

    #[test]
    fn a_first_load_waits_for_the_fetch_then_pushes_ready() {
        let fake = FakeBackend::demo_static();
        let rt = rt();
        let (sofia, message, picture) = attachment_args();
        let started = rt.block_on(async { Instant::now() });
        let thumb = rt
            .block_on(fake.load_attachment(
                &account(),
                &sofia,
                &message,
                &picture,
                AttachmentVariant::Thumbnail,
            ))
            .unwrap();
        assert!(rt.block_on(async { Instant::now() }) - started >= DEMO_FETCH_DELAY);
        assert_eq!(thumb.content_type, "image/png");
        assert_eq!(
            thumb.data.get(16..24),
            Some(&[0, 0, 0, 160, 0, 0, 0, 106][..])
        );
        let Update::MessageUpdated { message: m, .. } = rt.block_on(fake.next_update()) else {
            panic!("expected the message's new state");
        };
        assert_eq!(m.attachments[0].state, AttachmentState::Ready);

        let full = rt
            .block_on(fake.load_attachment(
                &account(),
                &sofia,
                &message,
                &picture,
                AttachmentVariant::Full,
            ))
            .unwrap();
        assert_eq!(
            u64::try_from(full.data.len()).unwrap(),
            m.attachments[0].size_bytes
        );
    }

    #[test]
    fn the_panorama_fails_once_then_loads() {
        let fake = FakeBackend::demo_static();
        let rt = rt();
        let sofia = chat(DEMO_ATTACHMENT_CHAT);
        let message = MessageId::try_from("chat-sofia-0007").unwrap();
        let panorama = AttachmentId::try_from(DEMO_FAILS_ONCE).unwrap();
        let load = || {
            rt.block_on(fake.load_attachment(
                &account(),
                &sofia,
                &message,
                &panorama,
                AttachmentVariant::Full,
            ))
        };
        let state = || match rt.block_on(fake.next_update()) {
            Update::MessageUpdated { message, .. } => message.attachments[0].state,
            other => panic!("{other:?}"),
        };
        assert_eq!(load().unwrap_err().kind, crate::BackendErrorKind::Failed);
        assert_eq!(state(), AttachmentState::Failed);
        assert!(load().is_ok());
        assert_eq!(state(), AttachmentState::Ready);
    }

    #[test]
    fn attachments_that_do_not_fit_are_refused() {
        let fake = FakeBackend::demo_static();
        let rt = rt();
        let sofia = chat(DEMO_ATTACHMENT_CHAT);
        let voice = (
            MessageId::try_from("chat-sofia-0004").unwrap(),
            AttachmentId::try_from("sofia-voice").unwrap(),
        );
        let err = rt
            .block_on(fake.load_attachment(
                &account(),
                &sofia,
                &voice.0,
                &voice.1,
                AttachmentVariant::Thumbnail,
            ))
            .unwrap_err();
        assert_eq!(err.kind, crate::BackendErrorKind::Unsupported);
        let (_, message, _) = attachment_args();
        let nothing = AttachmentId::try_from("sofia-voice").unwrap();
        let err = rt
            .block_on(fake.load_attachment(
                &account(),
                &sofia,
                &message,
                &nothing,
                AttachmentVariant::Full,
            ))
            .unwrap_err();
        assert_eq!(err.kind, crate::BackendErrorKind::NotFound, "wrong message");
    }

    #[test]
    fn previews_are_short_single_lines() {
        assert_eq!(preview("hola"), "hola");
        assert_eq!(preview("uno\ndos"), "uno…");
        assert_eq!(preview(&"a".repeat(100)).chars().count(), PREVIEW_CHARS + 1);
    }

    #[test]
    fn the_two_account_demo_keeps_each_account_s_chats_apart() {
        let fake = FakeBackend::demo_static_two_accounts();
        let rt = rt();
        let accounts = rt.block_on(fake.accounts()).unwrap();
        assert_eq!(accounts.len(), 2);
        let second = AccountId::try_from(DEMO_SECOND_ACCOUNT).unwrap();
        let first = rt.block_on(fake.chats(&account())).unwrap();
        let theirs = rt.block_on(fake.chats(&second)).unwrap();
        assert_eq!(theirs.len(), 3);
        assert!(theirs.iter().all(|c| !first.iter().any(|f| f.id == c.id)));
        assert_eq!(
            theirs.iter().map(|c| c.unread_count).sum::<u32>(),
            8,
            "3 from Lucas, 5 from the group"
        );
        assert_eq!(
            rt.block_on(FakeBackend::demo_static().accounts())
                .unwrap()
                .len(),
            1,
            "the plain demo is unchanged"
        );
    }
}
