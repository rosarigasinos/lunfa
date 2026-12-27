//! Safety numbers (hub/safety.rs), on the demo where Ana's number changed.

use super::*;

fn changed(chat: &str) -> Rig {
    let mut rig = rig(FakeBackend::demo_changed_safety_number, None);
    rig.hub.refresh();
    rig.settle();
    rig.hub.open_chat(chat.to_owned());
    rig.settle();
    rig
}

#[test]
fn the_change_shows_as_a_line_of_its_own() {
    let rig = changed("chat-ana");
    let kinds: Vec<String> = rig
        .models
        .messages
        .borrow()
        .iter()
        .map(|m| m.kind.clone())
        .collect();
    assert!(kinds.iter().any(|k| k == "safety_number"), "{kinds:?}");
    rig.finish();
}

#[test]
fn a_held_send_goes_with_send_anyway() {
    let mut rig = changed("chat-ana");
    assert!(rig.hub.send_text(String::from("hola")));
    rig.settle();
    assert!(rig.hub.safety_held, "the send is held");
    assert_eq!(rig.hub.safety_held_names, "Ana");
    assert!(rig.hub.safety_held_accept);
    assert_eq!(
        rig.hub.last_error, "",
        "the dialog says it, not the error bar"
    );
    assert_ne!(
        rig.models.newest().status,
        "failed",
        "not failed while asked"
    );
    rig.hub.send_anyway();
    assert!(rig.hub.safety_accepting);
    rig.settle();
    assert!(!rig.hub.safety_held);
    assert_eq!(rig.hub.last_error, "");
    let newest = rig.models.newest();
    assert_eq!(newest.text, "hola");
    assert_ne!(newest.status, "failed");
    assert_ne!(newest.status, "sending");
    // Accepted: the next one goes straight away.
    assert!(rig.hub.send_text(String::from("otra")));
    rig.settle();
    assert!(!rig.hub.safety_held);
    rig.finish();
}

#[test]
fn cancel_leaves_the_message_failed() {
    let mut rig = changed("chat-ana");
    assert!(rig.hub.send_text(String::from("hola")));
    rig.settle();
    assert!(rig.hub.safety_held);
    rig.hub.cancel_held_send();
    assert!(!rig.hub.safety_held);
    assert_eq!(rig.models.newest().status, "failed");
    rig.finish();
}

#[test]
fn a_group_send_names_who_changed_and_goes_too() {
    let mut rig = changed("group-asado");
    assert!(rig.hub.send_text(String::from("hola grupo")));
    rig.settle();
    assert!(rig.hub.safety_held);
    assert!(
        rig.hub.safety_held_names.contains("Ana"),
        "{}",
        rig.hub.safety_held_names
    );
    rig.hub.send_anyway();
    rig.settle();
    assert!(!rig.hub.safety_held);
    assert_eq!(rig.hub.last_error, "");
    rig.finish();
}

#[test]
fn the_shield_shows_the_number() {
    let mut rig = changed("chat-ana");
    rig.hub.show_safety_number();
    assert_eq!(rig.hub.safety_state, "loading");
    rig.settle();
    assert_eq!(rig.hub.safety_state, "shown", "{}", rig.hub.safety_problem);
    assert_eq!(rig.hub.safety_digits.lines().count(), 3);
    assert_eq!(rig.hub.safety_digits.split_whitespace().count(), 12);
    assert!(rig.hub.safety_qr.starts_with("data:image/bmp;base64,"));
    assert!(rig.hub.safety_changed_flag);
    rig.hub.close_safety_number();
    assert_eq!(rig.hub.safety_state, "");
    rig.finish();
}

#[test]
fn a_group_has_no_number_to_show() {
    let mut rig = changed("group-asado");
    rig.hub.show_safety_number();
    rig.settle();
    assert_eq!(rig.hub.safety_state, "", "nothing is asked for a group");
    rig.finish();
}
