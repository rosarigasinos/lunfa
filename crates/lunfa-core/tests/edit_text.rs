//! `edit_text` through the core on the demo backend (#41: Up edits your last message):
//! our own sent messages within 24 hours can be edited; everything else is refused and
//! left as it was.

#![cfg(test)]

use lunfa_core::{
    AccountId, Backend, ChatId, Command, DEMO_ACCOUNT, DEMO_STATIC_NOW_MS, EDIT_WINDOW_MS,
    ErrorCode, Event, FakeBackend, Message, MessageId, RequestId, SendAllowList, Update, dispatch,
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

fn run(backend: &FakeBackend, command: Command) -> Event {
    rt().block_on(dispatch(
        backend,
        &SendAllowList::default(),
        command,
        &mut |_| {},
    ))
}

fn edit(chat: &ChatId, message: &MessageId, text: &str) -> Command {
    Command::EditText {
        request_id: RequestId(7),
        account: account(),
        chat: chat.clone(),
        message: message.clone(),
        text: text.to_owned(),
        mentions: Vec::new(),
    }
}

/// Every demo message, with its chat.
fn all_messages(backend: &FakeBackend) -> Vec<Message> {
    let Event::Chats { chats, .. } = run(
        backend,
        Command::ListChats {
            request_id: RequestId(1),
            account: account(),
        },
    ) else {
        panic!("no chats");
    };
    let mut all = Vec::new();
    for chat in chats {
        // From JSON, so new optional fields of load_messages don't break this test.
        let load = serde_json::from_value(serde_json::json!({
            "type": "load_messages",
            "request_id": 2,
            "account": DEMO_ACCOUNT,
            "chat": chat.id,
            "limit": 500,
        }))
        .unwrap();
        let Event::Messages { messages, .. } = run(backend, load) else {
            panic!("no messages");
        };
        all.extend(messages);
    }
    all
}

fn find(backend: &FakeBackend, pred: impl Fn(&Message) -> bool) -> Message {
    all_messages(backend)
        .into_iter()
        .find(pred)
        .expect("the demo data has such a message")
}

fn code(event: &Event) -> Option<ErrorCode> {
    match event {
        Event::Error { code, .. } => Some(*code),
        _ => None,
    }
}

fn recent(m: &Message) -> bool {
    DEMO_STATIC_NOW_MS - m.sent_at_ms < EDIT_WINDOW_MS
}

#[test]
fn our_recent_message_gets_the_new_text() {
    let backend = FakeBackend::demo_static();
    let mine = find(&backend, |m| m.from_me && recent(m));
    let event = run(&backend, edit(&mine.chat, &mine.id, "hola de nuevo"));
    let Event::MessageEdited { message, .. } = event else {
        panic!("expected message_edited, got {event:?}");
    };
    assert_eq!(message.id, mine.id);
    assert_eq!(message.text, "hola de nuevo");
    assert_eq!(message.sent_at_ms, mine.sent_at_ms);
    assert!(message.extras.edited_at_ms.is_some(), "marked edited");

    let stored = find(&backend, |m| m.id == mine.id);
    assert_eq!(stored.text, "hola de nuevo");

    // Other views of the chat hear about it too.
    let pushed = rt().block_on(backend.next_update());
    let pushed = match pushed {
        Update::ChatUpdated { .. } => rt().block_on(backend.next_update()),
        other => other,
    };
    let Update::MessageUpdated { message, .. } = pushed else {
        panic!("expected message_updated, got {pushed:?}");
    };
    assert_eq!(message.text, "hola de nuevo");
}

#[test]
fn editing_the_last_message_updates_the_chat_preview() {
    let backend = FakeBackend::demo_static();
    let sent = run(
        &backend,
        Command::SendText {
            request_id: RequestId(3),
            account: account(),
            chat: ChatId::try_from(lunfa_core::DEMO_EXAMPLE_CHAT).unwrap(),
            text: "primera versión".into(),
            quote: None,
            mentions: Vec::new(),
        },
    );
    let Event::MessageSent { message, .. } = sent else {
        panic!("{sent:?}");
    };
    let event = run(
        &backend,
        edit(&message.chat, &message.id, "segunda versión"),
    );
    assert!(matches!(event, Event::MessageEdited { .. }), "{event:?}");
    let Event::Chats { chats, .. } = run(
        &backend,
        Command::ListChats {
            request_id: RequestId(4),
            account: account(),
        },
    ) else {
        panic!("no chats");
    };
    let row = chats.iter().find(|c| c.id == message.chat).unwrap();
    assert_eq!(row.last_message_preview.as_deref(), Some("segunda versión"));
}

#[test]
fn the_example_message_is_editable() {
    let backend = FakeBackend::demo_static();
    let id = MessageId::try_from(lunfa_core::DEMO_EDITABLE_MESSAGE).unwrap();
    let m = find(&backend, |m| m.id == id);
    assert!(m.from_me && recent(&m), "{m:?}");
}

#[test]
fn someone_else_s_message_is_not_allowed() {
    let backend = FakeBackend::demo_static();
    let theirs = find(&backend, |m| !m.from_me && recent(m));
    let event = run(&backend, edit(&theirs.chat, &theirs.id, "no"));
    assert_eq!(code(&event), Some(ErrorCode::NotAllowed), "{event:?}");
    assert_eq!(find(&backend, |m| m.id == theirs.id).text, theirs.text);
}

#[test]
fn a_message_older_than_a_day_is_not_allowed() {
    let backend = FakeBackend::demo_static();
    let old = find(&backend, |m| m.from_me && !recent(m));
    let event = run(&backend, edit(&old.chat, &old.id, "tarde"));
    assert_eq!(code(&event), Some(ErrorCode::NotAllowed), "{event:?}");
    let Event::Error { message, .. } = event else {
        unreachable!()
    };
    assert!(message.contains("24 hours"), "{message}");
    assert!(
        !message.contains("tarde"),
        "the refusal never echoes the text: {message}"
    );
}

#[test]
fn the_text_rules_are_those_of_send_text() {
    let backend = FakeBackend::demo_static();
    let mine = find(&backend, |m| m.from_me && recent(m));
    for text in ["", "   ", &"x".repeat(lunfa_core::TEXT_MAX_CHARS + 1)] {
        let event = run(&backend, edit(&mine.chat, &mine.id, text));
        assert_eq!(code(&event), Some(ErrorCode::InvalidCommand), "{event:?}");
    }
    assert_eq!(find(&backend, |m| m.id == mine.id).text, mine.text);
}

#[test]
fn an_unknown_message_is_not_found() {
    let backend = FakeBackend::demo_static();
    let chat = ChatId::try_from(lunfa_core::DEMO_EXAMPLE_CHAT).unwrap();
    let event = run(
        &backend,
        edit(&chat, &MessageId::try_from("no-such").unwrap(), "x"),
    );
    assert_eq!(code(&event), Some(ErrorCode::NotFound), "{event:?}");
}
