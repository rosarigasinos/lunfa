//! Setting a chat's disappearing-message timer (#38) through the core on the demo
//! backend: the contract the UI builds on.

#![cfg(test)]

use lunfa_core::{
    Backend, CHAT_TIMER_MAX_S, Command, DEMO_ACCOUNT, DEMO_EXAMPLE_CHAT, DEMO_REQUEST_CHAT,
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

fn set(backend: &FakeBackend, chat: &str, seconds: Option<u32>) -> Event {
    run(
        backend,
        json!({"type": "set_chat_timer", "request_id": 1, "account": DEMO_ACCOUNT, "chat": chat, "seconds": seconds}),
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

fn code(event: &Event) -> Option<ErrorCode> {
    match event {
        Event::Error { code, .. } => Some(*code),
        _ => None,
    }
}

#[test]
fn a_timer_is_set_told_in_the_chat_and_given_to_new_messages() {
    let backend = FakeBackend::demo_static();
    let week = 7 * 24 * 3600;
    let event = set(&backend, DEMO_EXAMPLE_CHAT, Some(week));
    assert!(
        matches!(event, Event::ChatTimerSet { seconds: Some(s), .. } if s == week),
        "{event:?}"
    );
    let updates = pushed(&backend);
    let notice = updates.iter().find_map(|u| match u {
        Update::MessageAdded { message, .. } => Some(message.clone()),
        _ => None,
    });
    let notice = notice.expect("a notice in the timeline");
    assert_eq!(notice.extras.kind, MessageKind::TimerChange);
    assert_eq!(notice.extras.expire_timer_s, Some(week));
    assert!(notice.from_me);
    assert_eq!(notice.text, "You set disappearing messages to 1 week");
    assert!(updates.iter().any(|u| matches!(
        u,
        Update::ChatUpdated { chat, .. } if chat.id.as_str() == DEMO_EXAMPLE_CHAT && chat.expire_timer_s == Some(week)
    )));

    let Event::MessageSent { message, .. } = run(
        &backend,
        json!({"type": "send_text", "request_id": 2, "account": DEMO_ACCOUNT, "chat": DEMO_EXAMPLE_CHAT, "text": "hola"}),
    ) else {
        panic!("not sent");
    };
    assert_eq!(message.extras.expire_timer_s, Some(week));
    assert!(message.extras.expires_at_ms.is_some());

    assert!(matches!(
        set(&backend, DEMO_EXAMPLE_CHAT, None),
        Event::ChatTimerSet { seconds: None, .. }
    ));
}

#[test]
fn bad_timers_and_closed_chats_are_refused() {
    let backend = FakeBackend::demo_static();
    for seconds in [0, CHAT_TIMER_MAX_S + 1] {
        assert_eq!(
            code(&set(&backend, DEMO_EXAMPLE_CHAT, Some(seconds))),
            Some(ErrorCode::InvalidCommand)
        );
    }
    assert_eq!(
        code(&set(&backend, DEMO_REQUEST_CHAT, Some(60))),
        Some(ErrorCode::NotAllowed)
    );
}

#[test]
fn a_groups_timer_is_set_too() {
    let backend = FakeBackend::demo_static();
    let answer = set(&backend, "group-asado", Some(3600));
    assert!(
        matches!(
            answer,
            Event::ChatTimerSet {
                seconds: Some(3600),
                ..
            }
        ),
        "{answer:?}"
    );
}
