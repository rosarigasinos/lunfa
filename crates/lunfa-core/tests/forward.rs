//! Forwarding (`forward_message`) through the core on the demo backend: text and files
//! go as new messages to each chat asked, each chat checked as a send is, and what
//! can't be forwarded is refused before anything goes.

#![cfg(test)]

use lunfa_core::{
    DEMO_ACCOUNT, DEMO_ATTACHMENT_CHAT, DEMO_ATTACHMENT_MESSAGE, DEMO_CALL_CHAT, DEMO_EXAMPLE_CHAT,
    DEMO_EXAMPLE_MESSAGE, DEMO_REQUEST_CHAT, DEMO_VIEW_ONCE_MESSAGE, ErrorCode, Event, FakeBackend,
    SendAllowList, dispatch,
};
use serde_json::json;

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap()
}

/// The answer, and the events pushed on the way.
fn run(backend: &FakeBackend, command: serde_json::Value) -> (Event, Vec<Event>) {
    let command = serde_json::from_value(command).unwrap();
    let mut pushed = Vec::new();
    let answer = rt().block_on(dispatch(
        backend,
        &SendAllowList::default(),
        command,
        &mut |e| pushed.push(e),
    ));
    (answer, pushed)
}

fn forward(
    backend: &FakeBackend,
    chat: &str,
    message: &str,
    to: &[&str],
    comment: Option<&str>,
) -> (Event, Vec<Event>) {
    run(
        backend,
        json!({"type": "forward_message", "request_id": 1, "account": DEMO_ACCOUNT,
               "chat": chat, "message": message, "to": to, "comment": comment}),
    )
}

fn added(pushed: &[Event]) -> Vec<&lunfa_core::Message> {
    pushed
        .iter()
        .filter_map(|e| match e {
            Event::MessageAdded { message, .. } => Some(message),
            _ => None,
        })
        .collect()
}

#[test]
fn a_text_goes_to_each_chat_with_its_comment_after_it() {
    let backend = FakeBackend::demo_static();
    let (answer, pushed) = forward(
        &backend,
        DEMO_EXAMPLE_CHAT,
        DEMO_EXAMPLE_MESSAGE,
        &[DEMO_ATTACHMENT_CHAT, DEMO_CALL_CHAT],
        Some("mirá esto"),
    );
    let Event::Forwarded { sent, failed, .. } = answer else {
        panic!("{answer:?}");
    };
    assert!(failed.is_empty(), "{failed:?}");
    let chats: Vec<&str> = sent.iter().map(|s| s.chat.as_str()).collect();
    assert_eq!(chats, [DEMO_ATTACHMENT_CHAT, DEMO_CALL_CHAT]);
    assert!(sent.iter().all(|s| s.comment.is_some()));
    let new = added(&pushed);
    assert_eq!(new.len(), 4, "the message and its comment in each");
    assert!(new.iter().all(|m| m.from_me && m.extras.quote.is_none()));
    assert_eq!(new[1].text, "mirá esto");
    assert_eq!(new[0].chat.as_str(), DEMO_ATTACHMENT_CHAT);
}

#[test]
fn files_are_forwarded_with_their_caption() {
    let backend = FakeBackend::demo_static();
    let (answer, pushed) = forward(
        &backend,
        DEMO_ATTACHMENT_CHAT,
        DEMO_ATTACHMENT_MESSAGE,
        &[DEMO_EXAMPLE_CHAT],
        None,
    );
    assert!(
        matches!(answer, Event::Forwarded { ref failed, .. } if failed.is_empty()),
        "{answer:?}"
    );
    let new = added(&pushed);
    assert_eq!(new.len(), 1);
    assert!(!new[0].attachments.is_empty(), "the picture goes too");
}

#[test]
fn a_chat_that_refuses_doesnt_stop_the_others() {
    let backend = FakeBackend::demo_static();
    let (answer, pushed) = forward(
        &backend,
        DEMO_EXAMPLE_CHAT,
        DEMO_EXAMPLE_MESSAGE,
        &[DEMO_REQUEST_CHAT, DEMO_ATTACHMENT_CHAT],
        Some("ojo"),
    );
    let Event::Forwarded { sent, failed, .. } = answer else {
        panic!("{answer:?}");
    };
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].chat.as_str(), DEMO_ATTACHMENT_CHAT);
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].chat.as_str(), DEMO_REQUEST_CHAT);
    assert_eq!(failed[0].code, ErrorCode::NotAllowed);
    assert!(
        added(&pushed)
            .iter()
            .all(|m| m.chat.as_str() != DEMO_REQUEST_CHAT),
        "nothing, not even the comment, went to the request"
    );
}

#[test]
fn view_once_and_bad_targets_are_refused_before_anything_goes() {
    let backend = FakeBackend::demo_static();
    let (answer, pushed) = forward(
        &backend,
        DEMO_ATTACHMENT_CHAT,
        DEMO_VIEW_ONCE_MESSAGE,
        &[DEMO_EXAMPLE_CHAT],
        None,
    );
    assert!(
        matches!(
            answer,
            Event::Error {
                code: ErrorCode::NotAllowed,
                ..
            }
        ),
        "{answer:?}"
    );
    assert!(pushed.is_empty());
    let six = ["chat-a", "chat-b", "chat-c", "chat-d", "chat-e", "chat-f"];
    for to in [
        &six[..],
        &[][..],
        &[DEMO_EXAMPLE_CHAT, DEMO_EXAMPLE_CHAT][..],
    ] {
        let (answer, _) = forward(&backend, DEMO_EXAMPLE_CHAT, DEMO_EXAMPLE_MESSAGE, to, None);
        assert!(
            matches!(
                answer,
                Event::Error {
                    code: ErrorCode::InvalidCommand,
                    ..
                }
            ),
            "{to:?}: {answer:?}"
        );
    }
    let (answer, _) = forward(
        &backend,
        DEMO_EXAMPLE_CHAT,
        "chat-ana-nope",
        &[DEMO_CALL_CHAT],
        None,
    );
    assert!(
        matches!(
            answer,
            Event::Error {
                code: ErrorCode::NotFound,
                ..
            }
        ),
        "{answer:?}"
    );
}
