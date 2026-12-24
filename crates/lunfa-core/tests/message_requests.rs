//! Message requests (#208) through the core on the demo backend: a chat from someone we
//! never wrote to takes nothing until accepted, and accept, block, unblock and delete
//! push what changed.

#![cfg(test)]

use lunfa_core::{
    AccountId, Backend, ChatId, ChatSummary, Command, DEMO_ACCOUNT, DEMO_EXAMPLE_CHAT,
    DEMO_REQUEST_CHAT, ErrorCode, Event, FakeBackend, SendAllowList, Update, dispatch,
};
use serde_json::json;

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap()
}

fn run(backend: &FakeBackend, command: serde_json::Value) -> Event {
    let command: Command = serde_json::from_value(command).unwrap();
    rt().block_on(dispatch(
        backend,
        &SendAllowList::default(),
        command,
        &mut |_| {},
    ))
}

fn answer(backend: &FakeBackend, kind: &str) -> Event {
    run(
        backend,
        json!({"type": kind, "request_id": 1, "account": DEMO_ACCOUNT, "chat": DEMO_REQUEST_CHAT}),
    )
}

fn send(backend: &FakeBackend, chat: &str) -> Event {
    run(
        backend,
        json!({"type": "send_text", "request_id": 2, "account": DEMO_ACCOUNT, "chat": chat, "text": "hola"}),
    )
}

fn chat(backend: &FakeBackend, id: &str) -> Option<ChatSummary> {
    let Event::Chats { chats, .. } = run(
        backend,
        json!({"type": "list_chats", "request_id": 3, "account": DEMO_ACCOUNT}),
    ) else {
        panic!("no chats");
    };
    chats.into_iter().find(|c| c.id.as_str() == id)
}

fn pushed(backend: &FakeBackend) -> Vec<Update> {
    let rt = rt();
    let mut all = Vec::new();
    while let Ok(update) = rt.block_on(async {
        tokio::time::timeout(std::time::Duration::from_millis(1), backend.next_update()).await
    }) {
        all.push(update);
    }
    all
}

fn not_allowed(event: &Event) -> bool {
    matches!(
        event,
        Event::Error {
            code: ErrorCode::NotAllowed,
            ..
        }
    )
}

#[test]
fn a_request_takes_no_sends_until_accepted() {
    let backend = FakeBackend::demo_static();
    assert!(chat(&backend, DEMO_REQUEST_CHAT).unwrap().request);
    assert!(not_allowed(&send(&backend, DEMO_REQUEST_CHAT)));
    // Typing is dropped quietly instead (the UI sends it on every key press), and
    // schedules are refused by the running core (tests/scheduled_sends.rs).
    for (kind, extra) in [
        (
            "react",
            json!({"message": "1:x", "emoji": "👍", "remove": false}),
        ),
        (
            "delete_message",
            json!({"message": "1:x", "for_everyone": true}),
        ),
    ] {
        let mut command = json!({"type": kind, "request_id": 4, "account": DEMO_ACCOUNT, "chat": DEMO_REQUEST_CHAT});
        for (k, v) in extra.as_object().unwrap() {
            command[k] = v.clone();
        }
        let event = run(&backend, command);
        assert!(not_allowed(&event), "{kind}: {event:?}");
    }
    // Other chats are untouched.
    assert!(!not_allowed(&send(&backend, DEMO_EXAMPLE_CHAT)));

    let event = answer(&backend, "accept_chat");
    assert!(matches!(event, Event::ChatAccepted { .. }), "{event:?}");
    let row = chat(&backend, DEMO_REQUEST_CHAT).unwrap();
    assert!(!row.request && !row.blocked);
    assert!(pushed(&backend).iter().any(
        |u| matches!(u, Update::ChatUpdated { chat, .. } if chat.id.as_str() == DEMO_REQUEST_CHAT && !chat.request)
    ));
    assert!(!not_allowed(&send(&backend, DEMO_REQUEST_CHAT)));
}

#[test]
fn block_answers_the_request_and_unblock_opens_the_chat() {
    let backend = FakeBackend::demo_static();
    assert!(matches!(
        answer(&backend, "block_chat"),
        Event::ChatBlocked { .. }
    ));
    let row = chat(&backend, DEMO_REQUEST_CHAT).unwrap();
    assert!(row.blocked && !row.request);
    assert!(not_allowed(&send(&backend, DEMO_REQUEST_CHAT)));

    assert!(matches!(
        answer(&backend, "unblock_chat"),
        Event::ChatUnblocked { .. }
    ));
    assert!(!chat(&backend, DEMO_REQUEST_CHAT).unwrap().blocked);
    assert!(!not_allowed(&send(&backend, DEMO_REQUEST_CHAT)));
}

#[test]
fn delete_removes_the_chat_and_pushes_chat_removed() {
    let backend = FakeBackend::demo_static();
    assert!(matches!(
        answer(&backend, "delete_chat"),
        Event::ChatDeleted { .. }
    ));
    assert!(chat(&backend, DEMO_REQUEST_CHAT).is_none());
    let request = ChatId::try_from(DEMO_REQUEST_CHAT).unwrap();
    let account = AccountId::try_from(DEMO_ACCOUNT).unwrap();
    assert!(pushed(&backend).iter().any(
        |u| matches!(u, Update::ChatRemoved { chat, account: a } if chat == &request && a == &account)
    ));
    // A second answer finds no chat.
    let event = answer(&backend, "accept_chat");
    assert!(
        matches!(
            event,
            Event::Error {
                code: ErrorCode::NotFound,
                ..
            }
        ),
        "{event:?}"
    );
}

#[test]
fn groups_take_no_requests_yet() {
    let backend = FakeBackend::demo_static();
    let event = run(
        &backend,
        json!({"type": "block_chat", "request_id": 1, "account": DEMO_ACCOUNT, "chat": "group-asado"}),
    );
    assert!(
        matches!(
            event,
            Event::Error {
                code: ErrorCode::Unsupported,
                ..
            }
        ),
        "{event:?}"
    );
}

#[test]
fn a_request_can_be_read_here() {
    // Reading a request clears its unread count here; the presage backend sends its
    // person no read receipt until the chat is accepted.
    let backend = FakeBackend::demo_static();
    let Event::Messages { messages, .. } = run(
        &backend,
        json!({"type": "load_messages", "request_id": 5, "account": DEMO_ACCOUNT, "chat": DEMO_REQUEST_CHAT, "limit": 10}),
    ) else {
        panic!("no messages");
    };
    let newest = messages.last().unwrap();
    let event = run(
        &backend,
        json!({"type": "mark_read", "request_id": 6, "account": DEMO_ACCOUNT, "chat": DEMO_REQUEST_CHAT, "up_to": newest.id}),
    );
    assert!(matches!(event, Event::MarkedRead { .. }), "{event:?}");
    assert_eq!(chat(&backend, DEMO_REQUEST_CHAT).unwrap().unread_count, 0);
}
