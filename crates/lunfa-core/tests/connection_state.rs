//! Connection state (#63): a drop, the reconnect and the catch-up, headless on the fake.

#![cfg(test)]

use lunfa_core::{
    AccountId, Backend as _, Command, ConnectionState, Core, DEMO_ACCOUNT, ErrorCode, Event,
    EventKind, FakeBackend, RequestId, SendAllowList, Update, dispatch,
};

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap()
}

fn account() -> AccountId {
    AccountId::try_from(DEMO_ACCOUNT).unwrap()
}

fn ask(backend: &FakeBackend, account: AccountId) -> Event {
    let command = Command::GetConnectionState {
        request_id: RequestId(5),
        account,
    };
    rt().block_on(dispatch(
        backend,
        &SendAllowList::default(),
        command,
        &mut |_| {},
    ))
}

fn state_of(backend: &FakeBackend) -> ConnectionState {
    match ask(backend, account()) {
        Event::ConnectionState {
            request_id: Some(RequestId(5)),
            account: got,
            state,
        } => {
            assert_eq!(got, account());
            state
        }
        other => panic!("expected connection_state, got {other:?}"),
    }
}

/// What a drop pushes, in order: states by name, backlog messages as "message".
fn drain_drop(backend: &FakeBackend, rt: &tokio::runtime::Runtime) -> Vec<String> {
    let mut seen = Vec::new();
    loop {
        match rt.block_on(backend.next_update()) {
            Update::ConnectionState { account: a, state } => {
                assert_eq!(a, account());
                seen.push(state.as_str().to_owned());
                // The command answers the state just pushed.
                assert_eq!(state_of(backend), state);
                if state == ConnectionState::Connected {
                    return seen;
                }
            }
            Update::MessageAdded { message, .. } => {
                assert!(!message.from_me);
                seen.push("message".to_owned());
            }
            Update::ChatUpdated { .. } => {}
            Update::MessageUpdated { .. } => panic!("nothing of ours is in flight"),
            Update::HistoryImport { .. } => panic!("nothing was linked"),
            Update::BackupImport { .. } => panic!("no backup was imported"),
            Update::BackupCreate { .. } => panic!("no backup was made"),
            Update::AccountUpdated { .. } => panic!("the fake's account never changes"),
            Update::MessageRemoved { .. } => panic!("nothing was deleted"),
            Update::ChatRemoved { .. } => panic!("no chat was deleted"),
            Update::Typing { .. } => panic!("nothing was sent"),
            Update::UploadProgress { .. } => panic!("no files were sent"),
        }
    }
}

#[test]
fn a_quiet_account_is_connected() {
    assert_eq!(
        state_of(&FakeBackend::demo_static()),
        ConnectionState::Connected
    );
}

#[test]
fn an_unknown_account_is_not_found_and_failures_are_backend_errors() {
    let unknown = AccountId::try_from("nobody").unwrap();
    assert!(matches!(
        ask(&FakeBackend::demo_static(), unknown),
        Event::Error {
            request_id: Some(RequestId(5)),
            code: ErrorCode::NotFound,
            ..
        }
    ));
    assert!(matches!(
        ask(&FakeBackend::failing("x"), account()),
        Event::Error {
            code: ErrorCode::Backend,
            ..
        }
    ));
}

#[test]
fn a_drop_goes_offline_then_reconnects_and_catches_up_before_connected() {
    let rt = rt();
    let fake = FakeBackend::demo_static();
    rt.block_on(async { fake.simulate_drop(&account(), 2) });
    assert_eq!(
        drain_drop(&fake, &rt),
        [
            "offline",
            "connecting",
            "catching_up",
            "message",
            "message",
            "connected"
        ]
    );
    assert_eq!(state_of(&fake), ConnectionState::Connected);
}

#[test]
fn a_drop_with_no_backlog_still_passes_through_catching_up() {
    let rt = rt();
    let fake = FakeBackend::demo_static();
    rt.block_on(async { fake.simulate_drop(&account(), 0) });
    assert_eq!(
        drain_drop(&fake, &rt),
        ["offline", "connecting", "catching_up", "connected"]
    );
}

#[test]
fn the_core_pushes_connection_changes_without_a_request() {
    let (core, mut events) = Core::spawn(|| {
        let fake = FakeBackend::demo_static();
        fake.simulate_drop(&account(), 1);
        fake
    })
    .unwrap();
    let _startup = events.blocking_recv().unwrap();
    let mut states = Vec::new();
    while states.last() != Some(&ConnectionState::Connected) {
        let event = events.blocking_recv().unwrap();
        assert_eq!(event.request_id(), None, "pushed, not an answer: {event:?}");
        if let Event::ConnectionState { state, .. } = event {
            states.push(state);
        } else {
            assert!(
                matches!(
                    event.kind(),
                    // Startup's own steps (#29) may come between.
                    EventKind::MessageAdded | EventKind::ChatUpdated | EventKind::StartupState
                ),
                "{event:?}"
            );
        }
    }
    assert_eq!(
        states,
        [
            ConnectionState::Offline,
            ConnectionState::Connecting,
            ConnectionState::CatchingUp,
            ConnectionState::Connected
        ]
    );
    core.shutdown().unwrap();
}
