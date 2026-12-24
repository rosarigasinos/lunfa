use super::*;

#[test]
fn the_history_banner_follows_the_account_on_screen() {
    let mut rig = Rig::demo();
    let account = rig.hub.account.clone().unwrap();
    let other = AccountId::try_from("someone-else").unwrap();
    let push = |account: &AccountId, progress| Event::HistoryImport {
        account: account.clone(),
        progress,
    };
    rig.hub
        .apply_events(vec![push(&other, HistoryImport::WaitingForPhone)]);
    assert_eq!(rig.hub.history_kind, "", "not the account on screen");
    rig.hub.apply_events(vec![push(
        &account,
        HistoryImport::Downloading {
            received_bytes: 1024,
            total_bytes: Some(4096),
        },
    )]);
    assert_eq!(rig.hub.history_kind, "working");
    assert!((rig.hub.history_progress - 0.25).abs() < 1e-9);
    rig.hub.dismiss_history();
    assert_eq!(
        rig.hub.history_kind, "working",
        "can't close it while it runs"
    );
    let lists_before = rig
        .hub
        .pending
        .values()
        .filter(|p| matches!(p, Pending::ListChats))
        .count();
    rig.hub.apply_events(vec![push(
        &account,
        HistoryImport::Done {
            chats: 2,
            messages: 30,
            skipped: 0,
        },
    )]);
    assert_eq!(rig.hub.history_kind, "done");
    assert_eq!(
        rig.hub
            .pending
            .values()
            .filter(|p| matches!(p, Pending::ListChats))
            .count(),
        lists_before + 1,
        "the imported chats are read again"
    );
    rig.hub.dismiss_history();
    assert_eq!(rig.hub.history_kind, "");
    assert_eq!(rig.hub.history_text, "");
    rig.settle();
    rig.finish();
}

#[test]
fn startup_steps_and_failures_reach_the_startup_screen() {
    // Nothing applied yet: the core's own startup events wait in the queue.
    let mut rig = rig(FakeBackend::demo_static, None);
    rig.hub.apply_events(vec![Event::StartupState {
        request_id: None,
        account: None,
        state: StartupState::Keyring,
        elapsed_ms: 0,
        failure: None,
    }]);
    assert_eq!(rig.hub.startup_step, 0);
    assert!(
        rig.hub.startup_blocking,
        "nothing to show while the keyring answers"
    );
    // An account that didn't open: an error with no request id, while starting.
    rig.hub.apply_events(vec![
        Event::Error {
            request_id: None,
            code: ErrorCode::Timeout,
            message: "account 1: the keyring didn't answer".into(),
        },
        Event::StartupState {
            request_id: None,
            account: None,
            state: StartupState::Ready,
            elapsed_ms: 0,
            failure: None,
        },
    ]);
    assert_eq!(
        rig.hub.startup_errors,
        ["account 1: the keyring didn't answer"]
    );
    assert!(
        rig.hub.last_error.is_empty(),
        "not the conversation's error bar"
    );
    assert!(
        rig.hub.startup_blocking,
        "the failure stays until the person carries on"
    );
    rig.hub.continue_startup();
    assert!(!rig.hub.startup_blocking);
    // After startup, an error with no id is the window's again.
    rig.hub.apply_events(vec![Event::Error {
        request_id: None,
        code: ErrorCode::Backend,
        message: "later".into(),
    }]);
    assert_eq!(rig.hub.last_error, "later");
    assert_eq!(rig.hub.startup_errors.len(), 1);
    rig.finish();
}

#[test]
fn a_failed_step_shows_its_reason_and_show_log_asks_the_core() {
    let mut rig = rig(FakeBackend::demo_static, None);
    let connect = |failure| Event::StartupState {
        request_id: None,
        account: None,
        state: StartupState::Connect,
        elapsed_ms: 12_000,
        failure,
    };
    rig.hub.apply_events(vec![connect(None)]);
    assert!(!rig.hub.startup_blocking);
    rig.hub
        .apply_events(vec![connect(Some(lunfa_core::api::StartupFailure {
            code: ErrorCode::Backend,
            account: Some(Rig::account()),
            reason: "no network".into(),
        }))]);
    assert!(rig.hub.startup_failed);
    assert!(!rig.hub.startup_blocking, "the chats stay on screen");
    assert_eq!(rig.hub.connection, "failed");
    assert_eq!(
        rig.hub.startup_errors,
        [format!("Account {}: no network", Rig::account())]
    );
    assert_eq!(rig.hub.startup_step_ms[3], 12_000);
    // Retry: the step starts over, with no failure.
    rig.hub.apply_events(vec![connect(None)]);
    assert!(!rig.hub.startup_failed);
    assert!(rig.hub.startup_errors.is_empty());
    // Show log: the core answers with this run's lines (none kept in tests).
    rig.hub.show_log();
    rig.settle();
    assert!(!rig.hub.startup_log.is_empty());
    rig.finish();
}

#[test]
fn connecting_shows_in_the_header_until_ready() {
    // Nothing applied yet: the core's own startup events wait in the queue.
    let mut rig = rig(FakeBackend::demo_static, None);
    let push = |state| Event::StartupState {
        request_id: None,
        account: None,
        state,
        elapsed_ms: 0,
        failure: None,
    };
    rig.hub.apply_events(vec![push(StartupState::ShowCachedUi)]);
    assert!(!rig.hub.startup_blocking, "chats show from the database");
    assert_eq!(rig.hub.connection, "");
    rig.hub.apply_events(vec![push(StartupState::Connect)]);
    assert_eq!(rig.hub.connection, "connecting");
    rig.hub.apply_events(vec![push(StartupState::DrainQueue)]);
    assert_eq!(rig.hub.connection, "catching_up");
    rig.hub.apply_events(vec![push(StartupState::Ready)]);
    assert_eq!(rig.hub.connection, "");
    rig.finish();
}

#[test]
fn what_the_core_refused_while_another_lunfa_ran_is_asked_again() {
    use lunfa_core::StartupFailure;
    let mut rig = Rig::demo();
    rig.settle();
    let state = |failure: Option<StartupFailure>| Event::StartupState {
        request_id: None,
        account: None,
        state: StartupState::Starting,
        elapsed_ms: 0,
        failure,
    };
    let busy = StartupFailure {
        code: ErrorCode::AlreadyRunning,
        account: None,
        reason: "Lunfa is already running with this data".into(),
    };
    let asked = rig.hub.next_request;
    rig.hub.apply_events(vec![
        state(Some(busy)),
        Event::Error {
            request_id: Some(RequestId(asked)),
            code: ErrorCode::AlreadyRunning,
            message: "Lunfa is already running with this data".into(),
        },
    ]);
    assert_eq!(
        rig.hub.last_error, "",
        "the startup screen says it, not an error"
    );
    assert_eq!(rig.hub.next_request, asked, "nothing asked while it waits");
    // The other one quit.
    rig.hub.apply_events(vec![state(None)]);
    let again = rig.hub.next_request;
    assert!(again > asked, "everything the window shows is asked again");
    rig.hub.apply_events(vec![state(None)]);
    assert_eq!(rig.hub.next_request, again, "only once");
    rig.settle();
    rig.finish();
}
