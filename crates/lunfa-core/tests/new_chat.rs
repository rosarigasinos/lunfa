//! Starting a chat with a contact who has none yet, through the core on the demo
//! backend: the contract the UI builds on.

#![cfg(test)]

use lunfa_core::{
    Command, DEMO_ACCOUNT, DEMO_EXAMPLE_CHAT, DEMO_NEW_CONTACTS, ErrorCode, Event, FakeBackend,
    SendAllowList, dispatch,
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
fn a_contact_without_a_chat_gets_one_that_is_accepted_and_sends() {
    let backend = FakeBackend::demo_static();
    let Event::Contacts { contacts, .. } = run(
        &backend,
        json!({"type": "list_contacts", "request_id": 1, "account": DEMO_ACCOUNT}),
    ) else {
        panic!("no contacts");
    };
    let names: Vec<&str> = contacts.iter().map(|c| c.name.as_str()).collect();
    let mut sorted = names.clone();
    sorted.sort_by_key(|n| n.to_lowercase());
    assert_eq!(names, sorted, "by name");
    let ana = contacts.iter().find(|c| c.name == "Ana").unwrap();
    assert!(ana.has_chat);
    assert_eq!(ana.recipient.as_str(), DEMO_EXAMPLE_CHAT);
    let new = contacts
        .iter()
        .find(|c| c.name == DEMO_NEW_CONTACTS[0])
        .unwrap()
        .clone();
    assert!(!new.has_chat);
    // Diego's chat is a message request: answered there, not offered here.
    assert!(!names.contains(&"Diego"), "{names:?}");

    // The filter ignores case.
    let Event::Contacts { contacts, .. } = run(
        &backend,
        json!({"type": "list_contacts", "request_id": 2, "account": DEMO_ACCOUNT, "query": "VALEN"}),
    ) else {
        panic!("no contacts");
    };
    assert_eq!(contacts, vec![new.clone()]);

    let opened = run(
        &backend,
        json!({"type": "open_direct_chat", "request_id": 3, "account": DEMO_ACCOUNT, "recipient": new.recipient}),
    );
    let Event::DirectChatOpened { chat, .. } = opened else {
        panic!("{opened:?}");
    };
    assert_eq!(chat.id, new.recipient);
    assert_eq!(chat.title, new.name);
    assert!(!chat.request, "a chat we start is never a request");

    // Now in the list, and opening it again gives the same row.
    let Event::Chats { chats, .. } = run(
        &backend,
        json!({"type": "list_chats", "request_id": 4, "account": DEMO_ACCOUNT}),
    ) else {
        panic!("no chats");
    };
    assert_eq!(chats.first().map(|c| &c.id), Some(&new.recipient), "on top");
    let again = run(
        &backend,
        json!({"type": "open_direct_chat", "request_id": 5, "account": DEMO_ACCOUNT, "recipient": new.recipient}),
    );
    assert!(matches!(again, Event::DirectChatOpened { chat: ref c, .. } if c.id == new.recipient));
    let sent = run(
        &backend,
        json!({"type": "send_text", "request_id": 6, "account": DEMO_ACCOUNT, "chat": new.recipient, "text": "hola"}),
    );
    assert!(matches!(sent, Event::MessageSent { .. }), "{sent:?}");
}

#[test]
fn only_contacts_get_a_chat() {
    let backend = FakeBackend::demo_static();
    let refused = run(
        &backend,
        json!({"type": "open_direct_chat", "request_id": 1, "account": DEMO_ACCOUNT, "recipient": "chat-nobody"}),
    );
    assert!(
        matches!(
            refused,
            Event::Error {
                code: ErrorCode::NotFound,
                ..
            }
        ),
        "{refused:?}"
    );
}
