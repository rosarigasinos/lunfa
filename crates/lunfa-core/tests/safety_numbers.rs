//! Safety numbers through the core on the demo backend: a changed key puts a notice in
//! the person's chat and their groups, holds sends as Signal does (someone verified,
//! or a change moments old), and accepting it lets them go.

#![cfg(test)]

use lunfa_core::safety::Verified;
use lunfa_core::{
    AccountId, Backend, ChatId, Command, DEMO_ACCOUNT, DEMO_CALL_CHAT, DEMO_EXAMPLE_CHAT,
    ErrorCode, Event, FakeBackend, MessageKind, SendAllowList, Update, dispatch,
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

fn send(backend: &FakeBackend, chat: &str) -> Event {
    run(
        backend,
        json!({"type": "send_text", "request_id": 2, "account": DEMO_ACCOUNT, "chat": chat, "text": "hola"}),
    )
}

fn number(backend: &FakeBackend) -> Event {
    run(
        backend,
        json!({"type": "get_safety_number", "request_id": 3, "account": DEMO_ACCOUNT, "chat": DEMO_EXAMPLE_CHAT}),
    )
}

fn accept(backend: &FakeBackend) -> Event {
    run(
        backend,
        json!({"type": "accept_safety_number", "request_id": 4, "account": DEMO_ACCOUNT, "chat": DEMO_EXAMPLE_CHAT}),
    )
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

fn held(event: &Event) -> bool {
    matches!(
        event,
        Event::Error { code: ErrorCode::UntrustedIdentity, message, .. } if message.contains("Ana")
    )
}

fn account() -> AccountId {
    AccountId::try_from(DEMO_ACCOUNT).unwrap()
}

fn ana() -> ChatId {
    ChatId::try_from(DEMO_EXAMPLE_CHAT).unwrap()
}

#[test]
fn a_verified_contact_whose_key_changes_is_held_in_their_chat_and_groups_until_accepted() {
    let backend = FakeBackend::demo_static();
    let Event::SafetyNumber {
        digits: before,
        changed: false,
        verified: Verified::Default,
        ..
    } = number(&backend)
    else {
        panic!("no safety number");
    };
    assert_eq!(before.len(), 60);
    assert!(matches!(
        send(&backend, DEMO_EXAMPLE_CHAT),
        Event::MessageSent { .. }
    ));
    pushed(&backend);

    backend
        .change_safety_number(&account(), &ana(), true)
        .unwrap();
    let notices: Vec<_> = pushed(&backend)
        .into_iter()
        .filter_map(|u| match u {
            Update::MessageAdded { message, .. }
                if message.extras.kind == MessageKind::SafetyNumberChange =>
            {
                Some(message)
            }
            _ => None,
        })
        .collect();
    let chats: Vec<&str> = notices.iter().map(|m| m.chat.as_str()).collect();
    assert!(chats.contains(&DEMO_EXAMPLE_CHAT), "{chats:?}");
    assert!(
        chats.contains(&DEMO_CALL_CHAT),
        "Ana's group too: {chats:?}"
    );
    assert!(
        notices
            .iter()
            .all(|m| m.text == "Your safety number with Ana changed")
    );
    assert!(!MessageKind::SafetyNumberChange.counts_as_unread());

    assert!(held(&send(&backend, DEMO_EXAMPLE_CHAT)));
    assert!(
        held(&send(&backend, DEMO_CALL_CHAT)),
        "a group with her is held too"
    );
    assert!(
        matches!(send(&backend, "chat-sofia"), Event::MessageSent { .. }),
        "others aren't"
    );
    let Event::SafetyNumber {
        digits: after,
        changed: true,
        verified: Verified::Unverified,
        ..
    } = number(&backend)
    else {
        panic!("no safety number");
    };
    assert_ne!(before, after);

    assert!(matches!(
        accept(&backend),
        Event::SafetyNumberAccepted { .. }
    ));
    assert!(matches!(
        send(&backend, DEMO_EXAMPLE_CHAT),
        Event::MessageSent { .. }
    ));
    assert!(matches!(
        send(&backend, DEMO_CALL_CHAT),
        Event::MessageSent { .. }
    ));
    assert!(matches!(
        number(&backend),
        Event::SafetyNumber {
            verified: Verified::Default,
            ..
        }
    ));
}

#[test]
fn an_unverified_contact_is_held_only_moments_after_a_change() {
    // The static demo's clock stands still: "moments after" lasts.
    let backend = FakeBackend::demo_static();
    backend
        .change_safety_number(&account(), &ana(), false)
        .unwrap();
    assert!(held(&send(&backend, DEMO_EXAMPLE_CHAT)));
    assert!(matches!(
        accept(&backend),
        Event::SafetyNumberAccepted { .. }
    ));
    assert!(matches!(
        send(&backend, DEMO_EXAMPLE_CHAT),
        Event::MessageSent { .. }
    ));

    // A live clock: the hold ends by itself after the window.
    let backend = FakeBackend::demo_two_accounts();
    backend
        .change_safety_number(&account(), &ana(), false)
        .unwrap();
    assert!(held(&send(&backend, DEMO_EXAMPLE_CHAT)));
    std::thread::sleep(std::time::Duration::from_millis(
        lunfa_core::safety::APPROVAL_WINDOW_MS + 100,
    ));
    assert!(matches!(
        send(&backend, DEMO_EXAMPLE_CHAT),
        Event::MessageSent { .. }
    ));
}

#[test]
fn groups_and_note_to_self_have_no_safety_number() {
    let backend = FakeBackend::demo_static();
    let event = run(
        &backend,
        json!({"type": "get_safety_number", "request_id": 3, "account": DEMO_ACCOUNT, "chat": DEMO_CALL_CHAT}),
    );
    assert!(
        matches!(
            event,
            Event::Error {
                code: ErrorCode::NotAllowed,
                ..
            }
        ),
        "{event:?}"
    );
    let event = run(
        &backend,
        json!({"type": "accept_safety_number", "request_id": 4, "account": DEMO_ACCOUNT, "chat": "chat-nobody"}),
    );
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
fn held_people_are_listed_by_name_and_direct_chat() {
    let backend = FakeBackend::demo_static();
    let list = |chat: &str| {
        let Event::HeldPeople { people, .. } = run(
            &backend,
            json!({"type": "list_held_people", "request_id": 5, "account": DEMO_ACCOUNT, "chat": chat}),
        ) else {
            panic!("no list");
        };
        people
    };
    assert!(list(DEMO_CALL_CHAT).is_empty());
    backend
        .change_safety_number(&account(), &ana(), true)
        .unwrap();
    let held = list(DEMO_CALL_CHAT);
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].name, "Ana");
    assert_eq!(held[0].chat, ana());
    assert_eq!(list(DEMO_EXAMPLE_CHAT), held);
    assert!(list("chat-sofia").is_empty());
    accept(&backend);
    assert!(list(DEMO_CALL_CHAT).is_empty());
}

#[test]
fn the_demo_flag_starts_with_anas_number_changed() {
    let backend = FakeBackend::demo_changed_safety_number();
    assert!(held(&send(&backend, DEMO_EXAMPLE_CHAT)));
}
