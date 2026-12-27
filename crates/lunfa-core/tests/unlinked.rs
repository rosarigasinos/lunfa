//! An account unlinked from its phone (#50) through the core on the demo backend: the
//! contract the UI builds on.

#![cfg(test)]

use lunfa_core::{
    Command, ConnectionState, DEMO_ACCOUNT, DEMO_EXAMPLE_CHAT, DEMO_SECOND_ACCOUNT, ErrorCode,
    Event, FakeBackend, SendAllowList, UNLINKED, dispatch,
};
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
fn an_unlinked_account_says_so_reads_and_refuses_every_send() {
    let backend = FakeBackend::demo_static_unlinked();
    let state = run(
        &backend,
        json!({"type": "get_connection_state", "request_id": 1, "account": DEMO_SECOND_ACCOUNT}),
    );
    assert!(
        matches!(
            state,
            Event::ConnectionState {
                state: ConnectionState::Unlinked,
                ..
            }
        ),
        "{state:?}"
    );
    // Its history still reads.
    let chats = run(
        &backend,
        json!({"type": "list_chats", "request_id": 2, "account": DEMO_SECOND_ACCOUNT}),
    );
    assert!(
        matches!(&chats, Event::Chats { chats, .. } if !chats.is_empty()),
        "{chats:?}"
    );
    // Sends and timers are refused, saying why (scheduled sends go through the same
    // check when made and when due, in the running core).
    for command in [
        json!({"type": "send_text", "request_id": 3, "account": DEMO_SECOND_ACCOUNT, "chat": "two-lucas", "text": "hola"}),
        json!({"type": "set_chat_timer", "request_id": 5, "account": DEMO_SECOND_ACCOUNT, "chat": "two-lucas", "seconds": 60}),
        // Answering a chat tells the phone and the sender: refused before the local write.
        json!({"type": "accept_chat", "request_id": 7, "account": DEMO_SECOND_ACCOUNT, "chat": "two-lucas"}),
        json!({"type": "block_chat", "request_id": 8, "account": DEMO_SECOND_ACCOUNT, "chat": "two-lucas"}),
        json!({"type": "unblock_chat", "request_id": 9, "account": DEMO_SECOND_ACCOUNT, "chat": "two-lucas"}),
        json!({"type": "delete_chat", "request_id": 10, "account": DEMO_SECOND_ACCOUNT, "chat": "two-lucas"}),
    ] {
        match run(&backend, command) {
            Event::Error { code, message, .. } => {
                assert_eq!(code, ErrorCode::NotAllowed);
                assert_eq!(message, UNLINKED);
            }
            other => panic!("expected not_allowed, got {other:?}"),
        }
    }
    // Typing goes on every key press, so it's dropped quietly, not answered with an error.
    let typing = run(
        &backend,
        json!({"type": "set_typing", "request_id": 11, "account": DEMO_SECOND_ACCOUNT, "chat": "two-lucas", "typing": true}),
    );
    assert!(matches!(typing, Event::TypingSent { .. }), "{typing:?}");
    // The chat is still there: the delete was refused before it touched anything.
    let chats = run(
        &backend,
        json!({"type": "list_chats", "request_id": 12, "account": DEMO_SECOND_ACCOUNT}),
    );
    assert!(
        matches!(&chats, Event::Chats { chats, .. } if chats.iter().any(|c| c.id.as_str() == "two-lucas")),
        "{chats:?}"
    );
    // The other account is untouched.
    let sent = run(
        &backend,
        json!({"type": "send_text", "request_id": 6, "account": DEMO_ACCOUNT, "chat": DEMO_EXAMPLE_CHAT, "text": "hola"}),
    );
    assert!(!matches!(sent, Event::Error { .. }), "{sent:?}");
}
