//! View-once media (#38) through the core on the demo backend: the contract the UI
//! builds on. Opened once, then gone; ours can't be opened at all.

#![cfg(test)]

use std::time::Duration;

use lunfa_core::{
    AccountId, AttachmentVariant, Backend, ChatId, Command, DEMO_ACCOUNT, DEMO_ATTACHMENT_CHAT,
    DEMO_ATTACHMENT_MESSAGE, DEMO_EXAMPLE_CHAT, DEMO_VIEW_ONCE_MESSAGE, ErrorCode, Event,
    FakeBackend, MessageId, RequestId, SendAllowList, Update, dispatch,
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

fn sofia() -> ChatId {
    ChatId::try_from(DEMO_ATTACHMENT_CHAT).unwrap()
}

fn run(rt: &tokio::runtime::Runtime, backend: &FakeBackend, command: Command) -> Event {
    rt.block_on(dispatch(
        backend,
        &SendAllowList::default(),
        command,
        &mut |_| {},
    ))
}

fn open(message: &str) -> Command {
    Command::OpenViewOnce {
        request_id: RequestId(3),
        account: account(),
        chat: sofia(),
        message: MessageId::try_from(message).unwrap(),
    }
}

fn code(event: &Event) -> ErrorCode {
    match event {
        Event::Error { code, .. } => *code,
        other => panic!("expected an error, got {other:?}"),
    }
}

#[test]
fn view_once_media_opens_once_then_is_gone() {
    let rt = rt();
    let backend = FakeBackend::demo_static();
    let messages = rt
        .block_on(backend.messages(&account(), &sofia(), None, 50))
        .unwrap()
        .messages;
    let unopened = messages
        .iter()
        .find(|m| m.id.as_str() == DEMO_VIEW_ONCE_MESSAGE)
        .unwrap();
    assert!(unopened.extras.view_once && !unopened.extras.viewed);
    let [photo] = unopened.attachments.as_slice() else {
        panic!("its one photo is listed, for its kind and size");
    };
    // Loading it the usual way is refused, thumbnail and all.
    let event = run(
        &rt,
        &backend,
        Command::LoadAttachment {
            request_id: RequestId(2),
            account: account(),
            chat: sofia(),
            message: unopened.id.clone(),
            attachment: photo.id.clone(),
            variant: AttachmentVariant::Thumbnail,
        },
    );
    assert_eq!(code(&event), ErrorCode::NotAllowed);

    let event = run(&rt, &backend, open(DEMO_VIEW_ONCE_MESSAGE));
    let Event::ViewOnceOpened {
        content_type, data, ..
    } = event
    else {
        panic!("expected view_once_opened, got {event:?}");
    };
    assert!(content_type.starts_with("image/") && !data.is_empty());
    let message = rt.block_on(async {
        loop {
            let update = tokio::time::timeout(Duration::from_secs(1), backend.next_update())
                .await
                .expect("message_updated is pushed");
            if let Update::MessageUpdated { message, .. } = update {
                break message;
            }
        }
    });
    assert!(message.extras.view_once && message.extras.viewed);
    assert!(message.attachments.is_empty(), "nothing left to open");

    assert_eq!(
        code(&run(&rt, &backend, open(DEMO_VIEW_ONCE_MESSAGE))),
        ErrorCode::NotFound,
        "a second open finds nothing"
    );
    assert_eq!(
        code(&run(&rt, &backend, open(DEMO_ATTACHMENT_MESSAGE))),
        ErrorCode::NotAllowed,
        "a normal photo is not view-once"
    );
}

#[test]
fn we_send_view_once_media_we_cannot_open() {
    let rt = rt();
    let backend = FakeBackend::demo_static();
    let dir = tempfile::tempdir().unwrap();
    let photo = dir.path().join("plaza.png");
    std::fs::write(&photo, b"not really a png").unwrap();
    let ana = ChatId::try_from(DEMO_EXAMPLE_CHAT).unwrap();
    let send = |files: Vec<String>, text: &str| Command::SendFiles {
        request_id: RequestId(4),
        account: account(),
        chat: ana.clone(),
        files,
        text: text.to_owned(),
        quote: None,
        view_once: true,
        voice: false,
        duration_ms: None,
    };
    let photo = photo.display().to_string();
    let event = run(&rt, &backend, send(vec![photo.clone()], ""));
    let Event::MessageSent { message, .. } = event else {
        panic!("expected message_sent, got {event:?}");
    };
    assert!(message.extras.view_once && message.extras.viewed);
    assert!(message.attachments.is_empty());
    let opened = run(
        &rt,
        &backend,
        Command::OpenViewOnce {
            request_id: RequestId(5),
            account: account(),
            chat: ana.clone(),
            message: message.id.clone(),
        },
    );
    assert_eq!(code(&opened), ErrorCode::NotFound, "ours can't be opened");
    // Our copy is gone once sent, so it can't go again to anyone it missed.
    let retry = run(
        &rt,
        &backend,
        Command::RetrySend {
            request_id: RequestId(6),
            account: account(),
            chat: ana.clone(),
            message: message.id.clone(),
        },
    );
    assert!(
        matches!(&retry, Event::Error { code: ErrorCode::NotAllowed, message, .. }
            if message.contains("view-once")),
        "{retry:?}"
    );

    // Only one photo or video, with no caption.
    let notes = dir.path().join("notes.txt").display().to_string();
    for (files, text) in [
        (vec![photo.clone(), photo.clone()], ""),
        (vec![photo.clone()], "look"),
        (vec![notes], ""),
    ] {
        let event = run(&rt, &backend, send(files, text));
        assert_eq!(code(&event), ErrorCode::InvalidCommand);
    }
}
