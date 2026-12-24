use super::*;
use lunfa_core::DEMO_REQUEST_CHAT;

fn open_request() -> Rig {
    let mut rig = Rig::demo();
    rig.hub.open_chat(DEMO_REQUEST_CHAT.to_owned());
    rig.settle();
    rig
}

/// Runs a chat action on the open chat, as the bar does.
fn act(rig: &mut Rig, action: fn(&mut UiHub, String, String)) {
    let (account, chat) = (
        rig.hub.current_account.clone(),
        rig.hub.current_chat_id.clone(),
    );
    action(&mut rig.hub, account, chat);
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
    act(&mut rig, UiHub::accept_chat);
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
    act(&mut rig, UiHub::block_chat);
    rig.settle();
    assert_eq!(rig.hub.current_chat_gate, "blocked");
    assert!(row(&rig).is_some_and(|r| r.blocked && !r.request));
    act(&mut rig, UiHub::unblock_chat);
    rig.settle();
    assert_eq!(rig.hub.current_chat_gate, "");
    assert_eq!(rig.hub.last_error, "");
    rig.finish();
}

#[test]
fn deleting_closes_the_chat_and_drops_its_row() {
    let mut rig = open_request();
    let before = rig.models.chats.borrow().len();
    act(&mut rig, UiHub::delete_chat);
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
    act(&mut rig, UiHub::block_chat);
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
    act(&mut rig, UiHub::accept_chat);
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

#[test]
fn deleting_sends_nothing_more_for_the_chat() {
    let mut rig = open_request();
    // A typed draft and a scroll place, not saved yet: they'd go out on close.
    rig.hub.set_draft("borrador".into(), 8);
    rig.hub.set_scroll_anchor(String::new(), 0);
    act(&mut rig, UiHub::delete_chat);
    rig.settle();
    rig.hub.set_viewing(false);
    rig.settle();
    assert_eq!(rig.hub.last_error, "");
    assert!(row(&rig).is_none());
    rig.finish();
}

#[test]
fn an_action_names_the_chat_it_was_chosen_for() {
    let mut rig = open_request();
    let (account, chat) = (
        rig.hub.current_account.clone(),
        rig.hub.current_chat_id.clone(),
    );
    // Another chat opens before the person confirms.
    rig.hub.open_chat(String::from("chat-ana"));
    rig.settle();
    rig.hub.block_chat(account, chat);
    rig.settle();
    assert!(row(&rig).is_some_and(|r| r.blocked));
    assert_eq!(rig.hub.current_chat_gate, "", "Ana's chat is untouched");
    rig.finish();
}
