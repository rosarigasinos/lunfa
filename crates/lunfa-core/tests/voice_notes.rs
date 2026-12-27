//! Voice notes through the running core on the demo backend: a file to record
//! into, sending it as a voice note (and its deletion), throwing it away, and the lock.

#![cfg(test)]

use lunfa_core::{
    AccountId, Command, Core, DEMO_ACCOUNT, DEMO_EXAMPLE_CHAT, ErrorCode, Event, FakeBackend,
    RequestId, StartupState,
};

type Events = tokio::sync::mpsc::Receiver<Event>;

fn start() -> (Core, Events) {
    let (core, mut events) = Core::spawn(FakeBackend::demo_static).unwrap();
    loop {
        if let Event::StartupState {
            state: StartupState::Ready,
            ..
        } = events.blocking_recv().expect("the core stopped")
        {
            return (core, events);
        }
    }
}

fn ask(core: &Core, events: &mut Events, command: Command) -> Event {
    let id = command.request_id();
    core.sender().submit_blocking(command).unwrap();
    loop {
        let event = events.blocking_recv().expect("the core stopped");
        if event.request_id() == Some(id) {
            return event;
        }
    }
}

fn account() -> AccountId {
    AccountId::try_from(DEMO_ACCOUNT).unwrap()
}

fn new_path(core: &Core, events: &mut Events, id: u64, extension: &str) -> Event {
    ask(
        core,
        events,
        Command::VoiceNotePath {
            request_id: RequestId(id),
            account: account(),
            extension: extension.to_owned(),
        },
    )
}

fn path_of(event: &Event) -> std::path::PathBuf {
    match event {
        Event::VoiceNotePath { path, .. } => path.into(),
        other => panic!("expected voice_note_path, got {other:?}"),
    }
}

fn code(event: &Event) -> Option<ErrorCode> {
    match event {
        Event::Error { code, .. } => Some(*code),
        _ => None,
    }
}

fn send_voice(id: u64, path: &std::path::Path, text: &str, duration_ms: Option<u64>) -> Command {
    Command::SendFiles {
        request_id: RequestId(id),
        account: account(),
        chat: lunfa_core::ChatId::try_from(DEMO_EXAMPLE_CHAT).unwrap(),
        files: vec![path.display().to_string()],
        text: text.to_owned(),
        quote: None,
        view_once: false,
        voice: true,
        duration_ms,
    }
}

/// The start of an MP4 file: enough for the core's check.
fn m4a() -> Vec<u8> {
    let mut bytes = vec![0, 0, 0, 0x18];
    bytes.extend_from_slice(b"ftypM4A \0\0\0\0M4A mp42isom");
    bytes
}

#[test]
fn a_recording_is_sent_as_a_voice_note_and_then_deleted() {
    let (core, mut events) = start();
    let path = path_of(&new_path(&core, &mut events, 1, "m4a"));
    assert!(path.is_absolute() && path.extension().is_some_and(|e| e == "m4a"));
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 0, "an empty file");
    std::fs::write(&path, m4a()).unwrap();

    let sent = ask(&core, &mut events, send_voice(2, &path, "", Some(4_200)));
    let Event::MessageSent { message, .. } = sent else {
        panic!("expected message_sent, got {sent:?}");
    };
    let [attachment] = message.attachments.as_slice() else {
        panic!("one attachment: {:?}", message.attachments);
    };
    assert!(attachment.voice_note);
    assert_eq!(attachment.content_type, "audio/aac");
    assert_eq!(
        attachment.file_name, None,
        "as Signal: no name on a voice note"
    );
    assert!(!path.exists(), "the recording goes once it is sent");
    drop(core);
}

#[test]
fn a_refused_voice_note_keeps_its_recording_until_discarded() {
    let (core, mut events) = start();
    let path = path_of(&new_path(&core, &mut events, 1, "ogg"));
    // Not Opus in Ogg.
    std::fs::write(&path, m4a()).unwrap();
    let refused = ask(&core, &mut events, send_voice(2, &path, "", None));
    assert_eq!(code(&refused), Some(ErrorCode::InvalidCommand));
    for (id, text, duration) in [(3, "hola", None), (4, "", Some(0))] {
        let refused = ask(&core, &mut events, send_voice(id, &path, text, duration));
        assert_eq!(code(&refused), Some(ErrorCode::InvalidCommand), "{text:?}");
    }
    assert!(path.exists(), "kept, to try again");

    let discard = |id, path: &std::path::Path| Command::DiscardVoiceNote {
        request_id: RequestId(id),
        path: path.display().to_string(),
    };
    let gone = ask(&core, &mut events, discard(5, &path));
    assert!(matches!(gone, Event::VoiceNoteDiscarded { .. }), "{gone:?}");
    assert!(!path.exists());
    // Once more is fine; a file of someone else's is not ours to delete.
    let again = ask(&core, &mut events, discard(6, &path));
    assert!(
        matches!(again, Event::VoiceNoteDiscarded { .. }),
        "{again:?}"
    );
    let dir = tempfile::tempdir().unwrap();
    let other = dir
        .path()
        .join("voice-0123456789abcdef0123456789abcdef.m4a");
    std::fs::write(&other, b"x").unwrap();
    let refused = ask(&core, &mut events, discard(7, &other));
    assert_eq!(code(&refused), Some(ErrorCode::InvalidCommand));
    assert!(other.exists());
}

#[test]
fn only_m4a_and_ogg_and_never_while_locked() {
    let (core, mut events) = start();
    let refused = new_path(&core, &mut events, 1, "mp3");
    assert_eq!(code(&refused), Some(ErrorCode::InvalidCommand));
    let enable = Command::EnableAppLock {
        request_id: RequestId(2),
        passphrase: lunfa_core::passphrase::Passphrase::new("correct horse".to_owned()),
        remove_old_key_copies: false,
    };
    let _ = ask(&core, &mut events, enable);
    let lock = Command::LockApp {
        request_id: RequestId(3),
    };
    let _ = ask(&core, &mut events, lock);
    let refused = new_path(&core, &mut events, 4, "m4a");
    assert_eq!(code(&refused), Some(ErrorCode::NotAllowed));
}

#[test]
fn a_voice_note_is_one_audio_file() {
    let (core, mut events) = start();
    let dir = tempfile::tempdir().unwrap();
    let photo = dir.path().join("asado.jpg");
    std::fs::write(&photo, b"jpeg").unwrap();
    let refused = ask(&core, &mut events, send_voice(1, &photo, "", None));
    assert_eq!(code(&refused), Some(ErrorCode::InvalidCommand));
    // A duration without voice.
    let mut not_voice = send_voice(2, &photo, "", Some(1_000));
    if let Command::SendFiles { voice, .. } = &mut not_voice {
        *voice = false;
    }
    let refused = ask(&core, &mut events, not_voice);
    assert_eq!(code(&refused), Some(ErrorCode::InvalidCommand));
    // A file of the person's own may go as a voice note; it is not deleted.
    let note = dir.path().join("note.m4a");
    std::fs::write(&note, m4a()).unwrap();
    let sent = ask(&core, &mut events, send_voice(3, &note, "", None));
    assert!(matches!(sent, Event::MessageSent { .. }), "{sent:?}");
    assert!(note.exists());
}
