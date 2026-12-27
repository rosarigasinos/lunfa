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

fn until_ready(events: &mut tokio::sync::mpsc::Receiver<Event>) {
    loop {
        if let Some(Event::StartupState { state, .. }) = events.blocking_recv()
            && state >= lunfa_core::StartupState::Ready
        {
            return;
        }
    }
}

fn relink(request_id: u64, account: &str) -> Command {
    serde_json::from_value(json!({
        "type": "link_device",
        "request_id": request_id,
        "device_name": "Lunfa",
        "history": false,
        "account": account,
    }))
    .unwrap()
}

#[test]
fn an_unlinked_account_links_again_and_keeps_its_history() {
    let (core, mut events) = lunfa_core::Core::spawn(FakeBackend::demo_static_unlinked).unwrap();
    until_ready(&mut events);
    let sender = core.sender();

    // A linked account isn't linked again.
    sender.submit_blocking(relink(1, DEMO_ACCOUNT)).unwrap();
    loop {
        match events.blocking_recv().unwrap() {
            Event::Error {
                request_id: Some(id),
                code,
                ..
            } if id.0 == 1 => {
                assert_eq!(code, ErrorCode::NotAllowed);
                break;
            }
            Event::LinkUrl { .. } | Event::Linked { .. } => panic!("relinked a linked account"),
            _ => {}
        }
    }

    sender
        .submit_blocking(relink(2, DEMO_SECOND_ACCOUNT))
        .unwrap();
    let mut url = false;
    let linked = loop {
        match events.blocking_recv().unwrap() {
            Event::LinkUrl { .. } => url = true,
            Event::Linked { account, .. } => break account,
            Event::Error { message, .. } => panic!("{message}"),
            _ => {}
        }
    };
    assert!(url, "the phone needs a code to scan");
    assert_eq!(linked.id.as_str(), DEMO_SECOND_ACCOUNT);
    // The UI hears it's connected again.
    loop {
        match events.blocking_recv().unwrap() {
            Event::ConnectionState {
                state: ConnectionState::Connected,
                account,
                ..
            } if account.as_str() == DEMO_SECOND_ACCOUNT => break,
            Event::Error { message, .. } => panic!("{message}"),
            _ => {}
        }
    }

    // Its chats are all still there, and it sends.
    sender
        .submit_blocking(
            serde_json::from_value(
                json!({"type": "list_chats", "request_id": 3, "account": DEMO_SECOND_ACCOUNT}),
            )
            .unwrap(),
        )
        .unwrap();
    loop {
        match events.blocking_recv().unwrap() {
            Event::Chats { chats, .. } => {
                assert!(chats.iter().any(|c| c.id.as_str() == "two-lucas"));
                break;
            }
            Event::Error { message, .. } => panic!("{message}"),
            _ => {}
        }
    }
    sender
        .submit_blocking(
            serde_json::from_value(json!({"type": "send_text", "request_id": 4, "account": DEMO_SECOND_ACCOUNT, "chat": "two-lucas", "text": "volví"}))
                .unwrap(),
        )
        .unwrap();
    loop {
        match events.blocking_recv().unwrap() {
            Event::Error { message, .. } => panic!("{message}"),
            event if event.request_id().is_some_and(|id| id.0 == 4) => break,
            _ => {}
        }
    }
    core.shutdown().unwrap();
}
