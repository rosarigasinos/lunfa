//! `lunfa`: the desktop app.
//!
//! Startup follows qtbridge's `apps/host_monitor/src/main.rs` (thread handles) and
//! `apps/color_palette/src/main.rs` (QML embedded as Qt resources), at qtbridge-rust
//! b6c0d91, with one change from research/qt-bridges-best-practices.md §5: the core runs
//! on its own thread, outside every QML object, and events reach the UI in batches.

mod attachments;
mod blurhash;
mod chats;
mod demo;
mod desktop;
mod emoji;
mod format;
mod history;
mod hub;
mod identity;
mod linking;
mod links;
mod lock;
mod models;
mod notify;
mod save;
mod searching;
mod settings;
mod shortcuts;
mod startup;
mod timeline;
mod tray;
mod voice;

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;

use anyhow::{Context, Result};
use clap::Parser;
use lunfa_core::{
    ChatId, Core, Event, FakeBackend, HistoryImport, HistoryImportFailure, SEND_ALLOW_LIST_ENV,
    SendAllowList, Server, StartupState,
};
use lunfa_presage::PresageBackend;
use qtbridge::qtbridge_type_lib::QString;
use qtbridge::{QApp, QmlObject, include_bytes_qml};
use tokio::sync::mpsc;

use crate::demo::FailingSends;
use crate::desktop::TrayNotifier;
use crate::format::LocalClock;
use crate::hub::UiHub;
use crate::models::{ChatListModel, MessageListModel, QtSink};

/// The most events handed to the UI in one Qt-thread call.
const MAX_BATCH: usize = 256;

#[derive(Debug, Parser)]
#[command(
    name = "lunfa",
    version,
    about = "Lunfa, an unofficial Signal desktop client"
)]
struct Args {
    /// Render the window once, save it as a PNG at this path, and quit.
    /// Use with QT_QPA_PLATFORM=offscreen to run without a display.
    #[arg(long, value_name = "PATH")]
    screenshot: Option<PathBuf>,
    /// With --screenshot: wait this long before taking it (for example to catch a demo
    /// reply).
    #[arg(
        long,
        value_name = "MS",
        default_value_t = 500,
        requires = "screenshot"
    )]
    screenshot_delay_ms: u32,
    /// With --screenshot and --demo-fail-sends: send this text in the open chat first,
    /// then fail if the error does not show or covers a message, at the smallest and a
    /// large window size (`cargo smoke`, #60).
    #[arg(long, value_name = "TEXT", requires_all = ["screenshot", "demo_fail_sends"], hide = true)]
    screenshot_failed_send: Option<String>,
    /// With --screenshot: open this picture of the open chat in the viewer first
    /// (`MESSAGE_ID/ATTACHMENT_ID`), then check that it loaded (`cargo smoke`, #33).
    #[arg(long, value_name = "MESSAGE/ATTACHMENT", requires_all = ["screenshot", "open_chat"], hide = true)]
    screenshot_open_picture: Option<String>,
    /// With --screenshot: play this video of the open chat (`MESSAGE_ID/ATTACHMENT_ID`),
    /// and fail unless it plays past one second (`cargo smoke`, #237).
    #[arg(long, value_name = "MESSAGE/ATTACHMENT", requires_all = ["screenshot", "open_chat"], hide = true)]
    screenshot_video: Option<String>,
    /// With --screenshot: open the keyboard cheat sheet for the picture (`cargo smoke`).
    #[arg(long, requires = "screenshot", hide = true)]
    screenshot_shortcuts: bool,
    /// With --screenshot: open Import from Telegram on the demo's made-up export, and
    /// fail unless its chats show (`cargo smoke`, #87).
    #[arg(long, requires = "screenshot", hide = true)]
    screenshot_telegram: bool,
    /// With --screenshot: find "lago" in the open chat, step to the second hit, and fail
    /// unless the bar counts it (`cargo smoke`, #42).
    #[arg(long, requires = "screenshot", hide = true)]
    screenshot_find: bool,
    /// With --screenshot and --open-chat: Forward… on the newest message that can go,
    /// pick two chats, and fail unless the dialog counts them (`cargo smoke`).
    #[arg(long, requires_all = ["screenshot", "open_chat"], hide = true)]
    screenshot_forward: bool,
    /// With --screenshot, --open-chat chat-ana and --demo-changed-safety-number: send to
    /// Ana, and fail unless the send is held and the dialog names her (`cargo smoke`).
    #[arg(long, requires_all = ["screenshot", "open_chat"], hide = true)]
    screenshot_safety_held: bool,
    /// With --screenshot and --open-chat (a direct chat): show its safety number, and fail
    /// unless it shows (`cargo smoke`).
    #[arg(long, requires_all = ["screenshot", "open_chat"], hide = true)]
    screenshot_safety_number: bool,
    /// With --screenshot: open the new-chat dialog, filter it to "val", and fail unless
    /// Valentina (no chat yet) is the one left (`cargo smoke`).
    #[arg(long, requires = "screenshot", hide = true)]
    screenshot_new_chat: bool,
    /// With --screenshot: open the composer's emoji picker with one recent emoji, and
    /// fail unless it shows (`cargo smoke`).
    #[arg(long, requires = "screenshot", hide = true)]
    screenshot_emoji: bool,
    /// With --screenshot: import the demo's made-up Signal backup, and fail unless it
    /// finishes (`cargo smoke`, #284).
    #[arg(long, requires = "screenshot", hide = true)]
    screenshot_backup: bool,
    /// With --screenshot: make a Signal backup in the demo's folder, and fail unless it
    /// finishes (`cargo smoke`, #284).
    #[arg(long, requires = "screenshot", hide = true)]
    screenshot_backup_make: bool,
    /// With --screenshot: open the settings screen, waiting for new keys for search
    /// (`cargo smoke`). Changes nothing.
    #[arg(long, requires = "screenshot", hide = true)]
    screenshot_settings: bool,
    /// With --screenshot: open the settings screen at the real-account switch, and fail
    /// unless it shows (`cargo smoke`). Changes nothing.
    #[arg(long, requires = "screenshot", hide = true)]
    screenshot_real_account: bool,
    /// With --screenshot and --open-chat: scroll up, switch chats and back, and fail
    /// unless the chat opens where it was left (`cargo smoke`, #41).
    #[arg(long, requires_all = ["screenshot", "open_chat"], hide = true)]
    screenshot_scroll_check: bool,
    /// With --screenshot and --open-chat: jump to the newest quote's message and start
    /// editing our last message, and fail unless both show (`cargo smoke`, #41).
    #[arg(long, requires_all = ["screenshot", "open_chat"], hide = true)]
    screenshot_edit_jump: bool,
    /// With --screenshot and --open-chat: open the message menu, reply to someone's
    /// message and react to it, and fail unless all three show (`cargo smoke`, #36).
    #[arg(long, requires_all = ["screenshot", "open_chat"], hide = true)]
    screenshot_compose: bool,
    /// With --screenshot: type this into the chat search first (`cargo smoke`, #41).
    #[arg(long, value_name = "TEXT", requires = "screenshot", hide = true)]
    screenshot_search: Option<String>,
    /// With --screenshot: search for this from Ana in the last 12 months, and fail unless
    /// the filters show and find it (`cargo smoke`, #42).
    #[arg(long, value_name = "TEXT", requires = "screenshot", hide = true)]
    screenshot_search_from: Option<String>,
    /// With --screenshot: search for this in the second account only, and fail unless
    /// the account chip shows and finds it (`cargo smoke`, #42).
    #[arg(long, value_name = "TEXT", requires = "screenshot", hide = true)]
    screenshot_search_account: Option<String>,
    /// Open this chat as soon as the chat list arrives (by its id, as `lunfa-cli`
    /// lists it). For screenshots and quick checks.
    #[arg(long, value_name = "CHAT_ID", value_parser = parse_chat_id)]
    open_chat: Option<ChatId>,
    /// Which Signal servers to use. Defaults to staging in debug builds and production in
    /// release builds.
    #[arg(long, value_name = "staging|production", default_value_t = Server::default_for_build())]
    servers: Server,
    /// Start with the window hidden, for autostart: in the tray, or (Linux) until Lunfa is
    /// started again. Ignored where neither can bring the window back.
    #[arg(long)]
    hidden: bool,
    /// Where Lunfa keeps its data. Defaults to LUNFA_DATA_DIR, then the platform's data
    /// directory. Each server gets its own subdirectory.
    #[arg(long, value_name = "PATH")]
    data_dir: Option<PathBuf>,
    /// Which backend to use: `presage` talks to Signal; `demo` shows fake chats and
    /// never touches the network (for building the UI). Defaults to LUNFA_BACKEND, then
    /// presage (a test bundle sets LUNFA_BACKEND=demo, since double-clicking passes no
    /// arguments).
    #[arg(long, value_enum)]
    backend: Option<BackendChoice>,
    /// With the demo backend: every send fails, to see the error path.
    #[arg(long)]
    demo_fail_sends: bool,
    /// With --screenshot: show this startup state instead of the core's, to look at the
    /// startup screen and the connection line (`cargo smoke`).
    #[arg(long, value_enum, requires = "screenshot", hide = true)]
    preview_startup: Option<StartupPreview>,
    /// With --screenshot: show this history import state in the chat list's banner
    /// (`cargo smoke`).
    #[arg(long, value_enum, requires = "screenshot", hide = true)]
    preview_history: Option<HistoryPreview>,
    /// With the demo backend: a second account with chats of its own, to see the account
    /// switcher.
    #[arg(long)]
    demo_two_accounts: bool,
    /// With the demo backend: the second account unlinked from its phone (#50), to see
    /// the banner and the relink flow.
    #[arg(long, hide = true)]
    demo_unlinked: bool,
    /// With the demo backend: no account linked, and a link whose QR code stays up (the
    /// phone never scans it), to see the first-run screen and the link dialog (#213).
    #[arg(long, hide = true)]
    demo_first_run: bool,
    /// With the demo backend: Signal's read-receipt setting off, to see the ✓✓ switch
    /// for a few people (#85).
    #[arg(long, hide = true)]
    demo_receipts_off: bool,
    /// With the demo backend: Ana, verified, has a new safety number from the start, so
    /// her chat shows the notice and sends to her (and the group) are held.
    #[arg(long, hide = true)]
    demo_changed_safety_number: bool,
}

/// The history import states `--preview-history` can show. Made up, like the demo's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum HistoryPreview {
    /// Downloading, with a known size: a bar that fills.
    Downloading,
    /// Saving messages: a bar that only moves.
    Importing,
    /// Finished, with a few items left out.
    Done,
    /// The phone didn't send it.
    Failed,
}

impl HistoryPreview {
    fn state(self) -> HistoryImport {
        match self {
            Self::Downloading => HistoryImport::Downloading {
                received_bytes: 18 * 1024 * 1024,
                total_bytes: Some(48 * 1024 * 1024),
            },
            Self::Importing => HistoryImport::Importing { messages: 12_480 },
            Self::Done => HistoryImport::Done {
                chats: 41,
                messages: 28_317,
                skipped: 12,
            },
            Self::Failed => HistoryImport::Failed {
                reason: HistoryImportFailure::PhoneTimedOut,
            },
        }
    }
}

/// The startup states `--preview-startup` can show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum StartupPreview {
    /// Waiting on the keyring: the startup screen.
    Keyring,
    /// The keyring didn't answer: startup stopped, with Retry and Show log.
    KeyringFailed,
    /// Chats on screen, connecting: the connection line.
    Connect,
    /// An account's database didn't open: the startup screen with the failure.
    Failed,
    /// Connecting failed: the chats stay, and the header offers Retry.
    ConnectFailed,
}

/// What `--preview-startup failed` shows. Made up, like the demo's chats.
const PREVIEW_FAILURE: &str = "account demo: the app database did not open: the keyring \
                               did not answer within 60 s";

/// What `--preview-startup connect-failed` shows. Made up too.
const PREVIEW_CONNECT_FAILURE: &str = "could not reach Signal's servers: no network. Check the \
                                       connection, then retry.";

/// What `--preview-startup keyring-failed` shows. Made up too.
const PREVIEW_KEYRING_FAILURE: &str = "the keyring did not answer within 60 s. If KeePassXC \
                                       is open, check that a group is exposed to Secret \
                                       Service, then retry.";

impl StartupPreview {
    /// The state to show, how long it has run, and what failed during which step.
    fn state(self) -> (StartupState, u64, Option<(StartupState, String)>) {
        match self {
            // Long enough for the keyring hint.
            Self::Keyring => (StartupState::Keyring, 6_200, None),
            Self::KeyringFailed => (
                StartupState::Keyring,
                60_000,
                Some((StartupState::Keyring, PREVIEW_KEYRING_FAILURE.to_owned())),
            ),
            Self::Connect => (StartupState::Connect, 0, None),
            // The core reports a key that didn't come during the keyring step.
            Self::Failed => (
                StartupState::Ready,
                0,
                Some((StartupState::Keyring, PREVIEW_FAILURE.to_owned())),
            ),
            Self::ConnectFailed => (
                StartupState::Connect,
                12_400,
                Some((StartupState::Connect, PREVIEW_CONNECT_FAILURE.to_owned())),
            ),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum BackendChoice {
    /// Signal, through presage.
    Presage,
    /// Fake chats and messages, no network.
    Demo,
}

fn parse_chat_id(value: &str) -> Result<ChatId, String> {
    ChatId::try_from(value).map_err(|err| err.to_string())
}

/// `--backend`, else `LUNFA_BACKEND` (`demo` or `presage`), else presage. An unknown
/// value in the variable is ignored, with a warning.
fn backend_choice(flag: Option<BackendChoice>) -> BackendChoice {
    backend_from(flag, std::env::var("LUNFA_BACKEND").ok().as_deref())
}

fn backend_from(flag: Option<BackendChoice>, env: Option<&str>) -> BackendChoice {
    if let Some(choice) = flag {
        return choice;
    }
    match env {
        Some("demo") => BackendChoice::Demo,
        Some("presage") | None => BackendChoice::Presage,
        Some(other) => {
            tracing::warn!(
                value = other,
                "LUNFA_BACKEND must be demo or presage; using presage"
            );
            BackendChoice::Presage
        }
    }
}

fn main() -> ExitCode {
    init_logging();
    let args = Args::parse();
    match run(&args) {
        Ok(code) => code,
        Err(err) => {
            tracing::error!("{err:#}");
            ExitCode::FAILURE
        }
    }
}

/// Logs go to stderr. Filter with `LUNFA_LOG`. Libraries log at `info` and above only,
/// whatever `LUNFA_LOG` says: some log message text below that
/// ([`lunfa_core::logging`]). Same as `lunfa-cli`'s `init_logging`.
fn init_logging() {
    lunfa_core::logging::redact_panics();
    use tracing_subscriber::Layer as _;
    use tracing_subscriber::layer::SubscriberExt as _;
    use tracing_subscriber::util::SubscriberInitExt as _;

    let filter = tracing_subscriber::EnvFilter::try_from_env("LUNFA_LOG").unwrap_or_else(|_| {
        tracing_subscriber::EnvFilter::new("warn,lunfa=info,lunfa_core=info,zbus::connection=error")
    });
    tracing_subscriber::registry()
        .with(tracing_subscriber::filter::filter_fn(
            lunfa_core::logging::may_log,
        ))
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(lunfa_core::logging::redacting_stderr)
                .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()))
                .with_filter(filter),
        )
        // For Show log (`get_log`): this run's lines at info and above, whatever LUNFA_LOG
        // says. Kept in memory only.
        .with(lunfa_core::logging::memory_layer())
        .init();
}

/// The send allow-list from `LUNFA_SEND_ALLOW_LIST` ([`lunfa_core::guard`]). With the
/// variable unset, a release build sends to anyone (Nico, 27/12/2026) and a debug build
/// to nobody, so test runs can't message real people. An invalid value allows nothing,
/// with a warning: the window must start either way.
fn send_allow_list() -> SendAllowList {
    match std::env::var(SEND_ALLOW_LIST_ENV) {
        Ok(text) => allow_list_from(Some(&text)),
        Err(std::env::VarError::NotPresent) if !cfg!(debug_assertions) => SendAllowList::anyone(),
        Err(std::env::VarError::NotPresent) => allow_list_from(None),
        Err(std::env::VarError::NotUnicode(_)) => {
            tracing::warn!("{SEND_ALLOW_LIST_ENV} is not valid UTF-8; nothing can be sent");
            SendAllowList::default()
        }
    }
}

fn allow_list_from(value: Option<&str>) -> SendAllowList {
    let Some(text) = value else {
        return SendAllowList::default();
    };
    match SendAllowList::parse(text) {
        Ok(list) => list,
        Err(_) => {
            // The value is not logged: it names chats.
            tracing::warn!(
                "{SEND_ALLOW_LIST_ENV} holds an invalid chat id; ignoring it, so nothing can \
                 be sent"
            );
            SendAllowList::default()
        }
    }
}

fn run(args: &Args) -> Result<ExitCode> {
    // One Lunfa per desktop session (Linux): a second start shows the first one's window,
    // which is how a window closed to the background comes back without a tray.
    #[cfg(target_os = "linux")]
    let activation = match activation_name(args) {
        Some(name) => match desktop::activation::claim(name) {
            Ok(desktop::activation::Claim::Raised) => {
                tracing::info!("Lunfa is already running: asked it to show its window");
                return Ok(ExitCode::SUCCESS);
            }
            Ok(desktop::activation::Claim::Ours(activation)) => Some(activation),
            Err(err) => {
                tracing::info!("starting again won't bring this window back: {err:#}");
                None
            }
        },
        None => None,
    };
    #[cfg(target_os = "linux")]
    let reopenable = activation.is_some();
    #[cfg(not(target_os = "linux"))]
    let reopenable = false;

    let (core, events) = match backend_choice(args.backend) {
        // The demo talks to no server: nobody to protect, so no allow-list.
        BackendChoice::Demo if args.demo_fail_sends => {
            Core::spawn(|| FailingSends(FakeBackend::demo()))
        }
        BackendChoice::Demo if args.demo_unlinked => Core::spawn(FakeBackend::demo_unlinked),
        BackendChoice::Demo if args.demo_two_accounts => {
            Core::spawn(FakeBackend::demo_two_accounts)
        }
        BackendChoice::Demo if args.demo_first_run => Core::spawn(FakeBackend::hanging_link),
        BackendChoice::Demo if args.demo_receipts_off => {
            Core::spawn(|| FakeBackend::demo().with_read_receipts_off())
        }
        BackendChoice::Demo if args.demo_changed_safety_number => {
            Core::spawn(FakeBackend::demo_changed_safety_number)
        }
        BackendChoice::Demo => Core::spawn(FakeBackend::demo),
        BackendChoice::Presage if args.demo_changed_safety_number => {
            anyhow::bail!("--demo-changed-safety-number needs the demo backend (--backend demo)")
        }
        BackendChoice::Presage if args.demo_receipts_off => {
            anyhow::bail!("--demo-receipts-off needs the demo backend (--backend demo)")
        }
        BackendChoice::Presage if args.demo_fail_sends => {
            anyhow::bail!("--demo-fail-sends needs the demo backend (--backend demo)")
        }
        BackendChoice::Presage if args.demo_first_run => {
            anyhow::bail!("--demo-first-run needs the demo backend (--backend demo)")
        }
        BackendChoice::Presage if args.demo_unlinked => {
            anyhow::bail!("--demo-unlinked needs the demo backend (--backend demo)")
        }
        BackendChoice::Presage if args.demo_two_accounts => {
            anyhow::bail!("--demo-two-accounts needs the demo backend (--backend demo)")
        }
        BackendChoice::Presage => {
            let root = lunfa_core::storage::data_root(args.data_dir.as_deref())?;
            let dir = lunfa_core::storage::open_server_dir(&root, args.servers)?;
            let server = args.servers;
            // Opens each account's app database with its key from the OS keyring, as
            // lunfa-cli does (#29 slice 3). The startup screen shows each step.
            let plan = lunfa_core::startup::StartupPlan {
                server,
                server_dir: dir.clone(),
                store: lunfa_core::secrets::OsSecretStore::new(),
            };
            Core::spawn_with_startup(send_allow_list(), Some(plan), move || {
                PresageBackend::new(server, dir)
            })
        }
    }
    .context("could not start the core")?;

    let mut app = QApp::new();
    app.application_name("Lunfa");
    identity::apply();

    let chats = Rc::new(RefCell::new(ChatListModel::default()));
    ChatListModel::attach_qobject(&chats);
    let messages = Rc::new(RefCell::new(MessageListModel::default()));
    MessageListModel::attach_qobject(&messages);
    let sink = QtSink {
        chats: chats.borrow().get_thread_handle(),
        messages: messages.borrow().get_thread_handle(),
    };

    // The window's settings. Without a data root (no home directory) it still starts,
    // with defaults, and nothing is saved.
    let settings_path = match lunfa_core::storage::data_root(args.data_dir.as_deref()) {
        Ok(root) => Some(root.join(settings::FILE_NAME)),
        Err(err) => {
            tracing::warn!("no data directory, so settings won't be saved: {err}");
            None
        }
    };
    let prefs = settings_path
        .as_deref()
        .map(settings::load)
        .unwrap_or_default();
    let settings_path_for_shortcuts = settings_path.clone();

    let hub = Rc::new(RefCell::new(UiHub::new(
        core.sender(),
        Box::new(sink),
        Box::new(LocalClock),
        args.open_chat.clone(),
        prefs,
    )));
    let overrides = settings_path_for_shortcuts
        .as_deref()
        .map(settings::load_shortcuts)
        .unwrap_or_default();
    hub.borrow_mut()
        .set_shortcuts(&shortcuts::Shortcuts::with_overrides(&overrides));
    let auto_lock = settings_path_for_shortcuts
        .as_deref()
        .map(settings::load_auto_lock)
        .unwrap_or(0);
    hub.borrow_mut().set_auto_lock_saved(auto_lock);
    let recent_emoji = settings_path_for_shortcuts
        .as_deref()
        .map(settings::load_recent_emoji)
        .unwrap_or_default();
    hub.borrow_mut().set_recent_emoji_saved(recent_emoji);
    UiHub::attach_qobject(&hub);
    if let Some(preview) = args.preview_startup {
        let (state, elapsed_ms, failure) = preview.state();
        hub.borrow_mut().preview_startup(state, elapsed_ms, failure);
    }
    if let Some(preview) = args.preview_history {
        hub.borrow_mut().preview_history(preview.state());
    }
    let handle = hub.borrow().get_thread_handle();
    #[cfg(target_os = "linux")]
    if let Some(activation) = &activation {
        activation.attach(hub.borrow().get_thread_handle());
    }
    let keep_running = settings_path_for_shortcuts
        .as_deref()
        .is_none_or(settings::load_keep_running);
    hub.borrow_mut().set_keep_running_saved(keep_running);
    let notifier = desktop_notifier(&hub);
    hub.borrow_mut().set_notifier(notifier);
    if let Some(path) = settings_path {
        // The thread ends on its own once the hub, and with it the saver, is dropped.
        let (saver, _detached) = settings::Saver::start(path)?;
        hub.borrow_mut()
            .on_settings_changed(Box::new(move |change| saver.save(change)));
    }

    let pump = std::thread::Builder::new()
        .name("lunfa-ui-pump".to_owned())
        .spawn(move || {
            pump_events(events, |batch| {
                handle.invoke_mut(move |hub| hub.apply_events(batch))
            })
        })
        .context("could not start the event pump")?;

    let screenshot = match &args.screenshot {
        Some(path) => absolute(path)?.display().to_string(),
        None => String::new(),
    };
    app.set_initial_object("hub", Rc::clone(&hub));
    app.set_initial_object("chats", Rc::clone(&chats));
    app.set_initial_object("messages", Rc::clone(&messages));
    app.set_initial_property("screenshotPath", &QString::from(screenshot.as_str()));
    let delay = i32::try_from(args.screenshot_delay_ms).unwrap_or(i32::MAX);
    app.set_initial_property("screenshotDelay", &delay);
    let (mode, arg) = screenshot_mode(args);
    app.set_initial_property("screenshotMode", &QString::from(mode));
    app.set_initial_property("screenshotArg", &QString::from(arg));
    // Force light or dark (`LUNFA_COLOR_SCHEME`); empty follows the system.
    let scheme = match std::env::var("LUNFA_COLOR_SCHEME").as_deref() {
        Ok("light") => "light",
        Ok("dark") => "dark",
        _ => "",
    };
    app.set_initial_property("colorScheme", &QString::from(scheme));
    app.set_initial_property("trayAvailable", &tray_available());
    app.set_initial_property("reopenable", &reopenable);
    app.set_initial_property("startHidden", &args.hidden);
    load_main_qml(&mut app)?;

    let code = app.run();
    tracing::info!(code, "Qt event loop finished");

    core.shutdown().context("the core did not stop cleanly")?;
    pump.join()
        .map_err(|_| anyhow::anyhow!("the event pump panicked"))?;

    Ok(match u8::try_from(code) {
        Ok(0) => ExitCode::SUCCESS,
        Ok(code) => ExitCode::from(code),
        Err(_) => ExitCode::FAILURE,
    })
}

/// The screenshot run's mode (ScreenshotRun.qml, `modes`) and its argument, from the
/// `--screenshot-*` flags. One mode per run: when several are given, the first in this
/// order wins, as before the modes were a table.
fn screenshot_mode(args: &Args) -> (&'static str, &str) {
    let flag = |on: bool, mode| on.then_some((mode, ""));
    fn text<'a>(value: &'a Option<String>, mode: &'static str) -> Option<(&'static str, &'a str)> {
        value
            .as_deref()
            .filter(|v| !v.is_empty())
            .map(|v| (mode, v))
    }
    text(&args.screenshot_search, "search")
        .or_else(|| flag(args.screenshot_scroll_check, "scroll-check"))
        .or_else(|| flag(args.screenshot_settings, "settings"))
        .or_else(|| flag(args.screenshot_real_account, "real-account"))
        .or_else(|| flag(args.screenshot_edit_jump, "edit-jump"))
        .or_else(|| flag(args.screenshot_compose, "compose"))
        .or_else(|| flag(args.screenshot_shortcuts, "shortcuts"))
        .or_else(|| text(&args.screenshot_failed_send, "failed-send"))
        .or_else(|| text(&args.screenshot_open_picture, "open-picture"))
        .or_else(|| text(&args.screenshot_video, "video"))
        .or_else(|| flag(args.screenshot_telegram, "telegram"))
        .or_else(|| flag(args.screenshot_find, "find"))
        .or_else(|| flag(args.screenshot_new_chat, "new-chat"))
        .or_else(|| flag(args.screenshot_forward, "forward"))
        .or_else(|| flag(args.screenshot_safety_held, "safety-held"))
        .or_else(|| flag(args.screenshot_safety_number, "safety-number"))
        .or_else(|| flag(args.screenshot_emoji, "emoji"))
        .or_else(|| flag(args.screenshot_backup, "backup"))
        .or_else(|| flag(args.screenshot_backup_make, "backup-make"))
        .or_else(|| text(&args.screenshot_search_from, "search-from"))
        .or_else(|| text(&args.screenshot_search_account, "search-account"))
        .unwrap_or(("", ""))
}

/// Where notifications go: the desktop's notification service on Linux, else the tray
/// icon's message (see `desktop.rs`).
fn desktop_notifier(hub: &Rc<RefCell<UiHub>>) -> Box<dyn notify::Notifier> {
    #[cfg(target_os = "linux")]
    match desktop::dbus::DbusNotifier::start(hub.borrow().get_thread_handle()) {
        Ok(notifier) => return Box::new(notifier),
        Err(err) => tracing::info!("using the tray for notifications: {err:#}"),
    }
    Box::new(TrayNotifier::new(hub.borrow().get_thread_handle()))
}

/// The session-bus name this run answers to (desktop.rs, `activation`), or none: only a
/// real run in the usual data directory claims one, so demo and screenshot runs (which
/// `cargo smoke` starts several of) and test data directories never stand in for it.
#[cfg(target_os = "linux")]
fn activation_name(args: &Args) -> Option<&'static str> {
    let custom_dir = args.data_dir.is_some() || std::env::var_os("LUNFA_DATA_DIR").is_some();
    if backend_choice(args.backend) != BackendChoice::Presage
        || args.screenshot.is_some()
        || custom_dir
    {
        return None;
    }
    Some(match args.servers {
        Server::Production => identity::APP_ID,
        Server::Staging => STAGING_BUS_NAME,
    })
}

/// A staging run's bus name: the app id with a part after it, so a staging and a
/// production Lunfa can run side by side.
#[cfg(target_os = "linux")]
const STAGING_BUS_NAME: &str = "io.github.rosarigasinos.Lunfa.Staging";

/// Whether the platform can show a tray icon without Qt Widgets: Windows and macOS always
/// can; Linux needs a StatusNotifierItem host. QML also skips it offscreen.
fn tray_available() -> bool {
    #[cfg(target_os = "linux")]
    let available = desktop::dbus::tray_host_available();
    #[cfg(not(target_os = "linux"))]
    let available = true;
    tracing::info!(available, "tray");
    available
}

/// Moves core events to the Qt thread: waits for one, takes whatever else is already
/// queued, and delivers the batch in one call. Ends when the core stops.
fn pump_events(mut events: mpsc::Receiver<Event>, deliver: impl Fn(Vec<Event>)) {
    while let Some(first) = events.blocking_recv() {
        let mut batch = vec![first];
        while batch.len() < MAX_BATCH {
            match events.try_recv() {
                Ok(event) => batch.push(event),
                Err(_) => break,
            }
        }
        deliver(batch);
    }
}

/// Loads `Main.qml`: from disk when `LUNFA_QML_DIR` is set (edit QML without rebuilding,
/// `cargo lunfa-dev`), otherwise from the copy embedded in the binary.
fn load_main_qml(app: &mut QApp) -> Result<()> {
    if let Some(dir) = std::env::var_os("LUNFA_QML_DIR") {
        let main = absolute(Path::new(&dir))?.join("Lunfa").join("Main.qml");
        tracing::info!(path = %main.display(), "loading QML from disk");
        app.load_qml_from_file(&file_url(&main));
    } else {
        // Registers src/qml/** under qrc:/qt/qml/**.
        include_bytes_qml!("qml", "qt");
        app.add_import_path("qrc:/qt/qml");
        app.load_qml_from_file("qrc:/qt/qml/Lunfa/Main.qml");
    }
    Ok(())
}

fn absolute(path: &Path) -> Result<PathBuf> {
    std::path::absolute(path).with_context(|| format!("bad path {}", path.display()))
}

/// `file:///...` for an absolute path, on Unix and Windows.
fn file_url(path: &Path) -> String {
    let path = path.display().to_string().replace('\\', "/");
    format!("file:///{}", path.trim_start_matches('/'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lunfa_core::RequestId;
    use std::cell::RefCell;

    /// Each `--screenshot-*` flag picks its mode in ScreenshotRun.qml, and the first one in
    /// the old order wins when several are given.
    #[test]
    fn screenshot_flags_pick_one_mode() {
        let mode = |extra: &[&str]| {
            let base = ["lunfa", "--screenshot", "x.png", "--open-chat", "c"];
            let args = Args::try_parse_from(base.iter().chain(extra)).unwrap();
            let (mode, arg) = screenshot_mode(&args);
            (mode.to_owned(), arg.to_owned())
        };
        let m = |mode: &str, arg: &str| (mode.to_owned(), arg.to_owned());
        assert_eq!(mode(&[]), m("", ""));
        assert_eq!(mode(&["--screenshot-search", "mar"]), m("search", "mar"));
        assert_eq!(mode(&["--screenshot-scroll-check"]), m("scroll-check", ""));
        assert_eq!(mode(&["--screenshot-settings"]), m("settings", ""));
        assert_eq!(mode(&["--screenshot-real-account"]), m("real-account", ""));
        assert_eq!(mode(&["--screenshot-edit-jump"]), m("edit-jump", ""));
        assert_eq!(mode(&["--screenshot-compose"]), m("compose", ""));
        assert_eq!(mode(&["--screenshot-shortcuts"]), m("shortcuts", ""));
        assert_eq!(mode(&["--screenshot-telegram"]), m("telegram", ""));
        assert_eq!(mode(&["--screenshot-find"]), m("find", ""));
        assert_eq!(mode(&["--screenshot-new-chat"]), m("new-chat", ""));
        assert_eq!(mode(&["--screenshot-forward"]), m("forward", ""));
        assert_eq!(mode(&["--screenshot-safety-held"]), m("safety-held", ""));
        assert_eq!(
            mode(&["--screenshot-safety-number"]),
            m("safety-number", "")
        );
        assert_eq!(mode(&["--screenshot-emoji"]), m("emoji", ""));
        assert_eq!(mode(&["--screenshot-backup"]), m("backup", ""));
        assert_eq!(mode(&["--screenshot-backup-make"]), m("backup-make", ""));
        assert_eq!(
            mode(&["--screenshot-search-from", "lago"]),
            m("search-from", "lago")
        );
        assert_eq!(
            mode(&["--screenshot-search-account", "voy"]),
            m("search-account", "voy")
        );
        assert_eq!(
            mode(&["--demo-fail-sends", "--screenshot-failed-send", "hi"]),
            m("failed-send", "hi")
        );
        assert_eq!(
            mode(&["--screenshot-open-picture", "m/a"]),
            m("open-picture", "m/a")
        );
        assert_eq!(mode(&["--screenshot-video", "m/a"]), m("video", "m/a"));
        assert_eq!(
            mode(&["--screenshot-shortcuts", "--screenshot-search", "x"]),
            m("search", "x")
        );
    }

    #[test]
    fn pump_batches_what_is_queued_and_stops_with_the_core() {
        let (tx, rx) = mpsc::channel(8);
        for i in 0..3 {
            tx.try_send(Event::Pong {
                request_id: RequestId(i),
            })
            .unwrap();
        }
        drop(tx);
        let batches = RefCell::new(Vec::new());
        pump_events(rx, |batch| batches.borrow_mut().push(batch.len()));
        assert_eq!(batches.into_inner(), vec![3]);
    }

    #[test]
    fn the_backend_flag_beats_the_variable_which_beats_presage() {
        use BackendChoice::{Demo, Presage};
        assert_eq!(backend_from(Some(Presage), Some("demo")), Presage);
        assert_eq!(backend_from(None, Some("demo")), Demo);
        assert_eq!(backend_from(None, None), Presage);
        assert_eq!(backend_from(None, Some("nonsense")), Presage);
    }

    #[test]
    fn the_allow_list_comes_from_the_variable_and_a_bad_one_is_empty() {
        let chat = |id: &str| ChatId::try_from(id).unwrap();
        assert!(allow_list_from(None).is_empty(), "unset: nothing allowed");
        assert!(allow_list_from(Some("")).is_empty());
        let list = allow_list_from(Some("note-to-self, group:01"));
        assert_eq!(list.len(), 2);
        assert!(list.allows(&chat("note-to-self")));
        assert!(list.allows(&chat("group:01")));
        // One bad entry empties the whole list, instead of panicking or half-applying it.
        assert!(allow_list_from(Some("note-to-self,bad/id")).is_empty());
        assert!(allow_list_from(Some("not a chat!")).is_empty());
    }

    /// Text in both looks is readable: every pair the UI draws text on reaches WCAG AA,
    /// 4.5:1 for text and 3:1 for icons and avatar initials (large and bold). Colours
    /// come from Theme.qml itself, so a new shade can't slip under.
    #[test]
    fn theme_colours_meet_contrast() {
        let theme = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("src/qml/Lunfa/Theme.qml"),
        )
        .unwrap();
        // (foreground, background, minimum ratio)
        let pairs: &[(&str, &str, f64)] = &[
            ("text", "sidebar", 4.5),
            ("text", "backdrop", 4.5),
            ("text", "field", 4.5),
            ("text", "hover", 4.5),
            ("text", "bubbleTheirs", 4.5),
            ("text", "bubbleMine", 4.5),
            ("text", "dangerSoft", 4.5),
            ("secondary", "sidebar", 4.5),
            ("secondary", "backdrop", 4.5),
            ("secondary", "field", 4.5),
            ("secondary", "hover", 4.5),
            ("secondary", "bubbleTheirs", 4.5),
            ("secondaryMine", "bubbleMine", 4.5),
            ("dangerMine", "bubbleMine", 4.5),
            ("accentMine", "bubbleMine", 3.0),
            ("accent", "sidebar", 4.5),
            ("accent", "field", 4.5),
            ("accent", "backdrop", 4.5),
            ("danger", "sidebar", 4.5),
            ("danger", "backdrop", 4.5),
            ("danger", "dangerSoft", 4.5),
            ("accentText", "accentFill", 4.5),
            ("accentText", "selected", 4.5),
            ("accentText", "badgeMuted", 4.5),
            ("accentText", "staging", 4.5),
        ];
        let mut low = Vec::new();
        for dark in [false, true] {
            let look = if dark { "dark" } else { "light" };
            for (fg, bg, min) in pairs {
                let (a, b) = (
                    theme_colour(&theme, fg, dark),
                    theme_colour(&theme, bg, dark),
                );
                let ratio = contrast(&a, &b);
                if ratio < *min {
                    low.push(format!(
                        "{look}: {fg} {a} on {bg} {b} is {ratio:.2}, needs {min}"
                    ));
                }
            }
            for tint in theme_tints(&theme, dark) {
                let ratio = contrast("#ffffff", &tint);
                if ratio < 3.0 {
                    low.push(format!(
                        "{look}: white initials on {tint} is {ratio:.2}, needs 3"
                    ));
                }
            }
        }
        assert!(low.is_empty(), "{low:#?}");
    }

    /// A Theme.qml colour in one look: `dark ? "#a" : "#b"`, `"#c"`, or another name.
    fn theme_colour(theme: &str, name: &str, dark: bool) -> String {
        let key = format!("property color {name}: ");
        let line = theme
            .lines()
            .find(|l| l.contains(&key))
            .unwrap_or_else(|| panic!("no colour {name} in Theme.qml"));
        let value = line.split_once(&key).unwrap().1.trim();
        let value = match value.strip_prefix("dark ? ") {
            Some(choice) => {
                let (on, off) = choice.split_once(" : ").unwrap();
                if dark { on } else { off }
            }
            None => value,
        };
        let value = value.trim_matches('"');
        if value.starts_with('#') {
            value.to_owned()
        } else {
            theme_colour(theme, value, dark)
        }
    }

    /// The avatar tints for one look.
    fn theme_tints(theme: &str, dark: bool) -> Vec<String> {
        let start = theme.find("property var tints:").unwrap();
        let rest = theme.get(start..).unwrap_or_default();
        let lists: Vec<&str> = rest.split('[').skip(1).take(2).collect();
        let list = if dark { lists[0] } else { lists[1] };
        list.split(']')
            .next()
            .unwrap_or_default()
            .split(',')
            .map(|t| t.trim().trim_matches('"').to_owned())
            .collect()
    }

    /// WCAG 2 contrast ratio of two `#rrggbb` colours.
    fn contrast(a: &str, b: &str) -> f64 {
        let luminance = |hex: &str| {
            let channel = |i: usize| {
                let c =
                    f64::from(u8::from_str_radix(hex.get(i..i + 2).unwrap(), 16).unwrap()) / 255.0;
                if c <= 0.039_28 {
                    c / 12.92
                } else {
                    ((c + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * channel(1) + 0.7152 * channel(3) + 0.0722 * channel(5)
        };
        let (la, lb) = (luminance(a), luminance(b));
        (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
    }

    #[test]
    fn file_urls() {
        assert_eq!(file_url(Path::new("/a/b.qml")), "file:///a/b.qml");
        assert_eq!(file_url(Path::new(r"C:\a\b.qml")), "file:///C:/a/b.qml");
    }

    /// qmldir lists every QML file once, sorted by file name, one per line: UI PRs that
    /// each add a file then add their line in different places and don't conflict.
    #[test]
    fn qmldir_lists_every_qml_file_sorted() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/qml/Lunfa");
        let qmldir = std::fs::read_to_string(dir.join("qmldir")).unwrap();
        let mut lines = qmldir.lines();
        assert_eq!(lines.next(), Some("module Lunfa"));
        let listed: Vec<String> = lines
            .map(|line| {
                line.split_whitespace()
                    .last()
                    .unwrap_or_default()
                    .to_owned()
            })
            .collect();
        let mut sorted = listed.clone();
        sorted.sort_by_key(|name| name.to_lowercase());
        sorted.dedup();
        assert_eq!(
            listed, sorted,
            "keep qmldir sorted by file name, one line each"
        );
        let mut files: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .filter(|name| name.ends_with(".qml"))
            .collect();
        files.sort_by_key(|name| name.to_lowercase());
        assert_eq!(listed, files, "every .qml file needs its qmldir line");
    }

    /// Every hand-drawn clickable thing has a name for screen readers: a `MouseArea` with
    /// `onClicked` sits in an item that sets `Accessible.*` (role, name, press action), or
    /// says why not on its line or the line before (`a11y: backdrop`, …). Fusion's own
    /// controls name themselves from their text.
    #[test]
    fn every_click_target_is_named_for_screen_readers() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/qml/Lunfa");
        let mut unnamed = Vec::new();
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_none_or(|e| e != "qml") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            let bytes = text.as_bytes();
            let span = |from: usize, to: usize| -> &str { text.get(from..to).unwrap_or_default() };
            for (start, _) in text.match_indices("MouseArea {") {
                let open = start + "MouseArea ".len();
                if !span(start, block_end(bytes, open)).contains("onClicked") {
                    continue;
                }
                let line_start = span(0, start).rfind('\n').map_or(0, |i| i + 1);
                let previous = span(0, line_start.saturating_sub(1))
                    .rsplit('\n')
                    .next()
                    .unwrap_or_default();
                let excused =
                    previous.contains("a11y:") || span(line_start, start).contains("a11y:");
                let parent = parent_open(bytes, start).map_or("", |p| span(p, block_end(bytes, p)));
                if !excused && !parent.contains("Accessible.") {
                    let line = span(0, start).matches('\n').count() + 1;
                    let name = path.file_name().unwrap().to_string_lossy();
                    unnamed.push(format!("{name}:{line}"));
                }
            }
        }
        unnamed.sort();
        assert!(
            unnamed.is_empty(),
            "click targets with no Accessible.* (or an `a11y:` note): {unnamed:?}"
        );
    }

    /// Where the block opened by the `{` at `open` closes (just past its `}`).
    fn block_end(text: &[u8], open: usize) -> usize {
        let mut depth = 0_usize;
        for (i, c) in text.iter().enumerate().skip(open) {
            match c {
                b'{' => depth += 1,
                b'}' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return i + 1;
                    }
                }
                _ => {}
            }
        }
        text.len()
    }

    /// The `{` of the block around `at`, if any.
    fn parent_open(text: &[u8], at: usize) -> Option<usize> {
        let mut depth = 0_usize;
        for (i, c) in text.iter().enumerate().take(at).rev() {
            match c {
                b'}' => depth += 1,
                b'{' if depth == 0 => return Some(i),
                b'{' => depth -= 1,
                _ => {}
            }
        }
        None
    }
}
