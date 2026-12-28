//! The send allow-list (the testing guard in `AGENTS.md`): a backend that talks to a
//! Signal server only ever sees sends to chats on the list.

#![cfg(test)]

use std::cell::RefCell;
use std::rc::Rc;

use lunfa_core::{
    AccountId, AccountSummary, Backend, BackendError, ChatId, ChatSummary, Command, Core,
    ErrorCode, Event, FakeBackend, Message, MessageId, MessagePage, MessageStatus, RequestId,
    SendAllowList, Server, dispatch,
};

/// Pretends to talk to staging and records every send it is asked for.
#[derive(Debug, Default)]
struct Recorder {
    sends: Rc<RefCell<Vec<ChatId>>>,
}

impl Backend for Recorder {
    fn name(&self) -> &'static str {
        "recorder"
    }

    fn server(&self) -> Option<Server> {
        Some(Server::Staging)
    }

    async fn accounts(&self) -> Result<Vec<AccountSummary>, BackendError> {
        Ok(vec![AccountSummary {
            id: account(),
            name: None,
            problem: None,
        }])
    }

    async fn link_device(
        &self,
        _device_name: &str,
        _history: bool,
        _on_url: &mut dyn FnMut(String),
    ) -> Result<AccountSummary, BackendError> {
        Err(BackendError::unsupported("not here"))
    }

    async fn chats(&self, _account: &AccountId) -> Result<Vec<ChatSummary>, BackendError> {
        Ok(Vec::new())
    }

    async fn messages(
        &self,
        _account: &AccountId,
        _chat: &ChatId,
        _before: Option<&MessageId>,
        _limit: u32,
    ) -> Result<MessagePage, BackendError> {
        Err(BackendError::unsupported("not here"))
    }

    async fn send_text(
        &self,
        _account: &AccountId,
        chat: &ChatId,
        text: &str,
    ) -> Result<Message, BackendError> {
        self.sends.borrow_mut().push(chat.clone());
        Ok(Message {
            id: MessageId::try_from("m1").unwrap(),
            chat: chat.clone(),
            from_me: true,
            sender_name: None,
            text: text.to_owned(),
            sent_at_ms: 1,
            status: Some(MessageStatus::Sent),
            attachments: Vec::new(),
            extras: lunfa_core::MessageExtras::default(),
        })
    }

    async fn mark_read(
        &self,
        _account: &AccountId,
        _chat: &ChatId,
        _up_to: &MessageId,
    ) -> Result<(), BackendError> {
        Err(BackendError::unsupported("not here"))
    }
}

fn account() -> AccountId {
    AccountId::try_from("acc-1").unwrap()
}

fn chat(id: &str) -> ChatId {
    ChatId::try_from(id).unwrap()
}

fn send(request_id: u64, to: &str) -> Command {
    Command::SendText {
        request_id: RequestId(request_id),
        account: account(),
        chat: chat(to),
        text: "hola".into(),
        quote: None,
        mentions: Vec::new(),
    }
}

fn run(backend: &Recorder, allow: &SendAllowList, command: Command) -> Event {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(dispatch(backend, allow, command, &mut |_| {}))
}

#[test]
fn an_empty_list_refuses_even_note_to_self_and_the_backend_never_sees_it() {
    let backend = Recorder::default();
    let event = run(&backend, &SendAllowList::default(), send(1, "note-to-self"));
    let Event::Error {
        request_id, code, ..
    } = event
    else {
        panic!("expected a refusal, got {event:?}");
    };
    assert_eq!(request_id, Some(RequestId(1)));
    assert_eq!(code, ErrorCode::NotAllowed);
    assert!(backend.sends.borrow().is_empty());
}

#[test]
fn only_listed_chats_reach_the_backend() {
    let backend = Recorder::default();
    let allow = SendAllowList::parse("note-to-self").unwrap();

    let ok = run(&backend, &allow, send(1, "note-to-self"));
    assert!(matches!(ok, Event::MessageSent { .. }), "{ok:?}");

    let refused = run(&backend, &allow, send(2, "aci:someone-else"));
    assert!(
        matches!(
            refused,
            Event::Error {
                code: ErrorCode::NotAllowed,
                ..
            }
        ),
        "{refused:?}"
    );
    assert_eq!(*backend.sends.borrow(), vec![chat("note-to-self")]);
}

#[test]
fn edits_go_through_the_list_too() {
    let backend = Recorder::default();
    let edit = |request_id, to: &str| Command::EditText {
        request_id: RequestId(request_id),
        account: account(),
        chat: chat(to),
        message: MessageId::try_from("m1").unwrap(),
        text: "hola de nuevo".into(),
        mentions: Vec::new(),
    };
    let allow = SendAllowList::parse("note-to-self").unwrap();
    let refused = run(&backend, &allow, edit(1, "aci:someone-else"));
    assert!(
        matches!(
            refused,
            Event::Error {
                code: ErrorCode::NotAllowed,
                ..
            }
        ),
        "{refused:?}"
    );
    // A listed chat reaches the backend, whose default can't edit yet.
    let reached = run(&backend, &allow, edit(2, "note-to-self"));
    assert!(
        matches!(
            reached,
            Event::Error {
                code: ErrorCode::Unsupported,
                ..
            }
        ),
        "{reached:?}"
    );
}

fn error_code(event: &Event) -> Option<ErrorCode> {
    match event {
        Event::Error { code, .. } => Some(*code),
        _ => None,
    }
}

#[test]
fn files_replies_reactions_and_deletes_for_everyone_go_through_the_list() {
    let backend = Recorder::default();
    let allow = SendAllowList::parse("note-to-self").unwrap();
    let message = MessageId::try_from("m1").unwrap();
    let dir = tempfile::tempdir().unwrap();
    let photo = dir.path().join("photo.png");
    std::fs::write(&photo, b"png").unwrap();
    let commands = |to: &str| {
        [
            Command::SendFiles {
                request_id: RequestId(5),
                account: account(),
                chat: chat(to),
                files: vec![photo.display().to_string()],
                text: String::new(),
                quote: None,
                view_once: false,
                voice: false,
                duration_ms: None,
            },
            Command::SendText {
                request_id: RequestId(1),
                account: account(),
                chat: chat(to),
                text: "hola".into(),
                quote: Some(message.clone()),
                mentions: Vec::new(),
            },
            Command::React {
                request_id: RequestId(2),
                account: account(),
                chat: chat(to),
                message: message.clone(),
                emoji: "👍".into(),
                remove: false,
            },
            Command::React {
                request_id: RequestId(3),
                account: account(),
                chat: chat(to),
                message: message.clone(),
                emoji: "👍".into(),
                remove: true,
            },
            Command::DeleteMessage {
                request_id: RequestId(4),
                account: account(),
                chat: chat(to),
                message: message.clone(),
                for_everyone: true,
            },
        ]
    };
    for command in commands("aci:someone-else") {
        let event = run(&backend, &allow, command);
        assert_eq!(error_code(&event), Some(ErrorCode::NotAllowed), "{event:?}");
    }
    // A listed chat reaches the backend, whose defaults can't do these yet.
    for command in commands("note-to-self") {
        let event = run(&backend, &allow, command);
        assert_eq!(
            error_code(&event),
            Some(ErrorCode::Unsupported),
            "{event:?}"
        );
    }
    assert!(
        backend.sends.borrow().is_empty(),
        "a reply is not a plain send"
    );
}

#[test]
fn deleting_only_for_us_sends_nothing_to_the_chat_so_the_list_does_not_apply() {
    let backend = Recorder::default();
    let event = run(
        &backend,
        &SendAllowList::default(),
        Command::DeleteMessage {
            request_id: RequestId(1),
            account: account(),
            chat: chat("aci:someone-else"),
            message: MessageId::try_from("m1").unwrap(),
            for_everyone: false,
        },
    );
    assert_eq!(
        error_code(&event),
        Some(ErrorCode::Unsupported),
        "{event:?}"
    );
}

#[test]
fn typing_to_a_chat_off_the_list_is_dropped_quietly() {
    let backend = Recorder::default();
    let event = run(
        &backend,
        &SendAllowList::default(),
        Command::SetTyping {
            request_id: RequestId(1),
            account: account(),
            chat: chat("aci:someone-else"),
            typing: true,
        },
    );
    assert!(
        matches!(event, Event::TypingSent { .. }),
        "no error on every key press: {event:?}"
    );
}

#[test]
fn the_refusal_names_the_chat_but_never_the_text() {
    let backend = Recorder::default();
    let command = Command::SendText {
        request_id: RequestId(1),
        account: account(),
        chat: chat("aci:x"),
        text: "marker-0d5c".into(),
        quote: None,
        mentions: Vec::new(),
    };
    let Event::Error { message, .. } = run(&backend, &SendAllowList::default(), command) else {
        panic!("expected a refusal");
    };
    assert!(message.contains("aci:x"), "{message}");
    assert!(!message.contains("marker-0d5c"), "{message}");
}

#[test]
fn backends_with_no_server_are_not_guarded() {
    // The demo has nobody to protect; the UI team sends on it all day.
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let demo = FakeBackend::demo_static();
    let command = Command::SendText {
        request_id: RequestId(1),
        account: AccountId::try_from(lunfa_core::DEMO_ACCOUNT).unwrap(),
        chat: chat(lunfa_core::DEMO_EXAMPLE_CHAT),
        text: "hola".into(),
        quote: None,
        mentions: Vec::new(),
    };
    let event = rt.block_on(dispatch(
        &demo,
        &SendAllowList::default(),
        command,
        &mut |_| {},
    ));
    assert!(matches!(event, Event::MessageSent { .. }), "{event:?}");
}

#[test]
fn the_core_thread_applies_its_list() {
    let allow = SendAllowList::parse("note-to-self").unwrap();
    let (core, mut events) = Core::spawn_with(allow, Recorder::default).unwrap();
    wait_until_ready(&mut events);
    let sender = core.sender();
    sender.submit_blocking(send(1, "note-to-self")).unwrap();
    sender.submit_blocking(send(2, "aci:other")).unwrap();
    // A refused text is answered as it's asked for, maybe before the send ahead of it.
    let mut answers = [events.blocking_recv(), events.blocking_recv()];
    answers.sort_by_key(|e| e.as_ref().and_then(Event::request_id));
    assert!(matches!(answers[0], Some(Event::MessageSent { .. })));
    assert!(matches!(
        answers[1],
        Some(Event::Error {
            code: ErrorCode::NotAllowed,
            ..
        })
    ));
    core.shutdown().unwrap();
}

#[test]
fn core_spawn_starts_with_an_empty_list() {
    let (core, mut events) = Core::spawn(Recorder::default).unwrap();
    wait_until_ready(&mut events);
    core.sender()
        .submit_blocking(send(1, "note-to-self"))
        .unwrap();
    assert!(matches!(
        events.blocking_recv(),
        Some(Event::Error {
            code: ErrorCode::NotAllowed,
            ..
        })
    ));
    core.shutdown().unwrap();
}

/// Reads the startup events up to `ready`, so the answers come next.
fn wait_until_ready(events: &mut tokio::sync::mpsc::Receiver<Event>) {
    while !matches!(
        events.blocking_recv(),
        Some(Event::StartupState {
            state: lunfa_core::StartupState::Ready,
            ..
        }) | None
    ) {}
}
