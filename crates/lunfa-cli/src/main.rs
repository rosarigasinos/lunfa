//! `lunfa-cli`: Lunfa without a window.
//!
//! Everything the UI can do is a [`Command`], and `lunfa-cli session` accepts every command
//! as a line of JSON, with no per-command code here. That is how agents and CI test Lunfa
//! without clicking (`AGENTS.md`). `lunfa-cli commands` lists them all.

use std::io::{self, BufRead, Write};
use std::path::PathBuf;

use anyhow::{Context, Result, anyhow, bail};
use clap::{Parser, Subcommand, ValueEnum};
use lunfa_core::session::{decode_command, encode_event};
use lunfa_core::{
    AccountId, AttachmentId, ChatId, Command, CommandSender, Core, Event, FakeBackend,
    LINK_TIMEOUT_DEFAULT_SECS, MessageId, MessageStatus, RequestId, SEND_ALLOW_LIST_ENV,
    SendAllowList, Server, StartupState, registry,
};
use lunfa_presage::{ArchiveSummary, HistoryReport, HistoryTransfer, ImportReport, PresageBackend};
use tokio::sync::mpsc;

#[derive(Debug, Parser)]
#[command(
    name = "lunfa-cli",
    version,
    about = "Headless Lunfa: run any command without the UI"
)]
#[command(arg_required_else_help = true)]
struct Cli {
    #[command(flatten)]
    opts: Opts,
    /// Run the startup checks without starting Lunfa: the data directory, the keyring
    /// (on Linux, Secret Service and its default collection), each account's database
    /// key, and whether each account's Signal store is encrypted. Changes nothing. Exits
    /// non-zero if any check fails.
    #[arg(long)]
    diagnose: bool,
    #[command(subcommand)]
    command: Option<Cmd>,
}

/// Options every command shares.
#[derive(Debug, clap::Args)]
struct Opts {
    /// Which Signal servers to use. Defaults to staging in debug builds and production in
    /// release builds.
    #[arg(long, global = true, value_name = "staging|production", default_value_t = Server::default_for_build())]
    servers: Server,
    /// Which backend runs the commands. `fake` and `demo` never talk to Signal.
    #[arg(long, global = true, value_enum, default_value_t = BackendChoice::Presage)]
    backend: BackendChoice,
    /// Where Lunfa keeps its data. Defaults to LUNFA_DATA_DIR, then the platform's data
    /// directory. Each server gets its own subdirectory.
    #[arg(long, global = true, value_name = "PATH")]
    data_dir: Option<PathBuf>,
    /// A chat Lunfa may send to; repeat for more. Adds to LUNFA_SEND_ALLOW_LIST. Sends
    /// through a Signal server go only to listed chats (the testing guard in AGENTS.md);
    /// with none listed, nothing is sent. Note to Self is `note-to-self`.
    #[arg(long = "allow-send", global = true, value_name = "CHAT", value_parser = parse_chat)]
    allow_send: Vec<ChatId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum BackendChoice {
    /// Signal, through presage.
    Presage,
    /// No network, no data: an empty in-memory stand-in (tests).
    Fake,
    /// No network: believable chats, and messages that arrive on their own.
    Demo,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Show the versions, the backend and the servers in use.
    Info,
    /// Link to a Signal account as a secondary device: shows a QR code for the phone.
    Link {
        /// The name the phone shows for this device.
        #[arg(long, default_value = "Lunfa")]
        device_name: String,
        /// Give up after this many seconds.
        #[arg(long, default_value_t = LINK_TIMEOUT_DEFAULT_SECS)]
        timeout: u32,
        /// Ask the phone to transfer message history (Link & Sync). Once linked, wait for
        /// the phone's archive, then download, decrypt and read it, and print counts only.
        /// Nothing is imported yet. Presage backend only.
        #[arg(long)]
        history: bool,
        /// Link this account again after its phone unlinked it (#50), keeping its
        /// history, instead of linking a new one.
        #[arg(long, value_name = "ACCOUNT", value_parser = parse_account)]
        relink: Option<AccountId>,
    },
    /// List every command the core accepts.
    Commands {
        /// Print JSON instead of a table, with a valid example of each command.
        #[arg(long)]
        json: bool,
    },
    /// Print messages as they arrive, one per line: account, chat, sender, text. Stops on Ctrl-C,
    /// or after --seconds.
    Receive {
        /// Stop after this many seconds instead of running until interrupted.
        #[arg(long)]
        seconds: Option<u64>,
    },
    /// Send a text message. The chat must be on the send allow-list (--allow-send).
    Send {
        /// The chat to send to, for example `note-to-self`.
        #[arg(long, value_parser = parse_chat)]
        chat: ChatId,
        /// From which account; needed only when several are linked.
        #[arg(long, value_parser = parse_account)]
        account: Option<AccountId>,
        /// Reply to this message (an id from `session`'s `load_messages`), in the same chat.
        #[arg(long, value_parser = parse_message)]
        reply_to: Option<MessageId>,
        /// Attach this file; repeat for several. The text becomes the caption, and may be
        /// empty. Waits until the upload is done or failed.
        #[arg(long = "file", value_name = "PATH")]
        files: Vec<std::path::PathBuf>,
        /// Send the one photo or video as view-once media: they can open it once. Give an
        /// empty text ("").
        #[arg(long, requires = "files")]
        view_once: bool,
        /// Send the one .m4a (AAC) or .ogg (Opus) file as a voice note: phones show a
        /// player, not a file. Give an empty text (""). The file is not deleted.
        #[arg(long, requires = "files", conflicts_with = "view_once")]
        voice: bool,
        /// The text.
        text: String,
    },
    /// Serve a video attachment to a player, from memory (#237): prints its loopback URL,
    /// type and size, then serves it until Ctrl-C, or for --seconds. Open the URL in any
    /// player (`mpv URL`). Nothing decrypted is written to disk. Behind an HTTP proxy,
    /// keep loopback out of it (`NO_PROXY=127.0.0.1`, or `curl --noproxy '*'`).
    Video {
        /// The chat the message is in.
        #[arg(long, value_parser = parse_chat)]
        chat: ChatId,
        /// The message (an id from `session`'s `load_messages`).
        #[arg(long, value_parser = parse_message)]
        message: MessageId,
        /// The attachment's id in that message.
        #[arg(long, value_parser = parse_attachment)]
        attachment: AttachmentId,
        /// Whose chat; needed only when several accounts are linked.
        #[arg(long, value_parser = parse_account)]
        account: Option<AccountId>,
        /// Stop after this many seconds instead of running until interrupted.
        #[arg(long)]
        seconds: Option<u64>,
    },
    /// Import a Signal on-device backup into an account's history (#45): the newest
    /// backup in a `SignalBackups` folder from Signal for Android, iOS or Desktop. Reads
    /// the account's recovery key (Settings > Chats > Backups on the phone) from stdin,
    /// never from the command line: pipe it in (`keepassxc-cli show -a password … |`), or
    /// type it at the prompt. Waits until the import is done. Copies the backup's
    /// photos and files into the account's encrypted database, which takes their size
    /// on disk again, unless `--media-in-folder`.
    Import {
        /// The `SignalBackups` folder, or one `signal-backup-…` folder in it.
        #[arg(long, value_name = "FOLDER")]
        backup: std::path::PathBuf,
        /// Into which account; needed only when several are linked.
        #[arg(long, value_parser = parse_account)]
        account: Option<AccountId>,
        /// Leave photos and files in the backup folder and read them from there: they
        /// stop loading if it moves or is deleted.
        #[arg(long)]
        media_in_folder: bool,
    },
    /// Make a Signal on-device backup of an account's history (#45) that Signal for
    /// Android or iOS can restore when it is installed again: a new `signal-backup-…`
    /// folder in FOLDER's `SignalBackups` folder, opened with the account's recovery
    /// key. Restoring it replaces the phone's history with what Lunfa has: texts,
    /// replies, reactions and mentions; not photos and files yet. Asks the phone for
    /// the key a backup needs the first time (keep Signal open on it). Waits until done.
    Backup {
        /// Where: a `SignalBackups` folder, or the folder to make one in.
        #[arg(long, value_name = "FOLDER")]
        to: std::path::PathBuf,
        /// Whose history; needed only when several accounts are linked.
        #[arg(long, value_parser = parse_account)]
        account: Option<AccountId>,
    },
    /// Read commands as JSON lines on stdin and print events as JSON lines on stdout.
    ///
    /// Each command is answered before the next line is read, so the output order is
    /// deterministic. Events the core pushes on its own appear before the next answer.
    Session {
        /// Hand every line to the core as it is read, as the app does, and print the
        /// answers as they come: a slow send then doesn't hold up the next command. The
        /// output order is no longer fixed. Stops once stdin ends and every command is
        /// answered.
        #[arg(long)]
        concurrent: bool,
    },
}

fn parse_chat(text: &str) -> Result<ChatId, lunfa_core::InvalidId> {
    ChatId::try_from(text)
}

fn parse_message(text: &str) -> Result<MessageId, lunfa_core::InvalidId> {
    MessageId::try_from(text)
}

fn parse_attachment(text: &str) -> Result<AttachmentId, lunfa_core::InvalidId> {
    AttachmentId::try_from(text)
}

fn parse_account(text: &str) -> Result<AccountId, lunfa_core::InvalidAccountId> {
    AccountId::try_from(text)
}

fn main() -> Result<()> {
    init_logging();
    let cli = Cli::parse();
    let stdout = io::stdout();
    let mut out = stdout.lock();
    let command = match (cli.diagnose, cli.command) {
        (true, None) => return diagnose(&cli.opts, &mut out),
        (true, Some(_)) => bail!("--diagnose cannot be used with a command"),
        (false, None) => bail!("no command given: see --help"),
        (false, Some(command)) => command,
    };
    match command {
        Cmd::Info => info(&cli.opts, &mut out),
        Cmd::Link {
            device_name,
            timeout,
            history,
            relink,
        } => link(&cli.opts, &mut out, (device_name, timeout, history), relink),
        Cmd::Commands { json } => commands(&mut out, json),
        Cmd::Receive { seconds } => receive(&cli.opts, &mut out, seconds),
        Cmd::Send {
            chat,
            account,
            reply_to,
            files,
            view_once,
            voice,
            text,
        } => send(
            &cli.opts,
            &mut out,
            chat,
            account,
            reply_to,
            Files {
                paths: &files,
                view_once,
                voice,
            },
            text,
        ),
        Cmd::Video {
            chat,
            message,
            attachment,
            account,
            seconds,
        } => video(
            &cli.opts, &mut out, chat, message, attachment, account, seconds,
        ),
        Cmd::Import {
            backup,
            account,
            media_in_folder,
        } => {
            let media = if media_in_folder {
                lunfa_core::backup::BackupMedia::InFolder
            } else {
                lunfa_core::backup::BackupMedia::Copy
            };
            import_backup(
                &cli.opts,
                &mut out,
                io::stdin().lock(),
                &backup,
                account,
                media,
            )
        }
        Cmd::Backup { to, account } => create_backup(&cli.opts, &mut out, &to, account),
        Cmd::Session { concurrent: false } => session(&cli.opts, io::stdin().lock(), &mut out),
        Cmd::Session { concurrent: true } => {
            session_concurrent(&cli.opts, io::BufReader::new(io::stdin()), &mut out)
        }
    }
}

/// Logs go to stderr, so stdout stays clean JSON. Filter with `LUNFA_LOG`. Libraries
/// log at `info` and above only, whatever `LUNFA_LOG` says: some log message text below
/// that ([`lunfa_core::logging`]).
fn init_logging() {
    lunfa_core::logging::redact_panics();
    use tracing_subscriber::Layer as _;
    use tracing_subscriber::layer::SubscriberExt as _;
    use tracing_subscriber::util::SubscriberInitExt as _;

    let filter = tracing_subscriber::EnvFilter::try_from_env("LUNFA_LOG")
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn"));
    tracing_subscriber::registry()
        .with(tracing_subscriber::filter::filter_fn(
            lunfa_core::logging::may_log,
        ))
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(lunfa_core::logging::redacting_stderr)
                .with_ansi(io::IsTerminal::is_terminal(&io::stderr()))
                .with_filter(filter),
        )
        // For `get_log`: this run's lines at info and above, whatever LUNFA_LOG says.
        .with(lunfa_core::logging::memory_layer())
        .init();
}

/// `--diagnose`: prints one line per check, and fails if any check failed.
fn diagnose(opts: &Opts, out: &mut impl Write) -> Result<()> {
    use lunfa_core::diagnose::{Check, Outcome, keyring_checks};
    use lunfa_core::storage::ServerDirState;

    writeln!(out, "servers: {}", opts.servers)?;
    // Read-only: `--diagnose` never makes or marks the data directory.
    let server_dir = lunfa_core::storage::data_root(opts.data_dir.as_deref())
        .and_then(|root| lunfa_core::storage::check_server_dir(&root, opts.servers));
    let mut checks = Vec::new();
    let name = "data directory".to_owned();
    let server_dir = match server_dir {
        Ok(ServerDirState::Ready(dir)) => {
            checks.push(Check {
                name,
                outcome: Outcome::Ok(dir.display().to_string()),
            });
            Ok(dir)
        }
        Ok(ServerDirState::New(dir)) => {
            checks.push(Check {
                name,
                outcome: Outcome::Ok(format!(
                    "{} (not made yet: the first start makes it)",
                    dir.display()
                )),
            });
            Ok(dir)
        }
        Err(err) => {
            checks.push(Check {
                name,
                outcome: Outcome::Fail(err.to_string()),
            });
            Err(())
        }
    };
    if let Ok(dir) = &server_dir {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .context("could not start a runtime for the checks")?;
        let store = lunfa_core::secrets::OsSecretStore::new();
        let mut keys = runtime.block_on(keyring_checks(&store, opts.servers, dir));
        // A keyring call stuck on the blocking pool must not keep us from exiting.
        runtime.shutdown_timeout(lunfa_core::engine::RUNTIME_SHUTDOWN_LIMIT);
        // The backend's own: for presage, whether each account's store is encrypted.
        let mut own = Vec::new();
        if opts.backend == BackendChoice::Presage {
            use lunfa_core::Backend as _;
            let backend = PresageBackend::new(opts.servers, dir.clone());
            // A link that never finished isn't an account: its key and database lines
            // would only confuse. The backend says what it is.
            let unfinished: Vec<String> = backend
                .unfinished_links()
                .iter()
                .map(|account| format!("account {account}"))
                .collect();
            keys.retain(|check| !unfinished.contains(&check.name));
            own = backend.diagnose();
        }
        checks.extend(keys);
        checks.extend(own);
    }
    for check in &checks {
        writeln!(out, "{check}")?;
    }
    let failed = checks.iter().filter(|c| c.failed()).count();
    if failed > 0 {
        bail!("{failed} check(s) failed");
    }
    writeln!(out, "all checks passed")?;
    Ok(())
}

/// The send allow-list: LUNFA_SEND_ALLOW_LIST plus every --allow-send.
fn allow_list(opts: &Opts) -> Result<SendAllowList> {
    let mut list = match std::env::var(SEND_ALLOW_LIST_ENV) {
        Ok(text) => SendAllowList::parse(&text)
            .with_context(|| format!("{SEND_ALLOW_LIST_ENV} holds an invalid chat id"))?,
        Err(std::env::VarError::NotPresent) => SendAllowList::default(),
        Err(std::env::VarError::NotUnicode(_)) => {
            bail!("{SEND_ALLOW_LIST_ENV} is not valid UTF-8")
        }
    };
    for chat in &opts.allow_send {
        list.insert(chat.clone());
    }
    Ok(list)
}

fn info(opts: &Opts, out: &mut impl Write) -> Result<()> {
    let mut client = Client::start(opts)?;
    let answer = client.request(
        Command::GetInfo {
            request_id: RequestId(1),
        },
        |_| Ok(()),
    )?;
    client.finish()?;
    let Event::Info {
        core_version,
        api_version,
        backend,
        server,
        ..
    } = answer
    else {
        bail!("the core answered get_info with {:?}", answer.kind());
    };
    writeln!(out, "lunfa-cli {}", env!("CARGO_PKG_VERSION"))?;
    writeln!(out, "core {core_version}, protocol {api_version}")?;
    writeln!(out, "backend: {backend}")?;
    match server {
        Some(server) => writeln!(out, "servers: {server}")?,
        None => writeln!(out, "servers: none")?,
    }
    Ok(())
}

fn link(
    opts: &Opts,
    out: &mut impl Write,
    (device_name, timeout_secs, history): (String, u32, bool),
    account: Option<AccountId>,
) -> Result<()> {
    let (report_tx, report_rx) = std::sync::mpsc::channel();
    let mut client = if history {
        if opts.backend != BackendChoice::Presage {
            bail!("--history needs the presage backend: only Signal's phones send history");
        }
        Client::start_with_history(opts, Some(report_tx))?
    } else {
        Client::start(opts)?
    };
    client.drain_startup(|_| Ok(()))?;
    let command = Command::LinkDevice {
        request_id: RequestId(1),
        device_name,
        timeout_secs,
        history,
        account,
    };
    // Killed mid-link, the core couldn't remove what the unfinished link made (its
    // account folder and app database); a cancel does.
    let watch = cancel_on_ctrl_c(client.sender.clone(), RequestId(1))?;
    let mut codes = 0_u32;
    let answer = client.request(command, |event| {
        if let Event::LinkUrl {
            url,
            expires_in_secs,
            ..
        } = event
        {
            codes += 1;
            if codes > 1 {
                writeln!(out, "\nThat code ran out. A new one:")?;
            }
            writeln!(out, "{}", render_qr(url)?)?;
            writeln!(out, "{url}")?;
            writeln!(
                out,
                "\nOn the phone: Signal > Settings > Linked devices > Link new device, then \
                 scan this code. It lasts about {expires_in_secs} s; a new one follows until \
                 {timeout_secs} s have passed (Ctrl-C stops)."
            )?;
            if history {
                writeln!(
                    out,
                    "When the phone asks, choose to transfer message history."
                )?;
            }
            out.flush()?;
        }
        Ok(())
    });
    // The link is over: the core may stop once this lets go of its sender.
    drop(watch);
    let answer = answer?;
    let linked = match answer {
        Event::Linked { account, .. } => {
            writeln!(out, "linked: {}", account.id)?;
            out.flush()?;
            Ok(())
        }
        Event::Error { message, .. } => Err(anyhow!("{message}")),
        other => Err(anyhow!(
            "the core answered link_device with {:?}",
            other.kind()
        )),
    };
    // The transfer runs inside the core: keep it running until the report arrives.
    let history = match (&linked, history) {
        (Ok(()), true) => {
            writeln!(
                out,
                "history: waiting for the phone to upload its archive (up to 30 min)..."
            )?;
            out.flush()?;
            Some(client.wait_for_history(&report_rx))
        }
        _ => None,
    };
    client.finish()?;
    linked?;
    match history {
        Some(report) => print_history(out, report?),
        None => Ok(()),
    }
}

/// Prints how a history transfer ended: counts only, never content.
fn print_history(out: &mut impl Write, report: HistoryReport) -> Result<()> {
    match report {
        Ok(HistoryTransfer::Imported(summary, imported)) => {
            write_summary(out, &summary, "imported")?;
            write_import(out, &imported)?;
            Ok(())
        }
        Ok(HistoryTransfer::Read(summary)) => {
            write_summary(out, &summary, "nothing imported")?;
            bail!(
                "history: the app database did not open, so nothing was imported; the \
                 account stays linked, and getting the history means linking again"
            )
        }
        Ok(HistoryTransfer::NotOffered) => {
            writeln!(
                out,
                "history: the phone sent none (transfer was declined on the phone, or the \
                 phone cannot)"
            )?;
            Ok(())
        }
        Ok(HistoryTransfer::ContinueWithoutUpload) => {
            writeln!(
                out,
                "history: the phone stopped the transfer and continued without it"
            )?;
            Ok(())
        }
        Ok(HistoryTransfer::RelinkRequested) => {
            bail!(
                "history: the phone asked to link again; the account stays linked without history"
            )
        }
        Ok(HistoryTransfer::TimedOut) => {
            bail!("history: the phone did not upload its archive in time; the account stays linked")
        }
        Err(err) => bail!("history: {err}; the account stays linked"),
    }
}

/// The archive's counts, one kind of count per line.
/// Counts by kind, as `kind n, kind n`, or `none`.
fn kinds(map: &std::collections::BTreeMap<&'static str, u64>) -> String {
    if map.is_empty() {
        return "none".to_owned();
    }
    map.iter()
        .map(|(kind, count)| format!("{kind} {count}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// What an import saved and skipped: counts only.
fn write_import(out: &mut impl Write, imported: &ImportReport) -> Result<()> {
    writeln!(
        out,
        "imported: {} chats, {} new messages, {} already here, {} reactions",
        imported.chats, imported.messages_inserted, imported.messages_merged, imported.reactions
    )?;
    writeln!(out, "  skipped: {}", kinds(&imported.skipped))?;
    Ok(())
}

/// The archive's counts; `outcome` says what became of it.
fn write_summary(out: &mut impl Write, summary: &ArchiveSummary, outcome: &str) -> Result<()> {
    writeln!(
        out,
        "history: read the archive ({} bytes, Backups.proto version {}); {outcome}",
        summary.encrypted_bytes, summary.version
    )?;
    writeln!(
        out,
        "  chats: {} ({} with items)",
        summary.chats, summary.chats_with_items
    )?;
    writeln!(
        out,
        "  messages: {} (chat items {}, edited {}, without a chat {})",
        summary.messages(),
        summary.items,
        summary.edited,
        summary.orphan_items
    )?;
    writeln!(out, "  item kinds: {}", kinds(&summary.item_kinds))?;
    writeln!(out, "  directions: {}", kinds(&summary.directions))?;
    writeln!(out, "  recipients: {}", kinds(&summary.recipients))?;
    writeln!(out, "  frames: {}", kinds(&summary.frames))?;
    Ok(())
}

/// A QR code drawn with Unicode half blocks, dark on light, with its quiet zone.
fn render_qr(url: &str) -> Result<String> {
    let code = qrcode::QrCode::new(url.as_bytes()).context("could not encode the QR code")?;
    Ok(code
        .render::<qrcode::render::unicode::Dense1x2>()
        .dark_color(qrcode::render::unicode::Dense1x2::Light)
        .light_color(qrcode::render::unicode::Dense1x2::Dark)
        .quiet_zone(true)
        .build())
}

fn commands(out: &mut impl Write, json: bool) -> Result<()> {
    if json {
        let list: Vec<_> = registry()
            .map(|info| {
                serde_json::json!({
                    "name": info.name,
                    "summary": info.summary,
                    "reply": info.reply.name(),
                    "example": info.kind.example(RequestId(1)),
                })
            })
            .collect();
        serde_json::to_writer_pretty(&mut *out, &list)?;
        writeln!(out)?;
    } else {
        for info in registry() {
            writeln!(
                out,
                "{:<20} -> {:<16} {}",
                info.name,
                info.reply.name(),
                info.summary
            )?;
        }
    }
    Ok(())
}

fn receive(opts: &Opts, out: &mut impl Write, seconds: Option<u64>) -> Result<()> {
    let mut client = Client::start(opts)?;
    client.drain_startup(|_| Ok(()))?;
    // Make sure an account is linked, so this does not wait forever on nothing.
    let accounts = client.request(
        Command::ListAccounts {
            request_id: RequestId(1),
        },
        |_| Ok(()),
    )?;
    match accounts {
        Event::Accounts { accounts, .. } if accounts.is_empty() => {
            bail!("no account is linked; run `lunfa-cli link` first")
        }
        Event::Accounts { .. } => {}
        Event::Error { message, .. } => bail!("{message}"),
        other => bail!("the core answered list_accounts with {:?}", other.kind()),
    }
    // To stop after a while, queue a ping then; its answer ends the loop below.
    const STOP: RequestId = RequestId(u64::MAX);
    if let Some(seconds) = seconds {
        let sender = client.sender.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(seconds));
            // If the core is gone, the loop below has ended already.
            let _ = sender.submit_blocking(Command::Ping { request_id: STOP });
        });
    }
    loop {
        let event = client.next_event()?;
        match event {
            Event::MessageAdded {
                account, message, ..
            } => {
                let from = if message.from_me {
                    "me"
                } else {
                    message.sender_name.as_deref().unwrap_or("?")
                };
                // The account first: with two accounts linked, which one got it.
                writeln!(out, "{account}\t{}\t{from}\t{}", message.chat, message.text)?;
                out.flush().context("could not write to stdout")?;
            }
            Event::Pong { request_id } if request_id == STOP => break,
            _ => {}
        }
    }
    client.finish()
}

/// What `send` attaches.
struct Files<'a> {
    paths: &'a [std::path::PathBuf],
    view_once: bool,
    voice: bool,
}

fn send(
    opts: &Opts,
    out: &mut impl Write,
    chat: ChatId,
    account: Option<AccountId>,
    quote: Option<MessageId>,
    attach: Files<'_>,
    text: String,
) -> Result<()> {
    let Files {
        paths: files,
        view_once,
        voice,
    } = attach;
    let mut client = Client::start(opts)?;
    client.drain_startup(|_| Ok(()))?;
    let account = match account {
        Some(account) => account,
        None => only_account(&mut client)?,
    };
    let command = if files.is_empty() {
        Command::SendText {
            request_id: RequestId(2),
            account,
            chat,
            text,
            quote,
            mentions: Vec::new(),
        }
    } else {
        // The core wants absolute paths: it may run with another working directory.
        let files = files
            .iter()
            .map(|f| {
                std::path::absolute(f)
                    .map(|f| f.display().to_string())
                    .with_context(|| format!("can't resolve {}", f.display()))
            })
            .collect::<Result<_>>()?;
        Command::SendFiles {
            request_id: RequestId(2),
            account,
            chat,
            files,
            text,
            quote,
            view_once,
            voice,
            duration_ms: None,
        }
    };
    let answer = client.request(command, |_| Ok(()))?;
    let sent = match answer {
        Event::MessageSent { message, .. } => message,
        Event::Error { code, message, .. } => {
            client.finish()?;
            bail!("{message} ({})", <&str>::from(code))
        }
        other => {
            client.finish()?;
            bail!("the core answered the send with {:?}", other.kind())
        }
    };
    // Files upload after the answer: wait until the message is sent or failed.
    let mut status = sent.status;
    while status == Some(MessageStatus::Sending) {
        if let Event::MessageUpdated { message, .. } = client.next_event()?
            && message.id == sent.id
        {
            status = message.status;
        }
    }
    client.finish()?;
    if status == Some(MessageStatus::Failed) {
        bail!(
            "could not send the message of {}: the upload failed",
            sent.sent_at_ms
        );
    }
    // Its time only: the message id holds the recipient's service id.
    writeln!(out, "sent: {}", sent.sent_at_ms)?;
    Ok(())
}

/// On Ctrl-C, asks the core to cancel the link `link` (it answers `cancelled` and
/// removes what the link made); a second Ctrl-C quits at once. Once the returned guard
/// is dropped (the link is over) it lets go of `sender`, since the core stops only once
/// every sender is gone, and a Ctrl-C quits at once: tokio's handler stays for the rest
/// of the process, so the default one never comes back.
fn cancel_on_ctrl_c(sender: CommandSender, link: RequestId) -> Result<CtrlCWatch> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("can't watch for Ctrl-C")?;
    let (over_tx, mut over_rx) = tokio::sync::oneshot::channel::<()>();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("ctrl-c".to_owned())
        .spawn(move || {
            rt.block_on(async move {
                let first = tokio::signal::ctrl_c();
                tokio::pin!(first);
                // Polled once so the handler is in place before the link starts.
                let early = poll_once(first.as_mut()).await;
                let _ready = ready_tx.send(());
                let caught = match early {
                    Some(result) => Some(result),
                    None => tokio::select! {
                        result = &mut first => Some(result),
                        _ = &mut over_rx => None,
                    },
                };
                let mut sender = Some(sender);
                if let Some(caught) = caught {
                    if caught.is_err() {
                        return;
                    }
                    // Nowhere to report a failed write: the cancel goes on anyway.
                    let _unreported = writeln!(
                        io::stderr(),
                        "\nCancelling the link… (Ctrl-C again quits at once)"
                    );
                    let cancel = Command::CancelLink {
                        request_id: RequestId(link.0.saturating_add(1)),
                        link,
                    };
                    if sender.take().is_none_or(|s| s.try_submit(cancel).is_err()) {
                        std::process::exit(130);
                    }
                }
                drop(sender);
                // From here, any Ctrl-C quits: during the cancel, the history wait, or
                // whatever the command does after the link.
                if tokio::signal::ctrl_c().await.is_ok() {
                    std::process::exit(130);
                }
            });
        })
        .context("can't watch for Ctrl-C")?;
    ready_rx
        .recv()
        .map_err(|_| anyhow!("can't watch for Ctrl-C"))?;
    Ok(CtrlCWatch {
        over: Some(over_tx),
    })
}

/// Tells [`cancel_on_ctrl_c`]'s watch that the link is over when dropped.
struct CtrlCWatch {
    over: Option<tokio::sync::oneshot::Sender<()>>,
}

impl Drop for CtrlCWatch {
    fn drop(&mut self) {
        if let Some(over) = self.over.take() {
            let _gone = over.send(());
        }
    }
}

/// Polls `future` once: its output if it was ready, `None` if not.
async fn poll_once<F: std::future::Future + Unpin>(future: F) -> Option<F::Output> {
    let mut future = future;
    std::future::poll_fn(|cx| {
        std::task::Poll::Ready(match std::pin::Pin::new(&mut future).poll(cx) {
            std::task::Poll::Ready(output) => Some(output),
            std::task::Poll::Pending => None,
        })
    })
    .await
}

/// `video`: opens the video, prints `url<TAB>type<TAB>bytes`, serves it until Ctrl-C or
/// `seconds`, then closes it.
fn video(
    opts: &Opts,
    out: &mut impl Write,
    chat: ChatId,
    message: MessageId,
    attachment: AttachmentId,
    account: Option<AccountId>,
    seconds: Option<u64>,
) -> Result<()> {
    let mut client = Client::start(opts)?;
    client.drain_startup(|_| Ok(()))?;
    let account = match account {
        Some(account) => account,
        None => only_account(&mut client)?,
    };
    let open = Command::OpenVideo {
        request_id: RequestId(2),
        account,
        chat,
        message,
        attachment,
    };
    let (url, content_type, size_bytes) = match client.request(open, |_| Ok(()))? {
        Event::VideoReady {
            url,
            content_type,
            size_bytes,
            ..
        } => (url, content_type, size_bytes),
        Event::Error { code, message, .. } => {
            client.finish()?;
            bail!("{message} ({})", <&str>::from(code))
        }
        other => {
            client.finish()?;
            bail!("the core answered open_video with {:?}", other.kind())
        }
    };
    // The URL carries the token: it goes to stdout for the person, never to the log.
    writeln!(out, "{url}\t{content_type}\t{size_bytes}")?;
    out.flush().context("could not write to stdout")?;
    // As in `receive`: a ping queued for later ends the wait.
    const STOP: RequestId = RequestId(u64::MAX);
    if let Some(seconds) = seconds {
        let sender = client.sender.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(seconds));
            let _ = sender.submit_blocking(Command::Ping { request_id: STOP });
        });
    }
    loop {
        if let Event::Pong { request_id } = client.next_event()?
            && request_id == STOP
        {
            break;
        }
    }
    client.request(
        Command::CloseVideo {
            request_id: RequestId(3),
            url,
        },
        |_| Ok(()),
    )?;
    client.finish()
}

/// `import --backup`: reads the recovery key from `input`, starts the import, and prints
/// where it got to.
fn import_backup(
    opts: &Opts,
    out: &mut impl Write,
    mut input: impl io::BufRead,
    folder: &std::path::Path,
    account: Option<AccountId>,
    media: lunfa_core::backup::BackupMedia,
) -> Result<()> {
    use lunfa_core::backup::RecoveryKey;
    use lunfa_core::{ErrorCode, HistoryImport};

    let folder = std::path::absolute(folder)
        .with_context(|| format!("can't resolve {}", folder.display()))?
        .display()
        .to_string();
    if io::IsTerminal::is_terminal(&io::stdin()) {
        // No hidden prompt without another dependency: say so, and offer the pipe.
        let mut err = io::stderr().lock();
        write!(
            err,
            "Recovery key (64 letters and digits; it shows as you type, or pipe it in): "
        )
        .and_then(|()| err.flush())
        .context("could not write to stderr")?;
    }
    let mut line = String::new();
    input
        .read_line(&mut line)
        .context("could not read the recovery key from stdin")?;
    let key = RecoveryKey::new(line).map_err(|err| anyhow::anyhow!("{err}"))?;

    let mut client = Client::start(opts)?;
    client.drain_startup(|_| Ok(()))?;
    let account = match account {
        Some(account) => account,
        None => only_account(&mut client)?,
    };
    let command = Command::ImportBackup {
        request_id: RequestId(2),
        account: account.clone(),
        folder,
        recovery_key: key,
        media,
    };
    match client.request(command, |_| Ok(()))? {
        Event::BackupImportStarted { snapshot, .. } => {
            writeln!(out, "importing: {snapshot}")?;
            out.flush().context("could not write to stdout")?;
        }
        Event::Error { code, message, .. } => {
            client.finish()?;
            if code == ErrorCode::NotAllowed {
                bail!("{message}");
            }
            bail!("{message} ({})", <&str>::from(code))
        }
        other => {
            client.finish()?;
            bail!("the core answered import_backup with {:?}", other.kind())
        }
    }
    let end = loop {
        if let Event::BackupImport {
            account: of,
            progress,
        } = client.next_event()?
            && of == account
        {
            match progress {
                HistoryImport::Done { .. } | HistoryImport::Failed { .. } => break progress,
                HistoryImport::CopyingMedia {
                    copied_files,
                    left_files,
                    total_files,
                    ..
                } if copied_files.saturating_add(left_files) == total_files => {
                    writeln!(
                        out,
                        "copied: {copied_files} photos and files ({left_files} left in the backup folder)"
                    )?;
                }
                _ => {}
            }
        }
    };
    client.finish()?;
    match end {
        HistoryImport::Done {
            chats,
            messages,
            skipped,
        } => {
            writeln!(
                out,
                "imported: {chats} chats, {messages} messages ({skipped} left out: disappearing, view-once and the like)"
            )?;
            Ok(())
        }
        HistoryImport::Failed { reason } => bail!(
            "the import stopped ({}); what was saved stays, and importing again fills the rest",
            <&str>::from(reason)
        ),
        _ => Ok(()),
    }
}

/// `backup --to`: makes a backup and prints where it got to.
fn create_backup(
    opts: &Opts,
    out: &mut impl Write,
    folder: &std::path::Path,
    account: Option<AccountId>,
) -> Result<()> {
    use lunfa_core::backup::BackupCreation;

    let folder = std::path::absolute(folder)
        .with_context(|| format!("can't resolve {}", folder.display()))?
        .display()
        .to_string();
    let mut client = Client::start(opts)?;
    client.drain_startup(|_| Ok(()))?;
    let account = match account {
        Some(account) => account,
        None => only_account(&mut client)?,
    };
    let command = Command::CreateBackup {
        request_id: RequestId(2),
        account: account.clone(),
        folder,
    };
    match client.request(command, |_| Ok(()))? {
        Event::BackupCreateStarted { .. } => {}
        Event::Error { code, message, .. } => {
            client.finish()?;
            bail!("{message} ({})", <&str>::from(code))
        }
        other => {
            client.finish()?;
            bail!("the core answered create_backup with {:?}", other.kind())
        }
    }
    let end = loop {
        if let Event::BackupCreate {
            account: of,
            progress,
        } = client.next_event()?
            && of == account
        {
            match progress {
                BackupCreation::WaitingForPhone => {
                    writeln!(
                        out,
                        "asking the phone for the key backups need: keep Signal open on it"
                    )?;
                    out.flush().context("could not write to stdout")?;
                }
                BackupCreation::Done { .. } | BackupCreation::Failed { .. } => break progress,
                _ => {}
            }
        }
    };
    client.finish()?;
    match end {
        BackupCreation::Done {
            snapshot,
            folder,
            chats,
            messages,
            skipped,
            files,
            files_left_out,
        } => {
            writeln!(out, "made: {folder}/{snapshot}")?;
            writeln!(
                out,
                "  {chats} chats, {messages} messages ({skipped} left out: disappearing, view-once, stickers and the like)"
            )?;
            writeln!(
                out,
                "  {files} photos and files ({files_left_out} Lunfa couldn't read are only described)"
            )?;
            Ok(())
        }
        BackupCreation::Failed { reason } => bail!(
            "no backup was made ({}); nothing was left in the folder",
            <&str>::from(reason)
        ),
        _ => Ok(()),
    }
}

/// The one linked account, or an error saying to pick one.
fn only_account(client: &mut Client) -> Result<AccountId> {
    let answer = client.request(
        Command::ListAccounts {
            request_id: RequestId(1),
        },
        |_| Ok(()),
    )?;
    let Event::Accounts { accounts, .. } = answer else {
        if let Event::Error { message, .. } = answer {
            bail!("{message}");
        }
        bail!("the core answered list_accounts with {:?}", answer.kind());
    };
    match accounts.as_slice() {
        [] => bail!("no account is linked; run `lunfa-cli link` first"),
        [only] => Ok(only.id.clone()),
        _ => bail!("several accounts are linked; pick one with --account"),
    }
}

fn session(opts: &Opts, input: impl BufRead, out: &mut impl Write) -> Result<()> {
    let mut client = Client::start(opts)?;
    let mut print = |event: &Event| -> Result<()> {
        writeln!(out, "{}", encode_event(event))?;
        out.flush().context("could not write to stdout")
    };
    client.drain_startup(&mut print)?;

    for line in input.lines() {
        let line = line.context("could not read stdin")?;
        if line.trim().is_empty() {
            continue;
        }
        match decode_command(&line) {
            Ok(command) => {
                let answer = client.request(command, &mut print)?;
                print(&answer)?;
            }
            Err(err) => print(&err.into_event())?,
        }
    }
    client.finish()
}

/// What [`session_concurrent`]'s reader hands the printer.
enum Read {
    /// A command was handed to the core: its answer is owed.
    Asked(lunfa_core::RequestId),
    /// An answer of the reader's own: a line that isn't a command, or a full queue.
    Answered(Box<Event>),
}

/// [`session`] with every line handed to the core as it is read.
fn session_concurrent(
    opts: &Opts,
    input: impl BufRead + Send + 'static,
    out: &mut impl Write,
) -> Result<()> {
    let mut client = Client::start(opts)?;
    let mut print = |event: &Event| -> Result<()> {
        writeln!(out, "{}", encode_event(event))?;
        out.flush().context("could not write to stdout")
    };
    client.drain_startup(&mut print)?;
    let sender = client.sender.clone();
    let (read_tx, read_rx) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || -> Result<()> {
        for line in input.lines() {
            let line = line.context("could not read stdin")?;
            if line.trim().is_empty() {
                continue;
            }
            let read = match decode_command(&line) {
                Ok(command) => {
                    let id = command.request_id();
                    // Owed before it is asked, so its answer is never early.
                    let _ = read_tx.send(Read::Asked(id));
                    match sender.submit_blocking(command) {
                        Ok(()) => continue,
                        Err(err) => Read::Answered(Box::new(err.into_event())),
                    }
                }
                Err(err) => Read::Answered(Box::new(err.into_event())),
            };
            let _ = read_tx.send(read);
        }
        Ok(())
    });
    let mut owed = std::collections::HashMap::<lunfa_core::RequestId, usize>::new();
    // Takes in what the reader did; prints its own answers. Asked comes before the
    // core's answer can, so it is always taken in first.
    let take_in = |read: Read,
                   owed: &mut std::collections::HashMap<lunfa_core::RequestId, usize>|
     -> Option<Event> {
        match read {
            Read::Asked(id) => {
                *owed.entry(id).or_default() += 1;
                None
            }
            Read::Answered(event) => Some(*event),
        }
    };
    loop {
        while let Ok(read) = read_rx.try_recv() {
            if let Some(event) = take_in(read, &mut owed) {
                print(&event)?;
            }
        }
        if owed.is_empty() {
            if reader.is_finished() {
                // Anything it said last is in the channel by now.
                match read_rx.try_recv() {
                    Ok(read) => {
                        if let Some(event) = take_in(read, &mut owed) {
                            print(&event)?;
                        }
                        continue;
                    }
                    Err(_) => break,
                }
            }
            if let Ok(read) = read_rx.recv_timeout(std::time::Duration::from_millis(50))
                && let Some(event) = take_in(read, &mut owed)
            {
                print(&event)?;
            }
            continue;
        }
        let event = client.next_event()?;
        while let Ok(read) = read_rx.try_recv() {
            if let Some(event) = take_in(read, &mut owed) {
                print(&event)?;
            }
        }
        if let Some(id) = event.request_id() {
            settle(&mut owed, id);
        }
        print(&event)?;
    }
    reader
        .join()
        .map_err(|_| anyhow!("the stdin reader stopped"))??;
    client.finish()
}

/// One answer to `id` came: one fewer owed.
fn settle(
    owed: &mut std::collections::HashMap<lunfa_core::RequestId, usize>,
    id: lunfa_core::RequestId,
) {
    if let Some(left) = owed.get_mut(&id) {
        *left -= 1;
        if *left == 0 {
            owed.remove(&id);
        }
    }
}

/// A core plus the receiving end of its events, used synchronously.
struct Client {
    core: Core,
    sender: CommandSender,
    events: mpsc::Receiver<Event>,
    /// The startup step [`Client::drain_startup`] waits for.
    wait_for: StartupState,
}

impl Client {
    fn start(opts: &Opts) -> Result<Self> {
        Self::start_with_history(opts, None)
    }

    /// Like [`Client::start`]; with `history`, the presage backend asks for message
    /// history when linking and reports on it there.
    fn start_with_history(
        opts: &Opts,
        history: Option<std::sync::mpsc::Sender<HistoryReport>>,
    ) -> Result<Self> {
        let allow = allow_list(opts)?;
        let (core, events) = match opts.backend {
            BackendChoice::Fake => Core::spawn_with(allow, FakeBackend::new),
            BackendChoice::Demo => Core::spawn_with(allow, FakeBackend::demo),
            BackendChoice::Presage => {
                let root = lunfa_core::storage::data_root(opts.data_dir.as_deref())?;
                let dir = lunfa_core::storage::open_server_dir(&root, opts.servers)?;
                let server = opts.servers;
                // Opens each account's app database with its key from the OS keyring.
                let plan = lunfa_core::startup::StartupPlan {
                    server,
                    server_dir: dir.clone(),
                    store: lunfa_core::secrets::OsSecretStore::new(),
                };
                Core::spawn_with_startup(allow, Some(plan), move || {
                    let backend = PresageBackend::new(server, dir);
                    match history {
                        Some(report) => backend.with_history_transfer(report),
                        None => backend,
                    }
                })
            }
        }
        .context("could not start the core")?;
        let sender = core.sender();
        // The fakes reach ready on their own, so wait for it: the output stays the same
        // every run. Signal may be unreachable: wait only for the databases, and let each
        // command wait for what it needs.
        let wait_for = match opts.backend {
            BackendChoice::Fake | BackendChoice::Demo => StartupState::Ready,
            BackendChoice::Presage => StartupState::ShowCachedUi,
        };
        Ok(Self {
            core,
            sender,
            events,
            wait_for,
        })
    }

    /// Passes the startup events to `on_event` until startup reaches the step this
    /// client waits for, or stops at a failure. A failure (an account whose app database
    /// did not open, say) is not fatal here: the core logs it as a warning on stderr, and
    /// commands still work.
    fn drain_startup(&mut self, mut on_event: impl FnMut(&Event) -> Result<()>) -> Result<()> {
        loop {
            let event = self.next_event()?;
            on_event(&event)?;
            if let Event::StartupState { state, failure, .. } = &event {
                // The core has logged the failure as a warning (with the account).
                if failure.is_some() {
                    return Ok(());
                }
                if *state >= self.wait_for {
                    return Ok(());
                }
            }
        }
    }

    /// Sends one command and returns its answer. Events that are not the answer go to
    /// `on_event` as they arrive.
    fn request(
        &mut self,
        command: Command,
        mut on_event: impl FnMut(&Event) -> Result<()>,
    ) -> Result<Event> {
        let id = command.request_id();
        if let Err(err) = self.sender.submit_blocking(command) {
            return Ok(err.into_event());
        }
        loop {
            let event = self.next_event()?;
            if event.request_id() == Some(id) {
                return Ok(event);
            }
            on_event(&event)?;
        }
    }

    /// Waits for the history transfer's report, dropping the events that arrive
    /// meanwhile (messages received while waiting stay in the account's store).
    fn wait_for_history(
        &mut self,
        report: &std::sync::mpsc::Receiver<HistoryReport>,
    ) -> Result<HistoryReport> {
        use std::sync::mpsc::RecvTimeoutError;
        loop {
            match report.recv_timeout(std::time::Duration::from_millis(200)) {
                Ok(report) => return Ok(report),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    bail!("the history transfer stopped without a report")
                }
            }
            while let Ok(event) = self.events.try_recv() {
                drop(event);
            }
        }
    }

    /// The next event. Blocks: this binary has no async code.
    fn next_event(&mut self) -> Result<Event> {
        self.events
            .blocking_recv()
            .ok_or_else(|| anyhow!("the core stopped unexpectedly"))
    }

    fn finish(self) -> Result<()> {
        let Self {
            core,
            sender,
            events,
            ..
        } = self;
        drop(sender);
        drop(events);
        core.finish().context("the core did not stop cleanly")
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn printed(report: HistoryReport) -> (bool, String) {
        let mut out = Vec::new();
        let ok = print_history(&mut out, report).is_ok();
        (ok, String::from_utf8(out).unwrap())
    }

    #[test]
    fn a_read_archive_prints_counts_only() {
        let summary = ArchiveSummary {
            version: 1,
            encrypted_bytes: 4096,
            plain_bytes: 9000,
            frames: BTreeMap::from([("account", 1), ("chat", 2), ("chat_item", 5)]),
            recipients: BTreeMap::from([("contact", 1), ("self", 1)]),
            chats: 2,
            chats_with_items: 1,
            items: 5,
            item_kinds: BTreeMap::from([("standard_message", 4), ("update_message", 1)]),
            directions: BTreeMap::from([("incoming", 3), ("outgoing", 2)]),
            edited: 1,
            orphan_items: 0,
        };
        let imported = ImportReport {
            chats: 2,
            messages_inserted: 3,
            messages_merged: 1,
            reactions: 2,
            edited: 0,
            skipped: BTreeMap::from([("disappearing", 1)]),
        };
        let (ok, out) = printed(Ok(HistoryTransfer::Imported(summary, imported)));
        assert!(ok);
        assert_eq!(
            out,
            "history: read the archive (4096 bytes, Backups.proto version 1); imported\n  \
             chats: 2 (1 with items)\n  \
             messages: 4 (chat items 5, edited 1, without a chat 0)\n  \
             item kinds: standard_message 4, update_message 1\n  \
             directions: incoming 3, outgoing 2\n  \
             recipients: contact 1, self 1\n  \
             frames: account 1, chat 2, chat_item 5\n\
             imported: 2 chats, 3 new messages, 1 already here, 2 reactions\n  \
             skipped: disappearing 1\n"
        );
    }

    #[test]
    fn an_archive_with_no_database_to_go_to_is_a_failure() {
        let (ok, out) = printed(Ok(HistoryTransfer::Read(ArchiveSummary::default())));
        assert!(!ok);
        assert!(out.contains("nothing imported"), "{out}");
    }

    #[test]
    fn an_empty_archive_says_none() {
        let (ok, out) = printed(Ok(HistoryTransfer::Imported(
            ArchiveSummary::default(),
            ImportReport::default(),
        )));
        assert!(ok);
        assert!(out.contains("item kinds: none"), "{out}");
    }

    #[test]
    fn the_users_choices_succeed_and_failures_do_not() {
        assert!(printed(Ok(HistoryTransfer::NotOffered)).0);
        assert!(printed(Ok(HistoryTransfer::ContinueWithoutUpload)).0);
        assert!(!printed(Ok(HistoryTransfer::RelinkRequested)).0);
        assert!(!printed(Ok(HistoryTransfer::TimedOut)).0);
        assert!(!printed(Err(lunfa_core::BackendError::new("no network"))).0);
    }
}
