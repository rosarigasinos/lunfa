//! Sending files (#35): picking, limits, and the send.

use super::*;

/// A file of `len` bytes in a fresh temp dir: (the dir, to remove after; the file's URL).
pub(super) fn temp_file(name: &str, len: usize) -> (std::path::PathBuf, String) {
    // Tests run in parallel: each file gets its own dir.
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("lunfa-files-test-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, vec![7u8; len]).unwrap();
    (dir, file_url(&path))
}

/// `path` as QML's FileDialog gives it: `file:///home/a/b%20c` or `file:///C:/Users/a`.
pub(super) fn file_url(path: &std::path::Path) -> String {
    let p = path
        .to_string_lossy()
        .replace('\\', "/")
        .replace(' ', "%20");
    if p.starts_with('/') {
        format!("file://{p}")
    } else {
        format!("file:///{p}")
    }
}

fn picked(rig: &Rig) -> Vec<serde_json::Value> {
    serde_json::from_str::<Vec<serde_json::Value>>(&rig.hub.picked_files).unwrap()
}

#[test]
fn picked_files_show_with_their_size_and_go_with_a_chat_switch() {
    let mut rig = Rig::demo();
    rig.hub.open_chat(String::from("chat-ana"));
    rig.settle();
    let (dir, a) = temp_file("plan.pdf", 2048);
    let (dir2, b) = temp_file("foto de hoy.png", 10);
    rig.hub.add_files(format!("{a}\n{b}\n{a}"));
    let files = picked(&rig);
    assert_eq!(files.len(), 2, "the same file once: {files:?}");
    assert_eq!(files[0]["name"], "plan.pdf");
    assert_eq!(files[1]["name"], "foto de hoy.png", "spaces decoded");
    rig.hub.remove_file(0);
    assert_eq!(picked(&rig).len(), 1);
    rig.hub.remove_file(9);
    assert_eq!(picked(&rig).len(), 1, "a wrong index changes nothing");
    rig.hub.open_chat(String::from("chat-sofia"));
    assert!(
        picked(&rig).is_empty(),
        "the files stay behind with their chat"
    );
    rig.settle();
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(dir2);
    rig.finish();
}

#[test]
fn files_that_cant_be_sent_say_why_and_are_left_out() {
    let mut rig = Rig::demo();
    rig.hub.open_chat(String::from("chat-ana"));
    rig.settle();
    rig.hub.add_files(String::from("https://example.com/x.png"));
    assert!(picked(&rig).is_empty());
    assert!(
        rig.hub.last_error.contains("on this computer"),
        "{}",
        rig.hub.last_error
    );
    rig.hub.add_files(String::from("file:///no/such/file.txt"));
    assert!(
        rig.hub.last_error.contains("Can't read file.txt"),
        "{}",
        rig.hub.last_error
    );
    let (dir, _) = temp_file("x", 1);
    rig.hub.add_files(file_url(&dir));
    assert!(
        rig.hub.last_error.contains("folder"),
        "{}",
        rig.hub.last_error
    );
    assert!(picked(&rig).is_empty());
    let _ = std::fs::remove_dir_all(dir);
    rig.finish();
}

#[test]
fn enter_sends_the_files_with_the_caption_in_one_message() {
    let mut rig = Rig::demo();
    rig.hub.open_chat(String::from("chat-ana"));
    rig.settle();
    let count = rig.models.message_count();
    let (dir, a) = temp_file("plan.pdf", 2048);
    rig.hub.add_files(a);
    assert!(
        rig.hub.send_text(String::new()),
        "files alone are enough to send"
    );
    assert!(picked(&rig).is_empty(), "the composer is free at once");
    rig.settle();
    assert_eq!(rig.hub.last_error, "");
    assert_eq!(rig.models.message_count(), count + 1);
    let sent = rig.models.newest();
    assert!(sent.mine);
    assert!(
        sent.attachments.contains("plan.pdf"),
        "{}",
        sent.attachments
    );
    let (dir2, b) = temp_file("b.pdf", 10);
    rig.hub.add_files(b);
    assert!(rig.hub.send_text(String::from("  el plan  ")));
    rig.settle();
    assert_eq!(rig.models.newest().text, "el plan");
    assert!(
        !rig.hub.send_text(String::new()),
        "nothing picked, nothing typed"
    );
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(dir2);
    rig.finish();
}

#[test]
fn files_wait_while_editing() {
    let mut rig = Rig::demo();
    rig.hub.open_chat(String::from("group-asado"));
    rig.settle();
    rig.hub.edit_last();
    let (dir, a) = temp_file("plan.pdf", 10);
    rig.hub.add_files(a);
    assert!(picked(&rig).is_empty(), "an edit changes only text");
    let _ = std::fs::remove_dir_all(dir);
    rig.finish();
}

#[test]
fn an_upload_reports_how_far_it_is_until_the_message_is_sent() {
    let mut rig = Rig::demo();
    rig.hub.open_chat(String::from("chat-ana"));
    rig.settle();
    let (dir, a) = temp_file("plan.pdf", 2048);
    rig.hub.add_files(a);
    assert!(rig.hub.send_text(String::new()));
    let seen = std::cell::RefCell::new(Vec::<f64>::new());
    let progress = |hub: &UiHub| -> Option<f64> {
        let map: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(&hub.upload_progress).unwrap();
        assert!(map.len() <= 1, "{map:?}");
        map.values().next().and_then(serde_json::Value::as_f64)
    };
    let got = rig.pump_until(Duration::from_secs(5), |hub| {
        if let Some(f) = progress(hub) {
            seen.borrow_mut().push(f);
        }
        !seen.borrow().is_empty() && hub.upload_progress == "{}"
    });
    assert!(got, "the message was sent: {:?}", seen.borrow());
    let seen = seen.into_inner();
    assert!(seen.iter().all(|f| (0.0..=1.0).contains(f)), "{seen:?}");
    assert!(
        seen.windows(2).all(|w| w[0] <= w[1]),
        "never back: {seen:?}"
    );
    assert_eq!(rig.hub.upload_progress, "{}", "gone once sent");
    let _ = std::fs::remove_dir_all(dir);
    rig.finish();
}

#[test]
fn one_photo_can_go_view_once_without_a_caption() {
    let mut rig = Rig::demo();
    rig.hub.open_chat(String::from("chat-ana"));
    rig.settle();
    let (dir, pdf) = temp_file("plan.pdf", 10);
    rig.hub.add_files(pdf);
    rig.hub.set_view_once(true);
    assert!(!rig.hub.picked_once_allowed, "a PDF can't go view-once");
    assert!(!rig.hub.picked_once);
    rig.hub.remove_file(0);
    let (dir2, photo) = temp_file("foto.jpg", 10);
    rig.hub.add_files(photo.clone());
    assert!(rig.hub.picked_once_allowed);
    rig.hub.set_view_once(true);
    assert!(rig.hub.picked_once);
    assert!(
        !rig.hub.send_text(String::from("mirá")),
        "no caption with view-once"
    );
    assert!(
        rig.hub.last_error.contains("without a caption"),
        "{}",
        rig.hub.last_error
    );
    assert_eq!(picked(&rig).len(), 1, "the photo stays picked");
    let count = rig.models.message_count();
    assert!(rig.hub.send_text(String::new()));
    assert!(!rig.hub.picked_once, "the switch goes with the files");
    rig.settle();
    assert_eq!(rig.models.message_count(), count + 1);
    let sent = rig.models.newest();
    let extras: serde_json::Value = serde_json::from_str(&sent.extras).unwrap();
    assert_eq!(
        extras["viewOnce"]["state"], "viewed",
        "ours can't be opened: {extras}"
    );
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(dir2);
    rig.finish();
}

#[test]
fn view_once_is_for_one_photo_in_a_one_to_one_chat() {
    let mut rig = Rig::demo();
    rig.hub.open_chat(String::from("chat-ana"));
    rig.settle();
    let (dir, a) = temp_file("a.jpg", 10);
    let (dir2, b) = temp_file("b.mp4", 10);
    rig.hub.add_files(a.clone());
    rig.hub.set_view_once(true);
    rig.hub.add_files(b.clone());
    assert!(!rig.hub.picked_once_allowed, "two files: not view-once");
    assert!(!rig.hub.picked_once, "adding a second file turns it off");
    rig.hub.remove_file(0);
    assert!(rig.hub.picked_once_allowed, "one video may");
    assert!(!rig.hub.picked_once, "but stays off until asked again");
    rig.hub.open_chat(String::from("group-asado"));
    rig.settle();
    rig.hub.add_files(a);
    assert!(!rig.hub.picked_once_allowed, "not in groups yet");
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(dir2);
    rig.finish();
}
