//! Show log (`get_log`) holds no message text and no database key, even when a library
//! logs them below `info`.
//!
//! Its own test binary, because it installs a global tracing subscriber: the core thread
//! and sqlx's worker thread log where a thread-local subscriber would not see them.

use lunfa_core::db::{APP_DB_FILE, AppDb, DbKey};
use lunfa_core::{AccountId, ChatId, Command, Core, Event, FakeBackend, RequestId, StartupState};
use tracing_subscriber::layer::SubscriberExt as _;

const TEXT: &str = "the-secret-message-text";
const PASSPHRASE: &str = "the-secret-passphrase";

#[test]
fn the_memory_log_keeps_lunfa_lines_but_no_text_or_key() {
    tracing::subscriber::set_global_default(
        tracing_subscriber::registry()
            .with(tracing_subscriber::filter::filter_fn(
                lunfa_core::logging::may_log,
            ))
            .with(lunfa_core::logging::memory_layer()),
    )
    .unwrap();

    // A library logging a message body at debug, as libsignal-service does.
    tracing::debug!(target: "libsignal_service::sender", body = TEXT, "not syncing to self");

    // The database key goes through sqlx, which logs its statements.
    let dir = tempfile::tempdir().unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let db = AppDb::open(
            &dir.path().join(APP_DB_FILE),
            &DbKey::from_bytes([0xab; 32]),
        )
        .await
        .unwrap();
        db.close().await;
    });

    // A send through the core, and Show log through the same core.
    let (core, mut events) = Core::spawn(FakeBackend::demo_static).unwrap();
    let sender = core.sender();
    while !matches!(
        events.blocking_recv(),
        Some(Event::StartupState {
            state: StartupState::Ready,
            ..
        })
    ) {}
    sender
        .submit_blocking(Command::SendText {
            request_id: RequestId(1),
            account: AccountId::try_from(lunfa_core::DEMO_ACCOUNT).unwrap(),
            chat: ChatId::try_from("chat-ana").unwrap(),
            text: TEXT.into(),
            quote: None,
            mentions: Vec::new(),
        })
        .unwrap();
    sender
        .submit_blocking(Command::UsePassphrase {
            request_id: RequestId(3),
            passphrase: lunfa_core::passphrase::Passphrase::new(PASSPHRASE.into()),
        })
        .unwrap();
    sender
        .submit_blocking(Command::GetLog {
            request_id: RequestId(2),
            limit: lunfa_core::LOG_LINES_MAX,
        })
        .unwrap();
    let lines = loop {
        match events.blocking_recv() {
            Some(Event::Log { lines, .. }) => break lines,
            Some(_) => {}
            None => panic!("the core stopped"),
        }
    };
    drop(sender);
    core.shutdown().unwrap();

    let all = lines.join("\n");
    // The capture has teeth: the core's own info lines are there.
    assert!(all.contains("core started"), "{all}");
    for needle in [
        TEXT,
        PASSPHRASE,
        "ABABABABABABABAB",
        "ababababababab",
        "PRAGMA key",
    ] {
        assert!(!all.contains(needle), "Show log shows {needle:?}:\n{all}");
    }
}
