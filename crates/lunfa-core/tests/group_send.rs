//! Sending to groups (#255) through the core on the demo backend: a group we may write in
//! takes texts and replies like any chat; one that doesn't take ours says why in its
//! chat-list row and refuses every send.

#![cfg(test)]

use lunfa_core::{
    Backend, ChatSummary, Command, DEMO_ACCOUNT, DEMO_SECOND_ACCOUNT, ErrorCode, Event,
    FakeBackend, MessageStatus, SendAllowList, SendBlocked, Update, dispatch,
};
use serde_json::json;

/// The demo's group with every kind of message, which we may write in.
const OPEN_GROUP: &str = "group-asado";
/// The second demo account's group where only admins send.
const ADMINS_ONLY: &str = "two-futbol";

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

/// Every update the backend has pushed so far.
fn pushed(backend: &FakeBackend) -> Vec<Update> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap();
    let mut all = Vec::new();
    while let Ok(update) = rt.block_on(async {
        tokio::time::timeout(std::time::Duration::from_millis(1), backend.next_update()).await
    }) {
        all.push(update);
    }
    all
}

fn chat(backend: &FakeBackend, account: &str, id: &str) -> ChatSummary {
    let Event::Chats { chats, .. } = run(
        backend,
        json!({"type": "list_chats", "request_id": 3, "account": account}),
    ) else {
        panic!("no chats");
    };
    chats.into_iter().find(|c| c.id.as_str() == id).unwrap()
}

fn newest(backend: &FakeBackend, account: &str, id: &str) -> String {
    let Event::Messages { messages, .. } = run(
        backend,
        json!({"type": "load_messages", "request_id": 4, "account": account, "chat": id, "limit": 1}),
    ) else {
        panic!("no messages");
    };
    messages.last().unwrap().id.to_string()
}

#[test]
fn a_group_we_may_write_in_takes_texts_and_replies() {
    let backend = FakeBackend::demo_static_two_accounts();
    assert_eq!(chat(&backend, DEMO_ACCOUNT, OPEN_GROUP).send_blocked, None);
    let sent = run(
        &backend,
        json!({"type": "send_text", "request_id": 1, "account": DEMO_ACCOUNT, "chat": OPEN_GROUP, "text": "Llevo el vino"}),
    );
    let Event::MessageSent { message, .. } = sent else {
        panic!("not sent: {sent:?}");
    };
    assert_eq!(message.status, Some(MessageStatus::Sent));

    let quote = newest(&backend, DEMO_ACCOUNT, OPEN_GROUP);
    let reply = run(
        &backend,
        json!({"type": "send_text", "request_id": 2, "account": DEMO_ACCOUNT, "chat": OPEN_GROUP, "text": "Y hielo", "quote": quote}),
    );
    assert!(matches!(reply, Event::MessageSent { .. }), "{reply:?}");
}

#[test]
fn an_admins_only_group_says_so_and_refuses_our_sends() {
    let backend = FakeBackend::demo_static_two_accounts();
    let row = chat(&backend, DEMO_SECOND_ACCOUNT, ADMINS_ONLY);
    assert_eq!(row.send_blocked, Some(SendBlocked::AdminsOnly));
    assert_eq!(
        serde_json::to_value(&row).unwrap()["send_blocked"],
        "admins_only"
    );

    let quote = newest(&backend, DEMO_SECOND_ACCOUNT, ADMINS_ONLY);
    for command in [
        json!({"type": "send_text", "request_id": 1, "account": DEMO_SECOND_ACCOUNT, "chat": ADMINS_ONLY, "text": "Voy"}),
        json!({"type": "send_text", "request_id": 2, "account": DEMO_SECOND_ACCOUNT, "chat": ADMINS_ONLY, "text": "Voy", "quote": quote}),
    ] {
        let event = run(&backend, command);
        let Event::Error { code, message, .. } = &event else {
            panic!("sent: {event:?}");
        };
        assert_eq!(*code, ErrorCode::NotAllowed);
        assert!(message.contains("only admins"), "{message}");
    }
}

#[test]
fn a_chat_that_takes_sends_leaves_send_blocked_out_of_its_json() {
    let backend = FakeBackend::demo_static_two_accounts();
    let row = chat(&backend, DEMO_ACCOUNT, OPEN_GROUP);
    assert!(
        serde_json::to_value(&row)
            .unwrap()
            .get("send_blocked")
            .is_none()
    );
}

#[test]
fn a_group_message_that_missed_someone_names_them_and_a_retry_reaches_them() {
    use lunfa_core::DEMO_RETRY_MESSAGE;
    let backend = FakeBackend::demo_static_two_accounts();
    let Event::Messages { messages, .. } = run(
        &backend,
        json!({"type": "load_messages", "request_id": 1, "account": DEMO_ACCOUNT, "chat": OPEN_GROUP, "limit": 50}),
    ) else {
        panic!("no messages");
    };
    let missed = messages
        .iter()
        .find(|m| m.id.as_str() == DEMO_RETRY_MESSAGE)
        .unwrap();
    let delivery = missed.extras.group_delivery.as_ref().unwrap();
    assert_eq!((delivery.sent, delivery.total), (2, 3));
    assert_eq!(
        delivery.failed.first().map(|m| m.name.as_str()),
        Some("Ana")
    );

    let retry = || {
        run(
            &backend,
            json!({"type": "retry_send", "request_id": 2, "account": DEMO_ACCOUNT, "chat": OPEN_GROUP, "message": DEMO_RETRY_MESSAGE}),
        )
    };
    let Event::SendRetried { message, .. } = retry() else {
        panic!("not retried");
    };
    let delivery = message.extras.group_delivery.unwrap();
    assert_eq!((delivery.sent, delivery.total), (3, 3));
    assert!(delivery.failed.is_empty());

    let again = retry();
    assert!(
        matches!(
            &again,
            Event::Error {
                code: ErrorCode::NotAllowed,
                ..
            }
        ),
        "nobody left to reach: {again:?}"
    );
}

#[test]
fn a_message_deleted_for_everyone_is_never_sent_again() {
    use lunfa_core::DEMO_RETRY_MESSAGE;
    let backend = FakeBackend::demo_static_two_accounts();
    let deleted = run(
        &backend,
        json!({"type": "delete_message", "request_id": 1, "account": DEMO_ACCOUNT, "chat": OPEN_GROUP, "message": DEMO_RETRY_MESSAGE, "for_everyone": true}),
    );
    assert!(!matches!(deleted, Event::Error { .. }), "{deleted:?}");
    let retry = run(
        &backend,
        json!({"type": "retry_send", "request_id": 2, "account": DEMO_ACCOUNT, "chat": OPEN_GROUP, "message": DEMO_RETRY_MESSAGE}),
    );
    assert!(
        matches!(
            &retry,
            Event::Error {
                code: ErrorCode::NotAllowed,
                ..
            }
        ),
        "{retry:?}"
    );
}

#[test]
fn a_group_lists_its_members_and_a_text_mentions_one() {
    let backend = FakeBackend::demo_static_two_accounts();
    let Event::GroupMembers { members, .. } = run(
        &backend,
        json!({"type": "list_group_members", "request_id": 1, "account": DEMO_ACCOUNT, "chat": OPEN_GROUP}),
    ) else {
        panic!("no members");
    };
    let names: Vec<&str> = members.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, ["Ana", "Martín", "Lucía"]);
    let martin = members.get(1).unwrap().recipient.to_string();
    assert_eq!(martin, "chat-martin");

    let sent = run(
        &backend,
        json!({"type": "send_text", "request_id": 2, "account": DEMO_ACCOUNT, "chat": OPEN_GROUP,
               "text": "\u{FFFC} ¿traés carbón?", "mentions": [{"start": 0, "length": 1, "recipient": martin}]}),
    );
    let Event::MessageSent { message, .. } = sent else {
        panic!("not sent: {sent:?}");
    };
    let [mention] = message.extras.mentions.as_slice() else {
        panic!("one mention");
    };
    assert_eq!(mention.name, "Martín");
    let Event::Chats { chats, .. } = run(
        &backend,
        json!({"type": "list_chats", "request_id": 3, "account": DEMO_ACCOUNT}),
    ) else {
        panic!("no chats");
    };
    let row = chats.iter().find(|c| c.id.as_str() == OPEN_GROUP).unwrap();
    assert_eq!(
        row.last_message_preview.as_deref(),
        Some("@Martín ¿traés carbón?"),
        "the chat list names whom it mentions"
    );
    assert_eq!(
        mention.recipient.as_ref().map(ToString::to_string),
        Some(martin)
    );
}

#[test]
fn mentions_must_cover_a_placeholder_and_go_only_to_groups() {
    let backend = FakeBackend::demo_static_two_accounts();
    let send = |chat: &str, text: &str, start: u32| {
        run(
            &backend,
            json!({"type": "send_text", "request_id": 1, "account": DEMO_ACCOUNT, "chat": chat,
                   "text": text, "mentions": [{"start": start, "length": 1, "recipient": "chat-martin"}]}),
        )
    };
    let code = |event: Event| match event {
        Event::Error { code, .. } => Some(code),
        _ => None,
    };
    assert_eq!(
        code(send(OPEN_GROUP, "sin marca", 0)),
        Some(ErrorCode::InvalidCommand)
    );
    assert_eq!(
        code(send(OPEN_GROUP, "\u{FFFC}", 5)),
        Some(ErrorCode::InvalidCommand)
    );
    assert_eq!(
        code(send(lunfa_core::DEMO_EXAMPLE_CHAT, "\u{FFFC}", 0)),
        Some(ErrorCode::NotAllowed)
    );
    assert_eq!(
        code(run(
            &backend,
            json!({"type": "list_group_members", "request_id": 2, "account": DEMO_ACCOUNT, "chat": lunfa_core::DEMO_EXAMPLE_CHAT}),
        )),
        Some(ErrorCode::NotAllowed)
    );
}

#[test]
fn an_edited_message_is_never_sent_again_with_its_old_text() {
    use lunfa_core::DEMO_RETRY_MESSAGE;
    let backend = FakeBackend::demo_static_two_accounts();
    let edited = run(
        &backend,
        json!({"type": "edit_text", "request_id": 1, "account": DEMO_ACCOUNT, "chat": OPEN_GROUP, "message": DEMO_RETRY_MESSAGE, "text": "Yo no voy"}),
    );
    assert!(!matches!(edited, Event::Error { .. }), "{edited:?}");
    let retry = run(
        &backend,
        json!({"type": "retry_send", "request_id": 2, "account": DEMO_ACCOUNT, "chat": OPEN_GROUP, "message": DEMO_RETRY_MESSAGE}),
    );
    assert!(
        matches!(
            &retry,
            Event::Error {
                code: ErrorCode::NotAllowed,
                ..
            }
        ),
        "{retry:?}"
    );
}

#[test]
fn the_pushed_chat_row_names_whom_a_send_mentions() {
    let backend = FakeBackend::demo_static_two_accounts();
    let sent = run(
        &backend,
        json!({"type": "send_text", "request_id": 1, "account": DEMO_ACCOUNT, "chat": OPEN_GROUP,
               "text": "Che \u{FFFC} vení", "mentions": [{"start": 4, "length": 1, "recipient": "chat-ana"}]}),
    );
    assert!(matches!(sent, Event::MessageSent { .. }), "{sent:?}");
    let previews: Vec<Option<String>> = pushed(&backend)
        .into_iter()
        .filter_map(|update| match update {
            Update::ChatUpdated { chat, .. } if chat.id.as_str() == OPEN_GROUP => {
                Some(chat.last_message_preview)
            }
            _ => None,
        })
        .collect();
    assert_eq!(previews.last(), Some(&Some("Che @Ana vení".to_owned())));
}

#[test]
fn only_members_can_be_mentioned() {
    let backend = FakeBackend::demo_static_two_accounts();
    let sent = run(
        &backend,
        json!({"type": "send_text", "request_id": 1, "account": DEMO_ACCOUNT, "chat": OPEN_GROUP,
               "text": "\u{FFFC} hola", "mentions": [{"start": 0, "length": 1, "recipient": "chat-sofia"}]}),
    );
    assert!(
        matches!(
            &sent,
            Event::Error {
                code: ErrorCode::NotAllowed,
                ..
            }
        ),
        "{sent:?}"
    );
}

#[test]
fn an_edit_carries_its_mentions_and_replaces_the_old_ones() {
    let backend = FakeBackend::demo_static_two_accounts();
    let sent = run(
        &backend,
        json!({"type": "send_text", "request_id": 1, "account": DEMO_ACCOUNT, "chat": OPEN_GROUP,
               "text": "\u{FFFC} traé hielo", "mentions": [{"start": 0, "length": 1, "recipient": "chat-martin"}]}),
    );
    let Event::MessageSent { message, .. } = sent else {
        panic!("not sent: {sent:?}");
    };
    let edit = |text: &str, mentions: serde_json::Value| {
        run(
            &backend,
            json!({"type": "edit_text", "request_id": 2, "account": DEMO_ACCOUNT, "chat": OPEN_GROUP,
                   "message": message.id, "text": text, "mentions": mentions}),
        )
    };
    let edited = edit(
        "\u{FFFC} y \u{FFFC}, traigan hielo",
        json!([{"start": 0, "length": 1, "recipient": "chat-martin"},
               {"start": 4, "length": 1, "recipient": "chat-ana"}]),
    );
    let Event::MessageEdited { message: after, .. } = edited else {
        panic!("not edited: {edited:?}");
    };
    let names: Vec<&str> = after
        .extras
        .mentions
        .iter()
        .map(|m| m.name.as_str())
        .collect();
    assert_eq!(names, ["Martín", "Ana"]);
    // The pushed row and the stored one keep them too, not only the answer.
    let pushed_names: Vec<Vec<String>> = pushed(&backend)
        .into_iter()
        .filter_map(|update| match update {
            Update::MessageUpdated { message: m, .. } if m.id == message.id => {
                Some(m.extras.mentions.into_iter().map(|m| m.name).collect())
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        pushed_names.last().map(Vec::as_slice),
        Some(["Martín".to_owned(), "Ana".to_owned()].as_slice())
    );
    let Event::Messages { messages, .. } = run(
        &backend,
        json!({"type": "load_messages", "request_id": 4, "account": DEMO_ACCOUNT, "chat": OPEN_GROUP, "limit": 1}),
    ) else {
        panic!("no messages");
    };
    assert_eq!(messages.last().unwrap().extras.mentions.len(), 2);

    let plain = edit("traigan hielo", json!([]));
    let Event::MessageEdited { message: plain, .. } = plain else {
        panic!("not edited: {plain:?}");
    };
    assert!(
        plain.extras.mentions.is_empty(),
        "an edit replaces the mentions"
    );

    let outsider = edit(
        "\u{FFFC} hielo",
        json!([{"start": 0, "length": 1, "recipient": "chat-sofia"}]),
    );
    assert!(
        matches!(
            &outsider,
            Event::Error {
                code: ErrorCode::NotAllowed,
                ..
            }
        ),
        "{outsider:?}"
    );
    let unplaced = edit(
        "sin marca",
        json!([{"start": 0, "length": 1, "recipient": "chat-martin"}]),
    );
    assert!(
        matches!(
            &unplaced,
            Event::Error {
                code: ErrorCode::InvalidCommand,
                ..
            }
        ),
        "{unplaced:?}"
    );
}
