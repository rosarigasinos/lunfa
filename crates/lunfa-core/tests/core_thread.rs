//! The core thread end to end: startup event, every registry command answered once,
//! errors carried back, clean shutdown.

#![cfg(test)]

use std::time::{Duration, Instant};

use lunfa_core::{
    AccountId, AccountSummary, Command, Core, ErrorCode, Event, FAKE_LINK_URL, FakeBackend,
    RequestId, StartupState, registry,
};

fn link(request_id: u64, timeout_secs: u32) -> Command {
    Command::LinkDevice {
        request_id: RequestId(request_id),
        device_name: "Lunfa".into(),
        timeout_secs,
        history: true,
        account: None,
    }
}

#[test]
fn link_sends_the_url_first_then_the_answer_and_the_account_is_listed() {
    let (core, mut events) = Core::spawn(FakeBackend::new).unwrap();
    let _startup = until_ready_or_failed(&mut events);
    let sender = core.sender();
    sender.submit_blocking(link(1, 5)).unwrap();
    assert_eq!(
        events.blocking_recv(),
        Some(Event::LinkUrl {
            for_request: RequestId(1),
            url: FAKE_LINK_URL.into(),
            expires_in_secs: lunfa_core::LINK_CODE_SECS,
        })
    );
    let Some(Event::Linked {
        request_id,
        account,
    }) = events.blocking_recv()
    else {
        panic!("expected linked");
    };
    assert_eq!(request_id, RequestId(1));
    sender
        .submit_blocking(Command::ListAccounts {
            request_id: RequestId(2),
        })
        .unwrap();
    assert_eq!(
        events.blocking_recv(),
        Some(Event::Accounts {
            request_id: RequestId(2),
            accounts: vec![account]
        })
    );
    core.shutdown().unwrap();
}

#[test]
fn a_phone_that_never_scans_times_out() {
    let (core, mut events) = Core::spawn(FakeBackend::hanging_link).unwrap();
    let _startup = until_ready_or_failed(&mut events);
    core.sender().submit_blocking(link(1, 1)).unwrap();
    assert!(matches!(
        events.blocking_recv(),
        Some(Event::LinkUrl { .. })
    ));
    let started = Instant::now();
    let answer = events.blocking_recv();
    assert!(
        matches!(
            answer,
            Some(Event::Error {
                request_id: Some(RequestId(1)),
                code: ErrorCode::Timeout,
                ..
            })
        ),
        "{answer:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(5));
    core.shutdown().unwrap();
}

#[test]
fn shutdown_interrupts_a_link_in_progress() {
    let (core, mut events) = Core::spawn(FakeBackend::hanging_link).unwrap();
    let _startup = until_ready_or_failed(&mut events);
    core.sender().submit_blocking(link(1, 900)).unwrap();
    assert!(matches!(
        events.blocking_recv(),
        Some(Event::LinkUrl { .. })
    ));
    let started = Instant::now();
    core.shutdown().unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "shutdown waited for the link"
    );
}

#[test]
fn first_event_is_the_pushed_startup_state() {
    let (core, mut events) = Core::spawn(FakeBackend::new).unwrap();
    assert!(matches!(
        events.blocking_recv(),
        Some(Event::StartupState {
            request_id: None,
            state: StartupState::ShowCachedUi,
            failure: None,
            ..
        })
    ));
    // A backend with no network is drained from the start.
    assert!(matches!(
        events.blocking_recv(),
        Some(Event::StartupState {
            request_id: None,
            state: StartupState::Ready,
            failure: None,
            ..
        })
    ));
    core.shutdown().unwrap();
}

type Events = tokio::sync::mpsc::Receiver<Event>;

/// Reads events until startup reaches `ready` or stops at a failure; returns them all.
fn until_ready_or_failed(events: &mut Events) -> Vec<Event> {
    let mut seen = Vec::new();
    loop {
        let event = events.blocking_recv().expect("the core stopped");
        let done = matches!(
            &event,
            Event::StartupState {
                state: StartupState::Ready,
                ..
            } | Event::StartupState {
                failure: Some(_),
                ..
            }
        );
        seen.push(event);
        if done {
            return seen;
        }
    }
}

fn states(events: &[Event]) -> Vec<StartupState> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::StartupState { state, .. } => Some(*state),
            _ => None,
        })
        .collect()
}

/// Sends `command` and returns its answer, keeping what was pushed meanwhile.
fn ask(core: &Core, events: &mut Events, command: Command, pushed: &mut Vec<Event>) -> Event {
    let id = command.request_id();
    core.sender().submit_blocking(command).unwrap();
    loop {
        let event = events.blocking_recv().expect("the core stopped");
        if event.request_id() == Some(id) {
            return event;
        }
        pushed.push(event);
    }
}

fn startup_state(id: u64) -> Command {
    Command::GetStartupState {
        request_id: RequestId(id),
    }
}

fn list_accounts(id: u64) -> Command {
    Command::ListAccounts {
        request_id: RequestId(id),
    }
}

fn retry(id: u64) -> Command {
    Command::RetryStartup {
        request_id: RequestId(id),
    }
}

#[test]
fn the_demo_drains_its_backlog_before_ready() {
    let (core, mut events) = Core::spawn(FakeBackend::demo).unwrap();
    let seen = until_ready_or_failed(&mut events);
    assert_eq!(
        states(&seen),
        [
            StartupState::ShowCachedUi,
            StartupState::Connect,
            StartupState::DrainQueue,
            StartupState::Ready
        ]
    );
    // Every backlog message arrives between drain_queue and ready.
    let drain = seen
        .iter()
        .position(|e| {
            matches!(
                e,
                Event::StartupState {
                    state: StartupState::DrainQueue,
                    ..
                }
            )
        })
        .unwrap();
    let added: Vec<usize> = seen
        .iter()
        .enumerate()
        .filter(|(_, e)| matches!(e, Event::MessageAdded { .. }))
        .map(|(i, _)| i)
        .collect();
    assert_eq!(added.len(), lunfa_core::fake::DEMO_BACKLOG, "{seen:?}");
    assert!(added.iter().all(|&i| i > drain), "{seen:?}");

    let mut pushed = Vec::new();
    let answer = ask(&core, &mut events, startup_state(1), &mut pushed);
    assert!(
        matches!(
            answer,
            Event::StartupState {
                state: StartupState::Ready,
                failure: None,
                ..
            }
        ),
        "{answer:?}"
    );
    assert!(
        states(&pushed).is_empty(),
        "ready comes once per run: {pushed:?}"
    );
    core.shutdown().unwrap();
}

#[test]
fn a_backend_that_never_drains_stays_in_drain_queue_and_still_answers() {
    let (core, mut events) = Core::spawn(FakeBackend::never_drains).unwrap();
    let mut seen = Vec::new();
    while states(&seen).last() != Some(&StartupState::DrainQueue) {
        seen.push(events.blocking_recv().unwrap());
    }
    assert_eq!(
        states(&seen),
        [
            StartupState::ShowCachedUi,
            StartupState::Connect,
            StartupState::DrainQueue
        ]
    );
    let mut pushed = Vec::new();
    let ping = ask(
        &core,
        &mut events,
        Command::Ping {
            request_id: RequestId(1),
        },
        &mut pushed,
    );
    assert_eq!(
        ping,
        Event::Pong {
            request_id: RequestId(1)
        }
    );
    std::thread::sleep(Duration::from_millis(200));
    let answer = ask(&core, &mut events, startup_state(2), &mut pushed);
    let Event::StartupState {
        state,
        elapsed_ms,
        failure,
        ..
    } = answer
    else {
        panic!("{answer:?}");
    };
    assert_eq!(state, StartupState::DrainQueue);
    assert_eq!(failure, None);
    assert!(elapsed_ms >= 200, "the step's time runs on: {elapsed_ms}");
    assert!(states(&pushed).is_empty(), "{pushed:?}");
    core.shutdown().unwrap();
}

#[test]
fn a_failed_connection_stops_startup_until_retried() {
    let (core, mut events) = Core::spawn(FakeBackend::demo_connect_fails_once).unwrap();
    let seen = until_ready_or_failed(&mut events);
    let Some(Event::StartupState {
        state,
        failure: Some(failure),
        ..
    }) = seen.last()
    else {
        panic!("{seen:?}");
    };
    assert_eq!(*state, StartupState::Connect);
    assert_eq!(failure.code, ErrorCode::Backend);
    assert_eq!(failure.account, None);
    assert!(failure.reason.contains("Retry"), "{}", failure.reason);

    // Nothing moves on its own.
    std::thread::sleep(Duration::from_millis(300));
    let mut pushed = Vec::new();
    let answer = ask(&core, &mut events, startup_state(1), &mut pushed);
    assert!(
        matches!(
            &answer,
            Event::StartupState {
                state: StartupState::Connect,
                failure: Some(_),
                ..
            }
        ),
        "{answer:?}"
    );
    assert!(states(&pushed).is_empty(), "{pushed:?}");

    let answer = ask(&core, &mut events, retry(2), &mut pushed);
    assert!(
        matches!(
            answer,
            Event::StartupState {
                request_id: Some(RequestId(2)),
                state: StartupState::Connect,
                failure: None,
                ..
            }
        ),
        "{answer:?}"
    );
    let rest = until_ready_or_failed(&mut events);
    assert_eq!(
        states(&rest),
        [StartupState::DrainQueue, StartupState::Ready],
        "{rest:?}"
    );
    core.shutdown().unwrap();
}

#[test]
fn retry_without_a_failure_changes_nothing() {
    let (core, mut events) = Core::spawn(FakeBackend::new).unwrap();
    let _ = until_ready_or_failed(&mut events);
    let mut pushed = Vec::new();
    let answer = ask(&core, &mut events, retry(1), &mut pushed);
    assert!(
        matches!(
            answer,
            Event::StartupState {
                state: StartupState::Ready,
                failure: None,
                ..
            }
        ),
        "{answer:?}"
    );
    assert!(pushed.is_empty(), "{pushed:?}");
    core.shutdown().unwrap();
}

#[test]
fn get_log_checks_its_limit() {
    let (core, mut events) = Core::spawn(FakeBackend::new).unwrap();
    let _ = until_ready_or_failed(&mut events);
    let mut pushed = Vec::new();
    for (n, limit) in [0, lunfa_core::LOG_LINES_MAX + 1].into_iter().enumerate() {
        let request_id = RequestId(u64::try_from(n).unwrap());
        let answer = ask(
            &core,
            &mut events,
            Command::GetLog { request_id, limit },
            &mut pushed,
        );
        assert!(
            matches!(
                answer,
                Event::Error {
                    code: ErrorCode::InvalidCommand,
                    ..
                }
            ),
            "{limit}: {answer:?}"
        );
    }
    let answer = ask(
        &core,
        &mut events,
        Command::GetLog {
            request_id: RequestId(9),
            limit: lunfa_core::LOG_LINES_MAX,
        },
        &mut pushed,
    );
    assert!(matches!(answer, Event::Log { .. }), "{answer:?}");
    core.shutdown().unwrap();
}

#[test]
fn every_registry_command_gets_exactly_its_reply() {
    // The examples use the demo account; the static demo pushes nothing on its own
    // except the chat row after send_text and the attachment's new state after
    // load_attachment, which are checked below.
    let (core, mut events) = Core::spawn(FakeBackend::demo_static).unwrap();
    let sender = core.sender();
    let _startup = until_ready_or_failed(&mut events);

    // send_files reads real files: point its example at one that exists.
    let dir = tempfile::tempdir().unwrap();
    let photo = dir.path().join("asado.jpg");
    std::fs::write(&photo, b"jpeg").unwrap();

    for (n, info) in registry().enumerate() {
        let id = RequestId(u64::try_from(n).unwrap() + 100);
        let mut example = info.kind.example(id);
        // Its example names the link just before it, which ended already: tested in
        // tests/linking.rs.
        // discard_voice_note's names a recording in a data folder this core doesn't
        // use: tested in tests/voice_notes.rs.
        if matches!(
            example,
            Command::CancelLink { .. } | Command::DiscardVoiceNote { .. }
        ) {
            continue;
        }
        if let Command::SendFiles { files, .. } = &mut example {
            *files = vec![photo.display().to_string()];
        }
        sender.submit_blocking(example).unwrap();
        let mut answer = events.blocking_recv().unwrap();
        while answer.request_id().is_none() {
            if let Event::LinkUrl { for_request, .. } = &answer {
                assert_eq!(*for_request, id, "progress names its command");
            }
            answer = events.blocking_recv().unwrap();
        }
        assert_eq!(answer.request_id(), Some(id), "{}", info.name);
        assert_eq!(
            answer.kind(),
            info.reply,
            "{} answered with {:?}",
            info.name,
            answer
        );
    }
    drop(sender);
    core.finish().unwrap();
    while let Some(extra) = events.blocking_recv() {
        assert!(
            matches!(
                extra,
                Event::ChatUpdated { .. } | Event::MessageUpdated { .. }
            ),
            "only pushed rows and messages may follow the answers: {extra:?}"
        );
    }
}

#[test]
fn backend_updates_are_pushed_without_a_request() {
    let (core, mut events) = Core::spawn(FakeBackend::demo).unwrap();
    let _startup = until_ready_or_failed(&mut events);
    core.sender()
        .submit_blocking(Command::SendText {
            request_id: RequestId(1),
            account: AccountId::try_from(lunfa_core::DEMO_ACCOUNT).unwrap(),
            chat: lunfa_core::ChatId::try_from("chat-martin").unwrap(),
            text: "dale".into(),
            quote: None,
            mentions: Vec::new(),
        })
        .unwrap();
    let mut seen = Vec::new();
    while seen.len() < 4 {
        let event = events.blocking_recv().unwrap();
        seen.push(event.kind());
    }
    use lunfa_core::EventKind as K;
    assert_eq!(
        seen,
        [
            K::MessageSent,
            K::ChatUpdated,
            K::MessageUpdated,
            K::MessageUpdated
        ],
        "answer, the chat row, then delivered and read"
    );
    core.shutdown().unwrap();
}

#[test]
fn backend_failures_become_error_events_with_the_request_id() {
    let (core, mut events) = Core::spawn(|| FakeBackend::failing("disk on fire")).unwrap();
    let _startup = until_ready_or_failed(&mut events);
    core.sender()
        .submit_blocking(Command::ListAccounts {
            request_id: RequestId(5),
        })
        .unwrap();
    assert_eq!(
        events.blocking_recv(),
        Some(Event::Error {
            request_id: Some(RequestId(5)),
            code: ErrorCode::Backend,
            message: "disk on fire".into()
        })
    );
    core.shutdown().unwrap();
}

#[test]
fn accounts_come_back_in_order() {
    let accounts: Vec<_> = ["acc-1", "acc-2"]
        .into_iter()
        .map(|id| AccountSummary {
            id: AccountId::try_from(id).unwrap(),
            name: None,
            problem: None,
        })
        .collect();
    let expected = accounts.clone();
    let (core, mut events) = Core::spawn(move || FakeBackend::with_accounts(accounts)).unwrap();
    let _startup = until_ready_or_failed(&mut events);
    core.sender()
        .submit_blocking(Command::ListAccounts {
            request_id: RequestId(1),
        })
        .unwrap();
    assert_eq!(
        events.blocking_recv(),
        Some(Event::Accounts {
            request_id: RequestId(1),
            accounts: expected
        })
    );
    core.shutdown().unwrap();
}

#[test]
fn a_full_queue_says_busy_instead_of_blocking() {
    let (core, events) = Core::spawn(FakeBackend::new).unwrap();
    let sender = core.sender();
    // Nobody reads events, so the core stalls and the command queue fills up.
    let mut busy = None;
    for i in 0..10_000 {
        if let Err(err) = sender.try_submit(Command::Ping {
            request_id: RequestId(i),
        }) {
            busy = Some(err.into_event());
            break;
        }
    }
    let Some(Event::Error {
        code, request_id, ..
    }) = busy
    else {
        panic!("queue never filled: {busy:?}");
    };
    assert_eq!(code, ErrorCode::Busy);
    assert!(request_id.is_some());
    core.shutdown().unwrap();
    drop(events);
}

#[test]
fn after_shutdown_submits_say_unavailable() {
    let (core, _events) = Core::spawn(FakeBackend::new).unwrap();
    let sender = core.sender();
    core.shutdown().unwrap();
    let err = sender
        .try_submit(Command::Ping {
            request_id: RequestId(1),
        })
        .unwrap_err()
        .into_event();
    assert!(
        matches!(
            err,
            Event::Error {
                code: ErrorCode::Unavailable,
                ..
            }
        ),
        "{err:?}"
    );
}

/// Uses about `depth` × 64 KiB of stack, the way presage's deep futures do when a
/// message is decrypted in a debug build.
#[inline(never)]
fn deep(depth: u32) -> u8 {
    let frame = std::hint::black_box([depth.to_le_bytes()[0]; 64 * 1024]);
    if depth == 0 {
        return frame[0];
    }
    deep(depth - 1).wrapping_add(std::hint::black_box(frame[frame.len() - 1]))
}

#[test]
fn the_core_thread_has_room_for_deep_futures() {
    // 48 frames of at least 64 KiB (more in debug builds, which copy the buffer): far
    // past the default 2 MiB thread stack, well inside the core's.
    let (core, mut events) = Core::spawn(|| {
        std::hint::black_box(deep(48));
        FakeBackend::new()
    })
    .unwrap();
    assert!(matches!(
        events.blocking_recv(),
        Some(Event::StartupState { .. })
    ));
    core.shutdown().unwrap();
}

#[test]
fn a_stuck_blocking_call_does_not_hang_shutdown() {
    // A keyring call on macOS or Windows runs on the blocking pool and can't be
    // cancelled; dropping the runtime would wait for it forever.
    let (core, mut events) = Core::spawn(|| {
        drop(tokio::task::spawn_blocking(|| {
            std::thread::sleep(Duration::from_secs(3_600));
        }));
        FakeBackend::new()
    })
    .unwrap();
    let _startup = until_ready_or_failed(&mut events);
    let started = Instant::now();
    core.shutdown().unwrap();
    assert!(
        started.elapsed() < lunfa_core::engine::RUNTIME_SHUTDOWN_LIMIT + Duration::from_secs(5),
        "shutdown took {:?}",
        started.elapsed()
    );
}

mod startup {
    use super::*;
    use lunfa_core::SendAllowList;
    use lunfa_core::Server;
    use lunfa_core::db::APP_DB_FILE;
    use lunfa_core::secrets::{MemorySecretStore, SecretName, SecretStore, StoreError};
    use lunfa_core::startup::StartupPlan;
    use std::sync::atomic::{AtomicBool, Ordering};
    use zeroize::Zeroizing;

    fn accounts() -> Vec<AccountSummary> {
        vec![AccountSummary {
            id: AccountId::try_from("acc-1").unwrap(),
            name: None,
            problem: None,
        }]
    }

    /// A keyring whose first read fails, then works.
    #[derive(Debug, Default)]
    struct FailsOnce {
        failed: AtomicBool,
        inner: MemorySecretStore,
    }

    impl SecretStore for FailsOnce {
        fn prompts_on_access(&self) -> bool {
            false
        }

        async fn unlock(&self) -> Result<(), StoreError> {
            Ok(())
        }

        async fn get(&self, name: &SecretName) -> Result<Option<Zeroizing<Vec<u8>>>, StoreError> {
            if self.failed.swap(true, Ordering::SeqCst) {
                self.inner.get(name).await
            } else {
                Err(StoreError::Failed("the test keyring fails once".into()))
            }
        }

        async fn set(&self, name: &SecretName, secret: &[u8]) -> Result<(), StoreError> {
            self.inner.set(name, secret).await
        }
    }

    /// A keyring that is locked and whose unlock prompt is dismissed, until the test
    /// unlocks it some other way (as from the keyring's own window).
    #[derive(Debug, Default)]
    struct Locked {
        unlocked: std::sync::Arc<AtomicBool>,
        inner: MemorySecretStore,
    }

    impl SecretStore for Locked {
        fn prompts_on_access(&self) -> bool {
            false
        }

        async fn unlock(&self) -> Result<(), StoreError> {
            if self.unlocked.load(Ordering::SeqCst) {
                Ok(())
            } else {
                Err(StoreError::Failed("the unlock prompt was dismissed".into()))
            }
        }

        async fn is_locked(&self) -> Result<Option<bool>, StoreError> {
            Ok(Some(!self.unlocked.load(Ordering::SeqCst)))
        }

        async fn get(&self, name: &SecretName) -> Result<Option<Zeroizing<Vec<u8>>>, StoreError> {
            self.inner.get(name).await
        }

        async fn set(&self, name: &SecretName, secret: &[u8]) -> Result<(), StoreError> {
            self.inner.set(name, secret).await
        }
    }

    #[test]
    fn a_locked_keyring_is_waited_on_and_startup_goes_on_once_it_is_unlocked() {
        let dir = tempfile::tempdir().unwrap();
        let store = Locked::default();
        let unlocked = std::sync::Arc::clone(&store.unlocked);
        let (core, events, mut rx) = start(dir.path(), store);
        let Some(Event::StartupState {
            state,
            failure: Some(failure),
            ..
        }) = events.last()
        else {
            panic!("expected a failure, got {events:?}");
        };
        assert_eq!(*state, StartupState::Keyring);
        assert!(
            failure.reason.contains("unlock it and Lunfa goes on"),
            "{failure:?}"
        );

        // No Retry: unlocking is enough.
        unlocked.store(true, Ordering::SeqCst);
        let after = until_ready_or_failed(&mut rx);
        assert_eq!(
            states(&after),
            [
                StartupState::Keyring,
                StartupState::OpenDatabase,
                StartupState::ShowCachedUi,
                StartupState::Ready
            ]
        );
        assert!(dir.path().join("acc-1").join(APP_DB_FILE).exists());
        core.shutdown().unwrap();
    }

    #[test]
    fn a_keyring_that_cannot_tell_if_it_is_locked_waits_for_retry() {
        let dir = tempfile::tempdir().unwrap();
        let (core, events, mut rx) = start(dir.path(), FailsOnce::default());
        let Some(Event::StartupState {
            failure: Some(failure),
            ..
        }) = events.last()
        else {
            panic!("expected a failure, got {events:?}");
        };
        assert!(!failure.reason.contains("unlock it"), "{failure:?}");
        // Nothing starts the step again by itself.
        std::thread::sleep(Duration::from_millis(2_500));
        while let Ok(event) = rx.try_recv() {
            assert!(!matches!(event, Event::StartupState { .. }), "{event:?}");
        }
        core.shutdown().unwrap();
    }

    /// Starts a core with the keyring `store` over `dir`; returns the events up to ready
    /// or a failure, and the receiver for the rest.
    fn start<S: SecretStore + 'static>(
        dir: &std::path::Path,
        store: S,
    ) -> (Core, Vec<Event>, Events) {
        let plan = StartupPlan {
            server: Server::Staging,
            server_dir: dir.to_owned(),
            store,
        };
        let (core, mut events) =
            Core::spawn_with_startup(SendAllowList::default(), Some(plan), || {
                FakeBackend::with_accounts(accounts())
            })
            .unwrap();
        let seen = until_ready_or_failed(&mut events);
        (core, seen, events)
    }

    #[test]
    fn startup_opens_each_account_s_database_with_its_keyring_key() {
        let dir = tempfile::tempdir().unwrap();
        let (core, events, _rx) = start(dir.path(), MemorySecretStore::new());
        assert_eq!(
            states(&events),
            [
                StartupState::Keyring,
                StartupState::OpenDatabase,
                StartupState::ShowCachedUi,
                StartupState::Ready
            ]
        );
        assert!(events.iter().all(|e| !matches!(e, Event::Error { .. })));
        // The database steps name their account; the rest are about all of Lunfa.
        let about: Vec<Option<AccountId>> = events
            .iter()
            .filter_map(|e| match e {
                Event::StartupState { account, .. } => Some(account.clone()),
                _ => None,
            })
            .collect();
        let acc = Some(accounts()[0].id.clone());
        assert_eq!(about, [acc.clone(), acc, None, None]);
        assert!(dir.path().join("acc-1").join(APP_DB_FILE).exists());
        core.shutdown().unwrap();
    }

    /// One keyring shared by several cores and the test.
    #[derive(Debug, Clone, Default)]
    struct SharedStore(std::sync::Arc<MemorySecretStore>);

    impl SecretStore for SharedStore {
        fn prompts_on_access(&self) -> bool {
            false
        }
        async fn unlock(&self) -> Result<(), StoreError> {
            Ok(())
        }
        async fn get(&self, name: &SecretName) -> Result<Option<Zeroizing<Vec<u8>>>, StoreError> {
            self.0.get(name).await
        }
        async fn set(&self, name: &SecretName, secret: &[u8]) -> Result<(), StoreError> {
            self.0.set(name, secret).await
        }
        async fn delete(&self, name: &SecretName) -> Result<(), StoreError> {
            self.0.delete(name).await
        }
    }

    fn two_accounts() -> Vec<AccountSummary> {
        ["acc-1", "acc-2"]
            .into_iter()
            .map(|id| AccountSummary {
                id: AccountId::try_from(id).unwrap(),
                name: None,
                problem: None,
            })
            .collect()
    }

    fn start_two_with(dir: &std::path::Path, store: SharedStore) -> (Core, Vec<Event>, Events) {
        let plan = StartupPlan {
            server: Server::Staging,
            server_dir: dir.to_owned(),
            store,
        };
        let (core, mut events) =
            Core::spawn_with_startup(SendAllowList::default(), Some(plan), || {
                FakeBackend::with_accounts(two_accounts())
            })
            .unwrap();
        let seen = until_ready_or_failed(&mut events);
        (core, seen, events)
    }

    #[test]
    fn an_account_whose_key_is_gone_is_left_behind_and_the_others_open() {
        let dir = tempfile::tempdir().unwrap();
        let store = SharedStore::default();
        let (core, _, _rx) = start_two_with(dir.path(), store.clone());
        core.shutdown().unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let scope = lunfa_core::secrets::KeyringScope::open(dir.path()).unwrap();
        let first = SecretName::app_db(Server::Staging, &scope, &two_accounts()[0].id);
        let db_file = dir.path().join("acc-1").join(APP_DB_FILE);
        let before = std::fs::read(&db_file).unwrap();
        // acc-1's key is gone from the keyring; acc-2's is there.
        let key = rt.block_on(store.get(&first)).unwrap().unwrap();
        rt.block_on(store.delete(&first)).unwrap();

        let (core, events, mut rx) = start_two_with(dir.path(), store.clone());
        assert_eq!(
            states(&events).last(),
            Some(&StartupState::Ready),
            "the others carry on: {events:?}"
        );
        let left: Vec<&str> = events
            .iter()
            .filter_map(|e| match e {
                Event::Error {
                    request_id: None,
                    message,
                    ..
                } => Some(message.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(left.len(), 1, "{events:?}");
        assert!(left[0].contains("acc-1"), "{}", left[0]);
        assert!(left[0].contains("has no key"), "{}", left[0]);
        // The account list says which account and why, for the rail.
        let missing = Some("its key is missing from the keyring".to_owned());
        assert!(
            events
                .iter()
                .any(|e| matches!(e, Event::AccountUpdated { account }
                if account.id.as_str() == "acc-1" && account.problem == missing)),
            "{events:?}"
        );
        let mut pushed = Vec::new();
        let listed = ask(&core, &mut rx, list_accounts(10), &mut pushed);
        let Event::Accounts { accounts, .. } = listed else {
            panic!("{listed:?}");
        };
        assert_eq!(accounts[0].problem, missing);
        assert_eq!(accounts[1].problem, None);
        // A relink keeps the database it can't open: refused, in plain words.
        let relink = Command::LinkDevice {
            request_id: RequestId(12),
            device_name: "Lunfa".into(),
            timeout_secs: 5,
            history: false,
            account: Some(two_accounts()[0].id.clone()),
        };
        let refused = ask(&core, &mut rx, relink, &mut pushed);
        assert!(
            matches!(&refused, Event::Error { code: ErrorCode::NotAllowed, message, .. }
                if message.contains("doesn't open") && message.contains("as a new account")),
            "{refused:?}"
        );
        // Nothing of acc-1's was made anew or written over.
        assert!(
            rt.block_on(store.get(&first)).unwrap().is_none(),
            "no new key"
        );
        assert_eq!(std::fs::read(&db_file).unwrap(), before);

        // Retry with the key still gone: the same error again, nothing else.
        let answer = ask(&core, &mut rx, retry(1), &mut pushed);
        assert!(
            matches!(
                answer,
                Event::StartupState {
                    state: StartupState::Ready,
                    failure: None,
                    ..
                }
            ),
            "{answer:?}"
        );
        let again = rx.blocking_recv().unwrap();
        assert!(
            matches!(&again, Event::Error { request_id: None, message, .. } if message.contains("acc-1")),
            "{again:?}"
        );
        assert!(
            rt.block_on(store.get(&first)).unwrap().is_none(),
            "no new key"
        );

        // The key is back: Retry opens it, with no error.
        rt.block_on(store.set(&first, &key)).unwrap();
        let answer = ask(&core, &mut rx, retry(2), &mut pushed);
        assert!(matches!(answer, Event::StartupState { .. }), "{answer:?}");
        let answer = ask(&core, &mut rx, startup_state(3), &mut pushed);
        assert!(matches!(answer, Event::StartupState { .. }), "{answer:?}");
        assert!(
            !pushed.iter().any(|e| matches!(e, Event::Error { .. })),
            "{pushed:?}"
        );
        // It opened: the rail's mark goes, and the list agrees.
        assert!(
            pushed
                .iter()
                .any(|e| matches!(e, Event::AccountUpdated { account }
                if account.id.as_str() == "acc-1" && account.problem.is_none())),
            "{pushed:?}"
        );
        let listed = ask(&core, &mut rx, list_accounts(11), &mut pushed);
        let Event::Accounts { accounts, .. } = listed else {
            panic!("{listed:?}");
        };
        assert!(accounts.iter().all(|a| a.problem.is_none()), "{accounts:?}");
        core.shutdown().unwrap();
        // A third start opens both without a word.
        let (core, events, _rx) = start_two_with(dir.path(), store);
        assert!(
            !events.iter().any(|e| matches!(e, Event::Error { .. })),
            "{events:?}"
        );
        assert_eq!(states(&events).last(), Some(&StartupState::Ready));
        core.shutdown().unwrap();
    }

    #[test]
    fn a_keyring_that_fails_still_stops_startup_for_every_account() {
        let dir = tempfile::tempdir().unwrap();
        let (core, events, _rx) = start(dir.path(), FailsOnce::default());
        let Some(Event::StartupState {
            state: StartupState::Keyring,
            failure: Some(_),
            ..
        }) = events.last()
        else {
            panic!("{events:?}");
        };
        assert!(!states(&events).contains(&StartupState::ShowCachedUi));
        core.shutdown().unwrap();
    }

    #[test]
    fn retry_runs_the_failed_keyring_step_again() {
        let dir = tempfile::tempdir().unwrap();
        let (core, events, mut rx) = start(dir.path(), FailsOnce::default());
        assert!(
            matches!(
                events.last(),
                Some(Event::StartupState {
                    state: StartupState::Keyring,
                    failure: Some(_),
                    ..
                })
            ),
            "{events:?}"
        );
        assert!(!dir.path().join("acc-1").join(APP_DB_FILE).exists());

        let mut pushed = Vec::new();
        let answer = ask(&core, &mut rx, retry(1), &mut pushed);
        assert!(
            matches!(
                answer,
                Event::StartupState {
                    state: StartupState::Keyring,
                    failure: None,
                    ..
                }
            ),
            "{answer:?}"
        );
        let rest = until_ready_or_failed(&mut rx);
        assert_eq!(
            states(&rest),
            [
                StartupState::OpenDatabase,
                StartupState::ShowCachedUi,
                StartupState::Ready
            ],
            "{rest:?}"
        );
        assert!(dir.path().join("acc-1").join(APP_DB_FILE).exists());
        core.shutdown().unwrap();
    }

    #[test]
    fn a_second_lunfa_on_the_same_data_waits_and_touches_nothing() {
        let dir = tempfile::tempdir().unwrap();
        // The first Lunfa, holding the data.
        let first = lunfa_core::storage::InstanceLock::try_acquire(dir.path())
            .unwrap()
            .unwrap();
        let (core, events, mut rx) = start(dir.path(), MemorySecretStore::new());
        let Some(Event::StartupState {
            state: StartupState::Starting,
            failure: Some(failure),
            ..
        }) = events.last()
        else {
            panic!("expected already_running, got {events:?}");
        };
        assert_eq!(failure.code, ErrorCode::AlreadyRunning);
        assert!(failure.reason.contains("already running"), "{failure:?}");
        // Nothing reaches the backend: no account is listed, no database made.
        let mut pushed = Vec::new();
        let answer = ask(
            &core,
            &mut rx,
            Command::ListAccounts {
                request_id: RequestId(1),
            },
            &mut pushed,
        );
        assert!(
            matches!(
                answer,
                Event::Error {
                    code: ErrorCode::AlreadyRunning,
                    ..
                }
            ),
            "{answer:?}"
        );
        assert!(!dir.path().join("acc-1").exists());
        // Retry while it's still held: the same failure again.
        let answer = ask(&core, &mut rx, retry(2), &mut pushed);
        assert!(matches!(answer, Event::StartupState { .. }), "{answer:?}");
        let again = until_ready_or_failed(&mut rx);
        assert!(
            matches!(again.last(), Some(Event::StartupState { failure: Some(f), .. }) if f.code == ErrorCode::AlreadyRunning),
            "{again:?}"
        );

        // The first one quits: this one goes on by itself.
        drop(first);
        let rest = until_ready_or_failed(&mut rx);
        assert_eq!(
            states(&rest),
            [
                StartupState::Starting,
                StartupState::Keyring,
                StartupState::OpenDatabase,
                StartupState::ShowCachedUi,
                StartupState::Ready
            ],
            "{rest:?}"
        );
        assert!(dir.path().join("acc-1").join(APP_DB_FILE).exists());
        // And now it holds the data against a third.
        assert!(
            lunfa_core::storage::InstanceLock::try_acquire(dir.path())
                .unwrap()
                .is_none()
        );
        core.shutdown().unwrap();
        assert!(
            lunfa_core::storage::InstanceLock::try_acquire(dir.path())
                .unwrap()
                .is_some(),
            "let go at shutdown"
        );
    }

    #[test]
    fn linking_opens_the_new_account_s_database() {
        let dir = tempfile::tempdir().unwrap();
        let plan = StartupPlan {
            server: Server::Staging,
            server_dir: dir.path().to_owned(),
            store: MemorySecretStore::new(),
        };
        let (core, mut events) =
            Core::spawn_with_startup(SendAllowList::default(), Some(plan), || {
                FakeBackend::with_accounts(accounts())
            })
            .unwrap();
        let sender = core.sender();
        sender
            .submit_blocking(Command::LinkDevice {
                request_id: RequestId(1),
                device_name: "test".into(),
                timeout_secs: 5,
                history: true,
                account: None,
            })
            .unwrap();
        let account = loop {
            match events.blocking_recv().unwrap() {
                Event::Linked { account, .. } => break account.id,
                Event::Error { message, .. } => panic!("{message}"),
                _ => {}
            }
        };
        // The new database opens before the next command is read: a ping sent now is
        // answered after it.
        sender
            .submit_blocking(Command::Ping {
                request_id: RequestId(2),
            })
            .unwrap();
        loop {
            match events.blocking_recv().unwrap() {
                Event::Pong { .. } => break,
                Event::Error { message, .. } => panic!("{message}"),
                _ => {}
            }
        }
        assert_eq!(account.as_str(), "fake-2");
        assert!(dir.path().join("fake-2").join(APP_DB_FILE).exists());
        core.shutdown().unwrap();
    }

    /// A keyring that never works: nothing provides one.
    #[derive(Debug, Default)]
    struct NoKeyring;

    impl SecretStore for NoKeyring {
        fn prompts_on_access(&self) -> bool {
            false
        }

        async fn unlock(&self) -> Result<(), StoreError> {
            Err(StoreError::Unavailable("no keyring in this test".into()))
        }

        async fn get(&self, _: &SecretName) -> Result<Option<Zeroizing<Vec<u8>>>, StoreError> {
            Err(StoreError::Unavailable("no keyring in this test".into()))
        }

        async fn set(&self, _: &SecretName, _: &[u8]) -> Result<(), StoreError> {
            Err(StoreError::Unavailable("no keyring in this test".into()))
        }
    }

    fn use_passphrase(id: u64, text: &str) -> Command {
        Command::UsePassphrase {
            request_id: RequestId(id),
            passphrase: lunfa_core::passphrase::Passphrase::new(text.to_owned()),
        }
    }

    fn failure_code(events: &[Event]) -> Option<ErrorCode> {
        match events.last() {
            Some(Event::StartupState {
                failure: Some(failure),
                ..
            }) => Some(failure.code),
            _ => None,
        }
    }

    #[test]
    fn with_no_keyring_a_passphrase_protects_a_new_account() {
        let dir = tempfile::tempdir().unwrap();
        let account_dir = dir.path().join("acc-1");
        let (core, events, mut rx) = start(dir.path(), NoKeyring);
        assert_eq!(
            failure_code(&events),
            Some(ErrorCode::Backend),
            "{events:?}"
        );

        let mut pushed = Vec::new();
        let _ = ask(
            &core,
            &mut rx,
            use_passphrase(1, "correct horse"),
            &mut pushed,
        );
        let rest = until_ready_or_failed(&mut rx);
        assert_eq!(
            states(&rest),
            [
                StartupState::OpenDatabase,
                StartupState::ShowCachedUi,
                StartupState::Ready
            ],
            "{rest:?}"
        );
        assert!(account_dir.join(APP_DB_FILE).exists());
        assert!(
            account_dir
                .join(lunfa_core::passphrase::WRAPPED_KEY_FILE)
                .exists()
        );
        core.shutdown().unwrap();

        // Next start: the keyring is not asked (even a working one), the passphrase is.
        let (core, events, mut rx) = start(dir.path(), MemorySecretStore::new());
        assert_eq!(
            failure_code(&events),
            Some(ErrorCode::PassphraseNeeded),
            "{events:?}"
        );
        let _ = ask(
            &core,
            &mut rx,
            use_passphrase(2, "correct hors3"),
            &mut pushed,
        );
        let wrong = until_ready_or_failed(&mut rx);
        assert_eq!(
            failure_code(&wrong),
            Some(ErrorCode::WrongPassphrase),
            "{wrong:?}"
        );
        // A plain retry does not try the wrong passphrase again.
        let _ = ask(&core, &mut rx, retry(3), &mut pushed);
        let again = until_ready_or_failed(&mut rx);
        assert_eq!(
            failure_code(&again),
            Some(ErrorCode::PassphraseNeeded),
            "{again:?}"
        );
        let _ = ask(
            &core,
            &mut rx,
            use_passphrase(4, "correct horse"),
            &mut pushed,
        );
        let opened = until_ready_or_failed(&mut rx);
        assert_eq!(
            states(&opened).last(),
            Some(&StartupState::Ready),
            "{opened:?}"
        );
        core.shutdown().unwrap();
    }

    #[test]
    fn a_passphrase_cannot_open_a_database_whose_key_is_in_the_keyring() {
        let dir = tempfile::tempdir().unwrap();
        let (core, _, _rx) = start(dir.path(), MemorySecretStore::new());
        core.shutdown().unwrap();
        let (core, events, mut rx) = start(dir.path(), NoKeyring);
        assert!(failure_code(&events).is_some(), "{events:?}");
        let mut pushed = Vec::new();
        let _ = ask(
            &core,
            &mut rx,
            use_passphrase(1, "correct horse"),
            &mut pushed,
        );
        let rest = until_ready_or_failed(&mut rx);
        let Some(Event::StartupState {
            failure: Some(failure),
            ..
        }) = rest.last()
        else {
            panic!("{rest:?}");
        };
        assert!(
            failure.reason.contains("kept in the keyring"),
            "{}",
            failure.reason
        );
        assert!(
            !dir.path()
                .join("acc-1")
                .join(lunfa_core::passphrase::WRAPPED_KEY_FILE)
                .exists(),
            "no second key is made"
        );
        core.shutdown().unwrap();
    }

    #[test]
    fn a_passphrase_when_no_key_is_needed_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (core, events, mut rx) = start(dir.path(), MemorySecretStore::new());
        assert_eq!(states(&events).last(), Some(&StartupState::Ready));
        let mut pushed = Vec::new();
        let answer = ask(
            &core,
            &mut rx,
            use_passphrase(1, "correct horse"),
            &mut pushed,
        );
        assert!(
            matches!(
                answer,
                Event::StartupState {
                    state: StartupState::Ready,
                    failure: None,
                    ..
                }
            ),
            "{answer:?}"
        );
        assert!(pushed.is_empty(), "{pushed:?}");
        assert!(
            !dir.path()
                .join("acc-1")
                .join(lunfa_core::passphrase::WRAPPED_KEY_FILE)
                .exists()
        );
        core.shutdown().unwrap();
    }

    fn pass(text: &str) -> lunfa_core::passphrase::Passphrase {
        lunfa_core::passphrase::Passphrase::new(text.to_owned())
    }

    fn lock_state(event: &Event) -> Option<(bool, bool)> {
        match event {
            Event::AppLock {
                enabled, locked, ..
            } => Some((*enabled, *locked)),
            _ => None,
        }
    }

    fn error_code(event: &Event) -> Option<ErrorCode> {
        match event {
            Event::Error { code, .. } => Some(*code),
            _ => None,
        }
    }

    /// Two accounts whose key files open with different passphrases (a change that
    /// stopped partway): startup names the account the first one doesn't open, and the
    /// other passphrase opens it.
    #[test]
    fn startup_names_the_account_a_passphrase_does_not_open() {
        use lunfa_core::passphrase::{WRAPPED_KEY_FILE, read_wrapped_key, write_wrapped_key};
        let dir = tempfile::tempdir().unwrap();
        let two = || {
            ["acc-1", "acc-2"]
                .into_iter()
                .map(|id| AccountSummary {
                    id: AccountId::try_from(id).unwrap(),
                    name: None,
                    problem: None,
                })
                .collect::<Vec<_>>()
        };
        let start_two = || {
            let plan = StartupPlan {
                server: Server::Staging,
                server_dir: dir.path().to_owned(),
                store: NoKeyring,
            };
            let (core, mut events) =
                Core::spawn_with_startup(SendAllowList::default(), Some(plan), move || {
                    FakeBackend::with_accounts(two())
                })
                .unwrap();
            let seen = until_ready_or_failed(&mut events);
            (core, seen, events)
        };
        // Both made with one passphrase, then acc-2 rewrapped with another.
        let (core, _, mut rx) = start_two();
        let mut pushed = Vec::new();
        let _ = ask(
            &core,
            &mut rx,
            use_passphrase(1, "correct horse"),
            &mut pushed,
        );
        let opened = until_ready_or_failed(&mut rx);
        assert_eq!(
            states(&opened).last(),
            Some(&StartupState::Ready),
            "{opened:?}"
        );
        core.shutdown().unwrap();
        let second = dir.path().join("acc-2");
        assert!(second.join(WRAPPED_KEY_FILE).exists());
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        rt.block_on(async {
            let key = read_wrapped_key(&second, pass("correct horse"))
                .await
                .unwrap();
            write_wrapped_key(&second, key, pass("battery staple"))
                .await
                .unwrap();
        });

        let (core, _, mut rx) = start_two();
        let _ = ask(
            &core,
            &mut rx,
            use_passphrase(2, "correct horse"),
            &mut pushed,
        );
        let stopped = until_ready_or_failed(&mut rx);
        let Some(Event::StartupState {
            failure: Some(failure),
            ..
        }) = stopped.last()
        else {
            panic!("expected a failure: {stopped:?}");
        };
        assert_eq!(failure.code, ErrorCode::WrongPassphrase);
        assert_eq!(
            failure.account.as_ref().map(AccountId::as_str),
            Some("acc-2")
        );
        let _ = ask(
            &core,
            &mut rx,
            use_passphrase(3, "battery staple"),
            &mut pushed,
        );
        let opened = until_ready_or_failed(&mut rx);
        assert_eq!(
            states(&opened).last(),
            Some(&StartupState::Ready),
            "{opened:?}"
        );
        core.shutdown().unwrap();
    }

    #[test]
    fn the_app_lock_moves_keys_out_of_the_keyring_and_asks_at_the_next_start() {
        let dir = tempfile::tempdir().unwrap();
        let (core, events, mut rx) = start(dir.path(), MemorySecretStore::new());
        assert_eq!(states(&events).last(), Some(&StartupState::Ready));
        let mut pushed = Vec::new();
        let get = |id| Command::GetAppLock {
            request_id: RequestId(id),
        };
        assert_eq!(
            lock_state(&ask(&core, &mut rx, get(1), &mut pushed)),
            Some((false, false))
        );
        let lock = |id| Command::LockApp {
            request_id: RequestId(id),
        };
        assert_eq!(
            error_code(&ask(&core, &mut rx, lock(2), &mut pushed)),
            Some(ErrorCode::NotAllowed)
        );
        let short = Command::EnableAppLock {
            request_id: RequestId(3),
            passphrase: pass("short"),
            remove_old_key_copies: false,
        };
        assert_eq!(
            error_code(&ask(&core, &mut rx, short, &mut pushed)),
            Some(ErrorCode::InvalidCommand)
        );
        let enable = Command::EnableAppLock {
            request_id: RequestId(4),
            passphrase: pass("correct horse"),
            remove_old_key_copies: false,
        };
        assert_eq!(
            lock_state(&ask(&core, &mut rx, enable, &mut pushed)),
            Some((true, false))
        );
        assert_eq!(
            lock_state(&ask(&core, &mut rx, lock(5), &mut pushed)),
            Some((true, true))
        );
        let unlock = |id, text| Command::UnlockApp {
            request_id: RequestId(id),
            passphrase: pass(text),
        };
        assert_eq!(
            error_code(&ask(&core, &mut rx, unlock(6, "wrong horse"), &mut pushed)),
            Some(ErrorCode::WrongPassphrase)
        );
        assert_eq!(
            lock_state(&ask(
                &core,
                &mut rx,
                unlock(7, "correct horse"),
                &mut pushed
            )),
            Some((true, false))
        );
        // Each change was pushed to everyone too.
        let changes: Vec<_> = pushed.iter().filter_map(lock_state).collect();
        assert_eq!(changes, [(true, false), (true, true), (true, false)]);
        core.shutdown().unwrap();

        // The keyring is empty now (a new one here), and the passphrase opens everything.
        let (core, events, mut rx) = start(dir.path(), MemorySecretStore::new());
        assert_eq!(
            failure_code(&events),
            Some(ErrorCode::PassphraseNeeded),
            "{events:?}"
        );
        let _ = ask(
            &core,
            &mut rx,
            use_passphrase(1, "correct horse"),
            &mut pushed,
        );
        let opened = until_ready_or_failed(&mut rx);
        assert_eq!(
            states(&opened).last(),
            Some(&StartupState::Ready),
            "{opened:?}"
        );
        let disable = Command::DisableAppLock {
            request_id: RequestId(2),
            passphrase: pass("correct horse"),
        };
        assert_eq!(
            lock_state(&ask(&core, &mut rx, disable, &mut pushed)),
            Some((false, false))
        );
        core.shutdown().unwrap();
    }
}

/// Counts `close` calls; everything else is the plain fake's.
#[derive(Debug)]
struct Closing(FakeBackend, std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl lunfa_core::Backend for Closing {
    fn name(&self) -> &'static str {
        self.0.name()
    }
    fn server(&self) -> Option<lunfa_core::Server> {
        self.0.server()
    }
    async fn accounts(&self) -> Result<Vec<AccountSummary>, lunfa_core::BackendError> {
        self.0.accounts().await
    }
    async fn link_device(
        &self,
        name: &str,
        history: bool,
        url: &mut dyn FnMut(String),
    ) -> Result<AccountSummary, lunfa_core::BackendError> {
        self.0.link_device(name, history, url).await
    }
    async fn chats(
        &self,
        account: &AccountId,
    ) -> Result<Vec<lunfa_core::ChatSummary>, lunfa_core::BackendError> {
        self.0.chats(account).await
    }
    async fn messages(
        &self,
        a: &AccountId,
        c: &lunfa_core::ChatId,
        b: Option<&lunfa_core::MessageId>,
        l: u32,
    ) -> Result<lunfa_core::MessagePage, lunfa_core::BackendError> {
        self.0.messages(a, c, b, l).await
    }
    async fn send_text(
        &self,
        a: &AccountId,
        c: &lunfa_core::ChatId,
        t: &str,
    ) -> Result<lunfa_core::Message, lunfa_core::BackendError> {
        self.0.send_text(a, c, t).await
    }
    async fn mark_read(
        &self,
        a: &AccountId,
        c: &lunfa_core::ChatId,
        m: &lunfa_core::MessageId,
    ) -> Result<(), lunfa_core::BackendError> {
        self.0.mark_read(a, c, m).await
    }
    async fn close(&self) {
        self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

#[test]
fn shutdown_closes_the_backend_once() {
    let closed = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = std::sync::Arc::clone(&closed);
    let (core, mut events) = Core::spawn(move || Closing(FakeBackend::new(), counter)).unwrap();
    let _startup = until_ready_or_failed(&mut events);
    assert_eq!(closed.load(std::sync::atomic::Ordering::SeqCst), 0);
    core.shutdown().unwrap();
    assert_eq!(closed.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[test]
fn shutdown_answers_the_commands_already_queued() {
    let (core, mut events) = Core::spawn(FakeBackend::demo_static).unwrap();
    let _startup = until_ready_or_failed(&mut events);
    let sender = core.sender();
    for n in 1..=20 {
        sender
            .submit_blocking(Command::Ping {
                request_id: RequestId(n),
            })
            .unwrap();
    }
    let started = Instant::now();
    core.shutdown().unwrap();
    assert!(started.elapsed() < Duration::from_secs(2));
    let mut answered = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let Event::Pong { request_id } = event {
            answered.push(request_id.0);
        }
    }
    assert_eq!(answered, (1..=20).collect::<Vec<_>>());
}

#[test]
fn shutdown_with_nothing_queued_is_quick() {
    let (core, mut events) = Core::spawn(FakeBackend::demo_static).unwrap();
    let _startup = until_ready_or_failed(&mut events);
    let started = Instant::now();
    core.shutdown().unwrap();
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "an idle core waited for the drain limit"
    );
}
