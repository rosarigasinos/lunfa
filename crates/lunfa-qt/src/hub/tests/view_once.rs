//! View-once media (#38): a button instead of a thumbnail, opened once in the viewer.

use super::*;

const PHOTO: &str = "chat-sofia-0005";

fn sofia() -> Rig {
    let mut rig = Rig::demo();
    rig.hub.open_chat(String::from("chat-sofia"));
    rig.settle();
    rig
}

fn row(rig: &Rig, key: &str) -> MessageRow {
    rig.models
        .messages
        .borrow()
        .iter()
        .find(|r| r.key == key)
        .cloned()
        .unwrap()
}

#[test]
fn a_view_once_photo_opens_once_and_then_reads_viewed() {
    let mut rig = sofia();
    let before = row(&rig, PHOTO);
    assert_eq!(before.attachments, "", "never a thumbnail");
    assert!(
        before
            .extras
            .contains(r#""viewOnce":{"media":"photo","state":"unopened"}"#),
        "{}",
        before.extras
    );

    rig.hub.open_view_once(PHOTO.to_owned());
    assert_eq!(rig.hub.pending.len(), 1, "asked the core");
    // The demo fetches it as it fetches pictures: slower than settle() waits.
    for _ in 0..400 {
        if let Ok(event) = rig.events.try_recv() {
            rig.hub.apply_events(vec![event]);
        }
        if rig.hub.viewer_open {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    rig.settle();
    assert!(rig.hub.viewer_open, "{}", rig.hub.last_error);
    assert!(rig.hub.viewer_once, "no Save as…");
    assert!(
        rig.hub.viewer_source.starts_with("data:image/"),
        "{:.30}",
        rig.hub.viewer_source
    );
    assert_eq!(rig.hub.last_error, "");
    let after = row(&rig, PHOTO);
    assert!(
        after.extras.contains(r#""state":"viewed""#),
        "{}",
        after.extras
    );

    rig.hub.close_viewer();
    assert!(rig.hub.viewer_source.is_empty(), "forgotten once closed");
    assert!(!rig.hub.viewer_once);

    rig.hub.open_view_once(PHOTO.to_owned());
    assert!(rig.hub.pending.is_empty(), "a viewed one doesn't ask again");
    rig.finish();
}

#[test]
fn an_ordinary_message_never_opens_as_view_once() {
    let mut rig = sofia();
    rig.hub.open_view_once("chat-sofia-0006".to_owned());
    assert!(rig.hub.pending.is_empty());
    rig.finish();
}

#[test]
fn errors_say_whether_it_is_still_unopened() {
    assert_eq!(
        crate::hub::view_once::failure_text(ErrorCode::NotFound, "x"),
        "That view-once message was already opened."
    );
    assert!(
        crate::hub::view_once::failure_text(ErrorCode::Backend, "offline")
            .ends_with("still unopened.")
    );
}
