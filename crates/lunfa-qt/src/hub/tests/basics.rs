use super::*;

#[test]
fn refresh_sends_commands_whose_answers_fill_the_window() {
    let mut rig = rig(FakeBackend::new, None);
    rig.hub.refresh();
    rig.settle();
    assert_eq!(rig.hub.backend, "fake (no Signal connection)");
    assert_eq!(rig.hub.server, "", "the fake talks to no servers");
    assert_eq!(rig.hub.startup_state, StartupState::Ready.as_str());
    assert_eq!(rig.hub.accounts, "none linked");
    assert_eq!(rig.hub.chat_count, 0);
    assert_eq!(rig.hub.last_error, "");
    rig.finish();
}

#[test]
fn ping_records_a_round_trip_only_for_its_own_request() {
    let mut rig = rig(FakeBackend::new, None);
    rig.hub.ping();
    // Startup's steps arrive too, before or after the pong, as the core gets to them.
    let pong = std::iter::from_fn(|| rig.events.blocking_recv())
        .find(|event| matches!(event, Event::Pong { .. }))
        .expect("the core answers the ping");

    rig.hub.apply_events(vec![Event::Pong {
        request_id: RequestId(999),
    }]);
    assert_eq!(
        rig.hub.last_ping, "never",
        "a pong nobody asked for is ignored"
    );

    rig.hub.apply_events(vec![pong]);
    assert!(
        rig.hub.last_ping.starts_with("answered in "),
        "{}",
        rig.hub.last_ping
    );
    rig.finish();
}

#[test]
fn a_stopped_core_shows_an_error_instead_of_panicking() {
    let mut rig = rig(FakeBackend::new, None);
    drop(rig.events);
    rig.core.shutdown().unwrap();
    rig.hub.ping();
    assert_eq!(rig.hub.last_error, "the core has stopped");
    assert!(rig.hub.pending.is_empty());
}

#[test]
fn server_comes_from_info() {
    let mut rig = rig(FakeBackend::new, None);
    rig.hub.apply_events(vec![Event::Info {
        request_id: RequestId(1),
        core_version: "0".into(),
        api_version: 2,
        backend: "presage".into(),
        server: Some(lunfa_core::Server::Staging),
        production_link: None,
    }]);
    assert_eq!(rig.hub.server, "staging");
    rig.finish();
}

#[test]
fn account_count_text_and_errors() {
    let mut rig = rig(FakeBackend::new, None);
    let accounts = vec![AccountSummary {
        id: AccountId::try_from("acc-1").unwrap(),
        name: None,
        problem: None,
    }];
    rig.hub.apply_events(vec![Event::Accounts {
        request_id: RequestId(1),
        accounts,
    }]);
    assert_eq!(rig.hub.accounts, "1");
    // Once started: an error with no request id while starting belongs to the
    // startup screen instead (startup_steps_and_failures_reach_the_startup_screen).
    rig.hub.apply_events(vec![Event::StartupState {
        request_id: None,
        account: None,
        state: StartupState::Ready,
        elapsed_ms: 0,
        failure: None,
    }]);
    rig.hub.apply_events(vec![Event::Error {
        request_id: None,
        code: ErrorCode::Backend,
        message: "boom".into(),
    }]);
    assert_eq!(rig.hub.last_error, "boom");
    rig.finish();
}
