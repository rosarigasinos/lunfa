//! Drafts and scroll anchors through the core on the demo backend (#41): kept per chat,
//! carried on the chat's rows, cleared on request, and never sent anywhere.

#![cfg(test)]

use lunfa_core::{
    AccountId, ChatId, ChatSummary, Command, DEMO_ACCOUNT, DEMO_EXAMPLE_CHAT, DEMO_EXAMPLE_MESSAGE,
    ErrorCode, Event, FakeBackend, MessageId, RequestId, SendAllowList, TEXT_MAX_CHARS, dispatch,
};

fn run(backend: &FakeBackend, command: Command) -> Event {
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

fn account() -> AccountId {
    AccountId::try_from(DEMO_ACCOUNT).unwrap()
}

fn chat() -> ChatId {
    ChatId::try_from(DEMO_EXAMPLE_CHAT).unwrap()
}

fn row(backend: &FakeBackend) -> ChatSummary {
    let Event::Chats { chats, .. } = run(
        backend,
        Command::ListChats {
            request_id: RequestId(1),
            account: account(),
        },
    ) else {
        panic!("no chats");
    };
    chats.into_iter().find(|c| c.id == chat()).unwrap()
}

fn draft(text: &str) -> Command {
    Command::SetDraft {
        request_id: RequestId(2),
        account: account(),
        chat: chat(),
        text: text.to_owned(),
    }
}

fn anchor(message: Option<&str>, offset: i32) -> Command {
    Command::SetScrollAnchor {
        request_id: RequestId(3),
        account: account(),
        chat: chat(),
        message: message.map(|m| MessageId::try_from(m).unwrap()),
        offset,
    }
}

#[test]
fn a_draft_is_kept_on_the_chat_row_and_cleared_by_an_empty_one() {
    let backend = FakeBackend::demo();
    assert_eq!(row(&backend).draft, None);
    assert_eq!(
        run(&backend, draft("nos vemos")),
        Event::ChatStateSaved {
            request_id: RequestId(2),
            account: account(),
            chat: chat(),
        }
    );
    assert_eq!(row(&backend).draft.as_deref(), Some("nos vemos"));
    assert!(matches!(
        run(&backend, draft("")),
        Event::ChatStateSaved { .. }
    ));
    assert_eq!(row(&backend).draft, None);
}

#[test]
fn a_scroll_anchor_is_kept_and_cleared_without_a_message() {
    let backend = FakeBackend::demo();
    assert!(matches!(
        run(&backend, anchor(Some(DEMO_EXAMPLE_MESSAGE), -24)),
        Event::ChatStateSaved { .. }
    ));
    let (message, offset) = row(&backend).scroll_anchor.unwrap();
    assert_eq!((message.as_str(), offset), (DEMO_EXAMPLE_MESSAGE, -24));
    run(&backend, anchor(None, 0));
    assert_eq!(row(&backend).scroll_anchor, None);
}

#[test]
fn a_draft_too_long_or_for_an_unknown_chat_is_refused() {
    let backend = FakeBackend::demo();
    let long = "a".repeat(TEXT_MAX_CHARS + 1);
    let Event::Error { code, .. } = run(&backend, draft(&long)) else {
        panic!("a long draft was kept");
    };
    assert_eq!(code, ErrorCode::InvalidCommand);
    // Exactly at the limit is fine.
    let at_limit = "a".repeat(TEXT_MAX_CHARS);
    assert!(matches!(
        run(&backend, draft(&at_limit)),
        Event::ChatStateSaved { .. }
    ));

    let unknown = Command::SetDraft {
        request_id: RequestId(4),
        account: account(),
        chat: ChatId::try_from("chat-nobody").unwrap(),
        text: "hola".to_owned(),
    };
    let Event::Error { code, .. } = run(&backend, unknown) else {
        panic!("an unknown chat kept a draft");
    };
    assert_eq!(code, ErrorCode::NotFound);
}

#[test]
fn the_json_leaves_out_what_is_not_set() {
    let backend = FakeBackend::demo();
    let json = serde_json::to_value(row(&backend)).unwrap();
    assert!(json.get("draft").is_none() && json.get("scroll_anchor").is_none());
    run(&backend, anchor(Some(DEMO_EXAMPLE_MESSAGE), 12));
    let json = serde_json::to_value(row(&backend)).unwrap();
    assert_eq!(
        json["scroll_anchor"],
        serde_json::json!([DEMO_EXAMPLE_MESSAGE, 12])
    );
}
