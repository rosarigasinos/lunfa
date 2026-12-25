//! Replies, reactions and deletes (#36), and typing (#37), through the core on the demo
//! backend: the contract the UI builds on.

#![cfg(test)]

use lunfa_core::{
    AccountId, Backend, ChatId, Command, DELETE_WINDOW_MS, DEMO_ACCOUNT, DEMO_EXAMPLE_CHAT,
    DEMO_STATIC_NOW_MS, ErrorCode, Event, FakeBackend, Message, MessageId, REACTION_MAX_CHARS,
    RequestId, SendAllowList, Update, dispatch,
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

fn example_chat() -> ChatId {
    ChatId::try_from(DEMO_EXAMPLE_CHAT).unwrap()
}

fn run(backend: &FakeBackend, command: Command) -> Event {
    rt().block_on(dispatch(
        backend,
        &SendAllowList::default(),
        command,
        &mut |_| {},
    ))
}

fn messages(backend: &FakeBackend, chat: &ChatId) -> Vec<Message> {
    let load = serde_json::from_value(serde_json::json!({
        "type": "load_messages",
        "request_id": 2,
        "account": DEMO_ACCOUNT,
        "chat": chat,
        "limit": 500,
    }))
    .unwrap();
    let Event::Messages { messages, .. } = run(backend, load) else {
        panic!("no messages");
    };
    messages
}

fn find(backend: &FakeBackend, pred: impl Fn(&Message) -> bool) -> Message {
    messages(backend, &example_chat())
        .into_iter()
        .find(pred)
        .expect("the demo chat has such a message")
}

fn stored(backend: &FakeBackend, id: &MessageId) -> Option<Message> {
    messages(backend, &example_chat())
        .into_iter()
        .find(|m| &m.id == id)
}

/// Everything the backend pushed so far.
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

fn code(event: &Event) -> Option<ErrorCode> {
    match event {
        Event::Error { code, .. } => Some(*code),
        _ => None,
    }
}

fn recent(m: &Message) -> bool {
    DEMO_STATIC_NOW_MS - m.sent_at_ms < DELETE_WINDOW_MS
}

fn reply(text: &str, quote: &MessageId) -> Command {
    Command::SendText {
        request_id: RequestId(3),
        account: account(),
        chat: example_chat(),
        text: text.to_owned(),
        quote: Some(quote.clone()),
        mentions: Vec::new(),
    }
}

fn react(message: &MessageId, emoji: &str, remove: bool) -> Command {
    Command::React {
        request_id: RequestId(4),
        account: account(),
        chat: example_chat(),
        message: message.clone(),
        emoji: emoji.to_owned(),
        remove,
    }
}

fn delete(message: &MessageId, for_everyone: bool) -> Command {
    Command::DeleteMessage {
        request_id: RequestId(5),
        account: account(),
        chat: example_chat(),
        message: message.clone(),
        for_everyone,
    }
}

#[test]
fn a_reply_carries_its_quote() {
    let backend = FakeBackend::demo_static();
    let theirs = find(&backend, |m| !m.from_me && !m.text.is_empty());
    let event = run(&backend, reply("sí, dale", &theirs.id));
    let Event::MessageSent { message, .. } = event else {
        panic!("expected message_sent, got {event:?}");
    };
    let quote = message.extras.quote.as_ref().expect("quoted");
    assert_eq!(quote.message.as_ref(), Some(&theirs.id));
    assert!(!quote.from_me);
    assert_eq!(quote.sender_name, theirs.sender_name);
    assert_eq!(quote.text, theirs.text);
    assert_eq!(
        stored(&backend, &message.id).unwrap().extras.quote,
        message.extras.quote,
        "kept with the message"
    );
}

#[test]
fn a_reply_to_a_message_not_in_the_chat_is_not_found_and_not_sent() {
    let backend = FakeBackend::demo_static();
    let before = messages(&backend, &example_chat()).len();
    let elsewhere = MessageId::try_from(lunfa_core::DEMO_ATTACHMENT_MESSAGE).unwrap();
    for quote in [MessageId::try_from("nope").unwrap(), elsewhere] {
        let event = run(&backend, reply("hola", &quote));
        assert_eq!(code(&event), Some(ErrorCode::NotFound), "{event:?}");
    }
    assert_eq!(messages(&backend, &example_chat()).len(), before);
}

#[test]
fn a_reply_still_follows_the_text_rules() {
    let backend = FakeBackend::demo_static();
    let any = find(&backend, |_| true);
    let event = run(&backend, reply("  ", &any.id));
    assert_eq!(code(&event), Some(ErrorCode::InvalidCommand), "{event:?}");
}

#[test]
fn our_reaction_is_set_replaced_and_removed() {
    let backend = FakeBackend::demo_static();
    let theirs = find(&backend, |m| !m.from_me);
    let others = theirs.extras.reactions.len();

    let event = run(&backend, react(&theirs.id, "👍", false));
    let Event::Reacted { message, .. } = event else {
        panic!("expected reacted, got {event:?}");
    };
    let mine: Vec<_> = message
        .extras
        .reactions
        .iter()
        .filter(|r| r.from_me)
        .collect();
    assert_eq!(mine.len(), 1);
    assert_eq!(mine[0].emoji, "👍");
    assert!(mine[0].sender_name.is_none());
    let updates = pushed(&backend);
    assert!(
        updates
            .iter()
            .any(|u| matches!(u, Update::MessageUpdated { message: m, .. } if m == &message)),
        "pushed for every view: {updates:?}"
    );

    // One per person: a new emoji replaces ours.
    let Event::Reacted { message, .. } = run(&backend, react(&theirs.id, "❤️", false)) else {
        panic!("not reacted");
    };
    let mine: Vec<_> = message
        .extras
        .reactions
        .iter()
        .filter(|r| r.from_me)
        .collect();
    assert_eq!(mine.len(), 1);
    assert_eq!(mine[0].emoji, "❤️");
    assert_eq!(message.extras.reactions.len(), others + 1);

    let Event::Reacted { message, .. } = run(&backend, react(&theirs.id, "❤️", true)) else {
        panic!("not removed");
    };
    assert!(message.extras.reactions.iter().all(|r| !r.from_me));
    assert_eq!(message.extras.reactions.len(), others);
    assert_eq!(stored(&backend, &theirs.id).unwrap(), message);
}

#[test]
fn an_emoji_must_be_short_and_without_spaces() {
    let backend = FakeBackend::demo_static();
    let any = find(&backend, |_| true);
    let long = "😂".repeat(REACTION_MAX_CHARS + 1);
    for emoji in ["", " ", "👍 👍", long.as_str()] {
        let event = run(&backend, react(&any.id, emoji, false));
        assert_eq!(code(&event), Some(ErrorCode::InvalidCommand), "{emoji:?}");
    }
    // Any one emoji fits, however many code points: skin tones and joiners included.
    let kiss = "👩🏽\u{200d}❤\u{fe0f}\u{200d}💋\u{200d}👨🏻";
    assert!(kiss.chars().count() >= 10, "{}", kiss.chars().count());
    for emoji in ["👍", "👩🏽\u{200d}💻", kiss] {
        let event = run(&backend, react(&any.id, emoji, false));
        assert!(matches!(event, Event::Reacted { .. }), "{emoji}: {event:?}");
    }
}

#[test]
fn a_reaction_to_an_unknown_message_is_not_found() {
    let backend = FakeBackend::demo_static();
    let event = run(
        &backend,
        react(&MessageId::try_from("nope").unwrap(), "👍", false),
    );
    assert_eq!(code(&event), Some(ErrorCode::NotFound), "{event:?}");
}

#[test]
fn deleting_ours_for_everyone_leaves_a_tombstone() {
    let backend = FakeBackend::demo_static();
    let mine = find(&backend, |m| m.from_me && recent(m));
    let _ = pushed(&backend);
    let event = run(&backend, delete(&mine.id, true));
    assert_eq!(
        event,
        Event::MessageDeleted {
            request_id: RequestId(5),
            account: account(),
            chat: example_chat(),
            message: mine.id.clone(),
            for_everyone: true,
        }
    );
    let tombstone = stored(&backend, &mine.id).expect("the row stays");
    assert!(tombstone.extras.deleted);
    assert!(tombstone.text.is_empty());
    assert!(tombstone.extras.reactions.is_empty() && tombstone.extras.quote.is_none());
    let updates = pushed(&backend);
    assert!(
        updates
            .iter()
            .any(|u| matches!(u, Update::MessageUpdated { message, .. } if message == &tombstone)),
        "{updates:?}"
    );

    // Once is enough.
    let again = run(&backend, delete(&mine.id, true));
    assert_eq!(code(&again), Some(ErrorCode::NotAllowed), "{again:?}");
    // And a deleted message takes no reactions.
    let reacted = run(&backend, react(&mine.id, "👍", false));
    assert_eq!(code(&reacted), Some(ErrorCode::NotAllowed), "{reacted:?}");
}

#[test]
fn only_our_recent_messages_can_be_deleted_for_everyone() {
    let backend = FakeBackend::demo_static();
    let theirs = find(&backend, |m| !m.from_me);
    let old = find(&backend, |m| m.from_me && !recent(m));
    for id in [&theirs.id, &old.id] {
        let event = run(&backend, delete(id, true));
        assert_eq!(code(&event), Some(ErrorCode::NotAllowed), "{event:?}");
        assert!(!stored(&backend, id).unwrap().extras.deleted);
    }
}

#[test]
fn deleting_for_us_removes_any_message() {
    let backend = FakeBackend::demo_static();
    let theirs = find(&backend, |m| !m.from_me);
    let old = find(&backend, |m| m.from_me && !recent(m));
    for id in [&theirs.id, &old.id] {
        let _ = pushed(&backend);
        let event = run(&backend, delete(id, false));
        assert!(
            matches!(&event, Event::MessageDeleted { message, for_everyone: false, .. } if message == id),
            "{event:?}"
        );
        assert!(stored(&backend, id).is_none(), "gone from this device");
        let updates = pushed(&backend);
        assert!(
            updates.iter().any(|u| matches!(
                u,
                Update::MessageRemoved { chat, message, .. } if chat == &example_chat() && message == id
            )),
            "{updates:?}"
        );
    }
}

#[test]
fn deleting_the_newest_message_updates_the_chat_row() {
    let backend = FakeBackend::demo_static();
    let all = messages(&backend, &example_chat());
    let newest = all.last().unwrap().clone();
    let before = all.get(all.len() - 2).unwrap().clone();
    let _ = pushed(&backend);
    assert!(matches!(
        run(&backend, delete(&newest.id, false)),
        Event::MessageDeleted { .. }
    ));
    let updates = pushed(&backend);
    let row = updates
        .iter()
        .find_map(|u| match u {
            Update::ChatUpdated { chat, .. } => Some(chat),
            _ => None,
        })
        .expect("the row follows");
    assert_eq!(row.last_activity_ms, before.sent_at_ms);
}

#[test]
fn the_example_commands_run_on_the_demo() {
    let backend = FakeBackend::demo_static();
    for kind in [
        lunfa_core::CommandKind::SendText,
        lunfa_core::CommandKind::React,
        lunfa_core::CommandKind::DeleteMessage,
        lunfa_core::CommandKind::SetTyping,
    ] {
        let info = kind.info();
        let event = run(&backend, kind.example(RequestId(9)));
        assert_eq!(event.kind(), info.reply, "{event:?}");
    }
}

#[test]
fn typing_in_an_unknown_chat_is_not_found() {
    let backend = FakeBackend::demo_static();
    let event = run(
        &backend,
        Command::SetTyping {
            request_id: RequestId(6),
            account: account(),
            chat: ChatId::try_from("chat-nobody").unwrap(),
            typing: true,
        },
    );
    assert_eq!(code(&event), Some(ErrorCode::NotFound), "{event:?}");
}
