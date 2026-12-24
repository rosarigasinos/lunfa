use super::*;
use lunfa_core::DEMO_REQUEST_CHAT;

fn open_request() -> Rig {
    let mut rig = Rig::demo();
    rig.hub.open_chat(DEMO_REQUEST_CHAT.to_owned());
    rig.settle();
    rig
}

fn row(rig: &Rig) -> Option<ChatRow> {
    rig.models
        .chats
        .borrow()
        .iter()
        .find(|r| r.key == DEMO_REQUEST_CHAT)
        .cloned()
}

#[test]
fn a_request_shows_its_bar_and_its_row_says_so() {
    let rig = open_request();
    assert_eq!(rig.hub.current_chat_gate, "request");
    let row = row(&rig).expect("the request is listed");
    assert!(row.request && !row.blocked);
    rig.finish();
}

#[test]
fn accepting_brings_the_composer_back() {
    let mut rig = open_request();
    rig.hub.accept_chat();
    rig.settle();
    assert_eq!(rig.hub.current_chat_gate, "");
    assert!(row(&rig).is_some_and(|r| !r.request));
    assert_eq!(rig.hub.last_error, "");
    // An accepted chat takes messages again.
    let before = rig.models.message_count();
    assert!(rig.hub.send_text("Hola Diego".into()));
    rig.settle();
    assert_eq!(rig.models.message_count(), before + 1);
    assert_eq!(rig.hub.last_error, "");
    rig.finish();
}

#[test]
fn blocking_then_unblocking() {
    let mut rig = open_request();
    rig.hub.block_chat();
    rig.settle();
    assert_eq!(rig.hub.current_chat_gate, "blocked");
    assert!(row(&rig).is_some_and(|r| r.blocked && !r.request));
    rig.hub.unblock_chat();
    rig.settle();
    assert_eq!(rig.hub.current_chat_gate, "");
    assert_eq!(rig.hub.last_error, "");
    rig.finish();
}

#[test]
fn deleting_closes_the_chat_and_drops_its_row() {
    let mut rig = open_request();
    let before = rig.models.chats.borrow().len();
    rig.hub.delete_chat();
    rig.settle();
    assert!(row(&rig).is_none());
    assert_eq!(rig.models.chats.borrow().len(), before - 1);
    assert_eq!(rig.hub.current_chat_id, "");
    assert_eq!(rig.hub.last_error, "");
    rig.finish();
}

#[test]
fn a_failed_action_says_what_failed() {
    let mut rig = Rig::demo();
    rig.hub.open_chat(String::from("group-asado"));
    rig.settle();
    rig.hub.block_chat();
    rig.settle();
    assert!(
        rig.hub.last_error.starts_with("Couldn't block them"),
        "{}",
        rig.hub.last_error
    );
    rig.finish();
}

#[test]
fn a_request_never_rings() {
    let mut rig = Rig::demo();
    rig.take_notes();
    rig.arrive(from("r-1", DEMO_REQUEST_CHAT, "Diego", "¿Hola?"));
    assert_eq!(rig.take_shown(), Vec::<(String, String)>::new());
    // Once accepted, it rings like any other chat.
    rig.hub.open_chat(DEMO_REQUEST_CHAT.to_owned());
    rig.settle();
    rig.hub.accept_chat();
    rig.settle();
    rig.hub.close_chat();
    rig.take_notes();
    rig.arrive(from("r-2", DEMO_REQUEST_CHAT, "Diego", "¿Y?"));
    assert_eq!(rig.take_shown(), [("Diego".into(), "¿Y?".into())]);
    rig.finish();
}

#[test]
fn reading_a_request_marks_it_read() {
    let mut rig = open_request();
    rig.hub.set_viewing(true);
    rig.settle();
    assert_eq!(row(&rig).map(|r| r.unread), Some(0));
    rig.finish();
}
