//! Sending files (#35) through the core on the demo backend: the contract the UI builds on.

#![cfg(test)]

use std::path::Path;
use std::time::Duration;

use lunfa_core::{
    AccountId, AttachmentVariant, Backend, ChatId, Command, DEMO_ACCOUNT, DEMO_EXAMPLE_CHAT,
    DEMO_EXAMPLE_MESSAGE, DEMO_UPLOAD_FAILS_EVERY, ErrorCode, Event, FakeBackend, MessageId,
    MessageStatus, RequestId, SEND_FILE_MAX_BYTES, SEND_FILES_MAX, SendAllowList, Update, dispatch,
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

fn chat() -> ChatId {
    ChatId::try_from(DEMO_EXAMPLE_CHAT).unwrap()
}

fn run(rt: &tokio::runtime::Runtime, backend: &FakeBackend, command: Command) -> Event {
    rt.block_on(dispatch(
        backend,
        &SendAllowList::default(),
        command,
        &mut |_| {},
    ))
}

fn send(files: &[&Path], text: &str, quote: Option<MessageId>) -> Command {
    Command::SendFiles {
        request_id: RequestId(7),
        account: account(),
        chat: chat(),
        files: files.iter().map(|p| p.display().to_string()).collect(),
        text: text.to_owned(),
        quote,
        view_once: false,
        voice: false,
        duration_ms: None,
    }
}

fn file(dir: &tempfile::TempDir, name: &str, bytes: &[u8]) -> std::path::PathBuf {
    let path = dir.path().join(name);
    std::fs::write(&path, bytes).unwrap();
    path
}

fn error(event: &Event) -> (ErrorCode, String) {
    match event {
        Event::Error { code, message, .. } => (*code, message.clone()),
        other => panic!("expected an error, got {other:?}"),
    }
}

/// Status changes pushed for `id` over the next few seconds.
fn statuses(
    rt: &tokio::runtime::Runtime,
    backend: &FakeBackend,
    id: &MessageId,
) -> Vec<MessageStatus> {
    let mut seen = Vec::new();
    while let Ok(update) = rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(3), backend.next_update()).await
    }) {
        if let Update::MessageUpdated { message, .. } = update
            && &message.id == id
            && let Some(status) = message.status
        {
            seen.push(status);
        }
    }
    seen
}

#[test]
fn a_sent_picture_shows_as_sending_then_sent_and_loads_back() {
    let rt = rt();
    let backend = FakeBackend::demo_static();
    let dir = tempfile::tempdir().unwrap();
    let photo = file(&dir, "asado.JPG", b"not really a jpeg");
    let notes = file(&dir, "notes.txt", b"bring charcoal");
    let event = run(
        &rt,
        &backend,
        send(
            &[&photo, &notes],
            "  look  ",
            Some(MessageId::try_from(DEMO_EXAMPLE_MESSAGE).unwrap()),
        ),
    );
    let Event::MessageSent { message, .. } = event else {
        panic!("expected message_sent, got {event:?}");
    };
    assert_eq!(message.status, Some(MessageStatus::Sending));
    assert_eq!(message.text, "  look  ", "a real caption is kept as typed");
    assert!(
        message.extras.quote.is_some(),
        "a reply with files keeps its quote"
    );
    let [picture, text] = message.attachments.as_slice() else {
        panic!("two attachments");
    };
    assert_eq!(picture.content_type, "image/jpeg");
    assert_eq!(
        picture.file_name, None,
        "pictures carry no file name, as Signal"
    );
    assert_eq!(text.content_type, "text/plain");
    assert_eq!(text.file_name.as_deref(), Some("notes.txt"));
    assert_eq!(text.size_bytes, 14);

    assert_eq!(statuses(&rt, &backend, &message.id), [MessageStatus::Sent]);

    for (attachment, variant, base64) in [
        (
            picture,
            AttachmentVariant::Thumbnail,
            "bm90IHJlYWxseSBhIGpwZWc=",
        ),
        (text, AttachmentVariant::Full, "YnJpbmcgY2hhcmNvYWw="),
    ] {
        let event = run(
            &rt,
            &backend,
            Command::LoadAttachment {
                request_id: RequestId(8),
                account: account(),
                chat: chat(),
                message: message.id.clone(),
                attachment: attachment.id.clone(),
                variant,
            },
        );
        let Event::AttachmentData { data, .. } = event else {
            panic!("expected attachment_data, got {event:?}");
        };
        assert_eq!(data, base64, "the bytes we sent, in base64");
    }
}

#[test]
fn a_caption_of_spaces_is_no_caption() {
    let rt = rt();
    let backend = FakeBackend::demo_static();
    let dir = tempfile::tempdir().unwrap();
    let photo = file(&dir, "a.png", b"png");
    let Event::MessageSent { message, .. } = run(&rt, &backend, send(&[&photo], " \n ", None))
    else {
        panic!("sent");
    };
    assert_eq!(message.text, "");
}

#[test]
fn every_fifth_demo_upload_fails() {
    let rt = rt();
    let backend = FakeBackend::demo_static();
    let dir = tempfile::tempdir().unwrap();
    let photo = file(&dir, "a.png", b"png");
    let mut last = Vec::new();
    for _ in 0..DEMO_UPLOAD_FAILS_EVERY {
        let Event::MessageSent { message, .. } = run(&rt, &backend, send(&[&photo], "", None))
        else {
            panic!("sent");
        };
        last = statuses(&rt, &backend, &message.id);
    }
    assert_eq!(last, [MessageStatus::Failed]);
}

#[test]
fn bad_file_lists_are_refused_without_naming_the_file() {
    let rt = rt();
    let backend = FakeBackend::demo_static();
    let dir = tempfile::tempdir().unwrap();
    let ok = file(&dir, "ok.png", b"png");
    let secret = dir.path().join("diagnosis-letter.pdf");

    let (code, _) = error(&run(&rt, &backend, send(&[], "hi", None)));
    assert_eq!(code, ErrorCode::InvalidCommand, "no files");

    let many = vec![ok.as_path(); SEND_FILES_MAX + 1];
    let (code, _) = error(&run(&rt, &backend, send(&many, "", None)));
    assert_eq!(code, ErrorCode::InvalidCommand, "too many files");

    let (code, _) = error(&run(&rt, &backend, send(&[Path::new("ok.png")], "", None)));
    assert_eq!(code, ErrorCode::InvalidCommand, "relative path");

    let (code, message) = error(&run(&rt, &backend, send(&[&ok, &secret], "", None)));
    assert_eq!(code, ErrorCode::NotFound, "missing file");
    assert!(message.contains("file 2"), "{message}");
    assert!(!message.contains("diagnosis"), "{message}");

    let (code, _) = error(&run(&rt, &backend, send(&[dir.path()], "", None)));
    assert_eq!(code, ErrorCode::InvalidCommand, "a folder");

    // A sparse file: big on paper, nothing written, so the test stays cheap.
    let big = dir.path().join("big.mov");
    std::fs::File::create(&big)
        .unwrap()
        .set_len(SEND_FILE_MAX_BYTES + 1)
        .unwrap();
    let (code, message) = error(&run(&rt, &backend, send(&[&big], "", None)));
    assert_eq!(code, ErrorCode::TooLarge);
    assert!(!message.contains("big.mov"), "{message}");

    let pushed = rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(3), backend.next_update()).await
    });
    assert!(pushed.is_err(), "nothing was sent: {pushed:?}");
}
