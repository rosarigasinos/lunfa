//! Reconnecting on demand (`reconnect`), through the core on the demo backend.

#![cfg(test)]

use lunfa_core::{Command, DEMO_ACCOUNT, ErrorCode, Event, FakeBackend, SendAllowList, dispatch};
use serde_json::json;

fn run(backend: &FakeBackend, command: serde_json::Value) -> Event {
    let command: Command = serde_json::from_value(command).unwrap();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap()
        .block_on(dispatch(
            backend,
            &SendAllowList::default(),
            command,
            &mut |_| {},
        ))
}

#[test]
fn reconnect_answers_at_once_and_names_only_known_accounts() {
    let backend = FakeBackend::demo_static();
    for command in [
        json!({"type": "reconnect", "request_id": 1}),
        json!({"type": "reconnect", "request_id": 2, "account": DEMO_ACCOUNT}),
    ] {
        let answer = run(&backend, command);
        assert!(
            matches!(answer, Event::ReconnectStarted { .. }),
            "{answer:?}"
        );
    }
    let unknown = run(
        &backend,
        json!({"type": "reconnect", "request_id": 4, "account": "demo-9"}),
    );
    assert!(
        matches!(
            unknown,
            Event::Error {
                code: ErrorCode::NotFound,
                ..
            }
        ),
        "{unknown:?}"
    );
}
