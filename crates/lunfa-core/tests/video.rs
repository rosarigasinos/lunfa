//! Videos through the running core (#237): `open_video` serves the decrypted video on a
//! loopback URL, from memory, `close_video` and the app lock take it away, and anything
//! that isn't a video is refused.

#![cfg(test)]

use std::io::{Read as _, Write as _};
use std::net::TcpStream;
use std::time::Duration;

use lunfa_core::{
    AccountId, AttachmentId, ChatId, Command, Core, DEMO_ACCOUNT, DEMO_ATTACHMENT,
    DEMO_ATTACHMENT_CHAT, DEMO_ATTACHMENT_MESSAGE, DEMO_VIDEO_ATTACHMENT, DEMO_VIDEO_MESSAGE,
    ErrorCode, Event, FakeBackend, MessageId, RequestId, StartupState,
};
use tokio::sync::mpsc;

fn open(id: u64, message: &str, attachment: &str) -> Command {
    Command::OpenVideo {
        request_id: RequestId(id),
        account: AccountId::try_from(DEMO_ACCOUNT).unwrap(),
        chat: ChatId::try_from(DEMO_ATTACHMENT_CHAT).unwrap(),
        message: MessageId::try_from(message).unwrap(),
        attachment: AttachmentId::try_from(attachment).unwrap(),
    }
}

fn open_demo(id: u64) -> Command {
    open(id, DEMO_VIDEO_MESSAGE, DEMO_VIDEO_ATTACHMENT)
}

/// The answer to `request_id`, skipping pushes.
fn answer(events: &mut mpsc::Receiver<Event>, request_id: u64) -> Event {
    loop {
        let event = events.blocking_recv().unwrap();
        if event.request_id() == Some(RequestId(request_id)) {
            return event;
        }
    }
}

fn ask(core: &Core, events: &mut mpsc::Receiver<Event>, command: Command) -> Event {
    let id = command.request_id().0;
    core.sender().submit_blocking(command).unwrap();
    answer(events, id)
}

fn code(event: &Event) -> Option<ErrorCode> {
    match event {
        Event::Error { code, .. } => Some(*code),
        _ => None,
    }
}

/// A demo core past startup.
fn demo() -> (Core, mpsc::Receiver<Event>) {
    let (core, mut events) = Core::spawn(FakeBackend::demo).unwrap();
    loop {
        if let Event::StartupState {
            state: StartupState::Ready,
            ..
        } = events.blocking_recv().unwrap()
        {
            return (core, events);
        }
    }
}

/// Fetches `url` with an optional `Range` header: the status line and the body.
fn get(url: &str, range: Option<&str>) -> (String, Vec<u8>) {
    let rest = url.strip_prefix("http://").unwrap();
    let (host, path) = rest.split_once('/').unwrap();
    let mut stream = TcpStream::connect(host).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let range = range.map_or_else(String::new, |r| format!("Range: bytes={r}\r\n"));
    write!(
        stream,
        "GET /{path} HTTP/1.1\r\nHost: {host}\r\n{range}\r\n"
    )
    .unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).unwrap();
    let split = response.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let (head, body) = response.split_at(split);
    let status = String::from_utf8_lossy(head)
        .lines()
        .next()
        .unwrap()
        .to_owned();
    (status, body.get(4..).unwrap().to_vec())
}

#[test]
fn a_video_is_served_on_loopback_until_it_is_closed() {
    let (core, mut events) = demo();
    let Event::VideoReady {
        url,
        content_type,
        size_bytes,
        attachment,
        streaming,
        ..
    } = ask(&core, &mut events, open_demo(1))
    else {
        panic!("no video");
    };
    assert_eq!(attachment.as_str(), DEMO_VIDEO_ATTACHMENT);
    // The demo's video plays while it arrives (#238); the whole of it still comes, and
    // its progress is pushed until it is all in.
    assert!(streaming);
    let last = loop {
        match events.blocking_recv().unwrap() {
            Event::VideoProgress {
                url: of,
                have_bytes,
                size_bytes: of_size,
            } if of == url => {
                assert_eq!(of_size, size_bytes);
                if have_bytes == size_bytes {
                    break have_bytes;
                }
            }
            _ => {}
        }
    };
    assert_eq!(last, size_bytes);
    assert_eq!(content_type, "video/mp4");
    assert!(url.starts_with("http://127.0.0.1:"), "{url}");
    let (status, body) = get(&url, None);
    assert!(status.contains("200"), "{status}");
    assert_eq!(u64::try_from(body.len()).unwrap(), size_bytes);
    // An MP4 starts with its `ftyp` box.
    assert_eq!(body.get(4..8), Some(&b"ftyp"[..]));
    // Players seek with ranges.
    let (status, part) = get(&url, Some("4-7"));
    assert!(status.contains("206"), "{status}");
    assert_eq!(part, b"ftyp");

    let close = Command::CloseVideo {
        request_id: RequestId(2),
        url: url.clone(),
    };
    assert_eq!(
        ask(&core, &mut events, close),
        Event::VideoClosed {
            request_id: RequestId(2)
        }
    );
    let (status, _) = get(&url, None);
    assert!(status.contains("404"), "{status}");
    // Closing again is fine.
    let again = Command::CloseVideo {
        request_id: RequestId(3),
        url,
    };
    assert!(matches!(
        ask(&core, &mut events, again),
        Event::VideoClosed { .. }
    ));
    core.shutdown().unwrap();
}

#[test]
fn a_picture_is_not_a_video() {
    let (core, mut events) = demo();
    let picture = open(1, DEMO_ATTACHMENT_MESSAGE, DEMO_ATTACHMENT);
    assert_eq!(
        code(&ask(&core, &mut events, picture)),
        Some(ErrorCode::Unsupported)
    );
    core.shutdown().unwrap();
}

#[test]
fn only_a_few_videos_are_open_at_once() {
    let (core, mut events) = demo();
    let mut urls = Vec::new();
    for id in 1..=3 {
        let Event::VideoReady { url, .. } = ask(&core, &mut events, open_demo(id)) else {
            panic!("no video {id}");
        };
        urls.push(url);
    }
    assert_eq!(
        code(&ask(&core, &mut events, open_demo(4))),
        Some(ErrorCode::Busy)
    );
    let close = Command::CloseVideo {
        request_id: RequestId(5),
        url: urls.remove(0),
    };
    ask(&core, &mut events, close);
    assert!(matches!(
        ask(&core, &mut events, open_demo(6)),
        Event::VideoReady { .. }
    ));
    core.shutdown().unwrap();
}

#[test]
fn locking_the_app_forgets_every_video_and_opens_none() {
    let (core, mut events) = demo();
    let Event::VideoReady { url, .. } = ask(&core, &mut events, open_demo(1)) else {
        panic!("no video");
    };
    let enable = Command::EnableAppLock {
        request_id: RequestId(2),
        passphrase: lunfa_core::passphrase::Passphrase::new("correct horse".to_owned()),
        remove_old_key_copies: false,
    };
    ask(&core, &mut events, enable);
    let lock = Command::LockApp {
        request_id: RequestId(3),
    };
    assert!(matches!(
        ask(&core, &mut events, lock),
        Event::AppLock { locked: true, .. }
    ));
    let (status, _) = get(&url, None);
    assert!(status.contains("404"), "{status}");
    assert_eq!(
        code(&ask(&core, &mut events, open_demo(4))),
        Some(ErrorCode::NotAllowed)
    );
    core.shutdown().unwrap();
}

#[test]
fn a_video_still_loading_when_the_app_locks_is_not_served() {
    let (core, mut events) = demo();
    let enable = Command::EnableAppLock {
        request_id: RequestId(1),
        passphrase: lunfa_core::passphrase::Passphrase::new("correct horse".to_owned()),
        remove_old_key_copies: false,
    };
    ask(&core, &mut events, enable);
    // The demo takes a while to "download" the video the first time: lock meanwhile.
    let sender = core.sender();
    sender.submit_blocking(open_demo(2)).unwrap();
    sender
        .submit_blocking(Command::LockApp {
            request_id: RequestId(3),
        })
        .unwrap();
    let mut answers = Vec::new();
    while answers.len() < 2 {
        let event = events.blocking_recv().unwrap();
        if matches!(event.request_id(), Some(RequestId(2 | 3))) {
            answers.push(event);
        }
    }
    assert!(
        matches!(answers.first(), Some(Event::AppLock { locked: true, .. })),
        "{answers:?}"
    );
    assert_eq!(answers.get(1).and_then(code), Some(ErrorCode::NotAllowed));
    core.shutdown().unwrap();
}

#[test]
fn opens_at_once_past_the_cap_are_refused_before_downloading() {
    let (core, mut events) = demo();
    let sender = core.sender();
    for id in 1..=4 {
        sender.submit_blocking(open_demo(id)).unwrap();
    }
    // The fourth is refused at once, before the three finish their "download".
    let first = loop {
        let event = events.blocking_recv().unwrap();
        if matches!(event.request_id(), Some(RequestId(1..=4))) {
            break event;
        }
    };
    assert_eq!(first.request_id(), Some(RequestId(4)), "{first:?}");
    assert_eq!(code(&first), Some(ErrorCode::Busy));
    for id in 1..=3 {
        assert!(matches!(answer(&mut events, id), Event::VideoReady { .. }));
    }
    core.shutdown().unwrap();
}

/// Every file under `dir`, with its length and modification time.
fn files(dir: &std::path::Path) -> Vec<(std::path::PathBuf, u64, std::time::SystemTime)> {
    let mut found = Vec::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(dir) = todo.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_dir() {
                todo.push(entry.path());
            } else if meta.is_file() {
                found.push((
                    entry.path(),
                    meta.len(),
                    meta.modified().unwrap_or(std::time::UNIX_EPOCH),
                ));
            }
        }
    }
    found
}

/// Nothing decrypted reaches the disk (#237): opening, playing and closing a video
/// leaves no file anywhere under the temporary folder or the working folder that holds
/// any of its bytes. (The demo's clip stands in for a decrypted attachment.)
#[test]
fn playing_a_video_writes_none_of_it_to_disk() {
    let places = [std::env::temp_dir(), std::env::current_dir().unwrap()];
    let before: Vec<_> = places.iter().flat_map(|p| files(p)).collect();
    let (core, mut events) = demo();
    let Event::VideoReady { url, .. } = ask(&core, &mut events, open_demo(1)) else {
        panic!("no video");
    };
    let (_, clip) = get(&url, None);
    get(&url, Some("100-"));
    let close = Command::CloseVideo {
        request_id: RequestId(2),
        url,
    };
    ask(&core, &mut events, close);
    core.shutdown().unwrap();
    // A run of the clip that no other file would have: past the MP4 header.
    let probe = clip.get(1024..1088).expect("the clip is bigger than that");
    for (path, len, modified) in places.iter().flat_map(|p| files(p)) {
        if before
            .iter()
            .any(|(p, l, m)| *p == path && *l == len && *m == modified)
        {
            continue;
        }
        // New or changed while the video played: it must not hold the clip.
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        assert!(
            !bytes.windows(probe.len()).any(|w| w == probe),
            "{} holds the video's bytes",
            path.display()
        );
    }
}
