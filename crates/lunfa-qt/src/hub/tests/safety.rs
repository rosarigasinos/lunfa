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

#[test]
fn two_held_sends_go_together_in_order() {
    let mut rig = changed("chat-ana");
    assert!(rig.hub.send_text(String::from("uno")));
    assert!(rig.hub.send_text(String::from("dos")));
    rig.settle();
    assert!(rig.hub.safety_held);
    assert_eq!(rig.hub.last_error, "");
    let rows = rig.models.messages.borrow().clone();
    assert!(
        rows.iter().take(2).all(|m| m.status != "failed"),
        "neither fails behind the dialog"
    );
    rig.hub.send_anyway();
    rig.settle();
    assert!(!rig.hub.safety_held);
    let texts: Vec<String> = rig
        .models
        .messages
        .borrow()
        .iter()
        .take(2)
        .map(|m| m.text.clone())
        .collect();
    assert_eq!(texts, ["dos", "uno"], "newest first, both sent");
    assert!(
        rig.models
            .messages
            .borrow()
            .iter()
            .take(2)
            .all(|m| m.status != "failed" && m.status != "sending")
    );
    rig.finish();
}

#[test]
fn cancel_fails_every_held_send() {
    let mut rig = changed("chat-ana");
    assert!(rig.hub.send_text(String::from("uno")));
    assert!(rig.hub.send_text(String::from("dos")));
    rig.settle();
    rig.hub.cancel_held_send();
    assert!(!rig.hub.safety_held);
    assert!(
        rig.models
            .messages
            .borrow()
            .iter()
            .take(2)
            .all(|m| m.status == "failed")
    );
    rig.finish();
}

#[test]
fn nobody_named_still_asks_with_the_chats_name() {
    let mut rig = changed("chat-ana");
    assert!(rig.hub.send_text(String::from("hola")));
    rig.settle();
    // As if list_held_people had answered empty (accepted elsewhere, or the hold ran out).
    let asking = RequestId(9_999);
    {
        let held = rig.hub.safety.held.front_mut().unwrap();
        held.asking = Some(asking);
        held.names.clear();
        held.people.clear();
    }
    let account = rig.hub.account.clone().unwrap();
    let chat = ChatId::try_from(String::from("chat-ana")).unwrap();
    rig.hub.held_people(asking, &account, &chat, Vec::new());
    rig.settle();
    assert!(rig.hub.safety_held, "still asks: the send was refused");
    assert_eq!(rig.hub.safety_held_names, "Ana");
    assert!(rig.hub.safety_held_accept);
    rig.finish();
}

#[test]
fn locking_fails_the_held_send_and_closes_the_view() {
    let mut rig = changed("chat-ana");
    assert!(rig.hub.send_text(String::from("hola")));
    rig.settle();
    rig.hub.show_safety_number();
    rig.settle();
    assert!(rig.hub.safety_held);
    safety_drop_all(&mut rig);
    assert!(!rig.hub.safety_held);
    assert_eq!(rig.hub.safety_state, "");
    assert_eq!(rig.models.newest().status, "failed");
    rig.finish();
}

fn safety_drop_all(rig: &mut Rig) {
    crate::hub::safety::drop_all(&mut rig.hub);
}

/// Records a voice note in the open chat and sends it: the changed number holds it.
fn held_voice_note(rig: &mut Rig) -> String {
    rig.hub.start_voice_note(String::from("m4a"));
    rig.settle();
    let path = rig.hub.recording.path.clone().unwrap_or_default();
    let mut bytes = vec![0, 0, 0, 24];
    bytes.extend_from_slice(b"ftypM4A \0\0\0\0M4A mp42isom");
    std::fs::write(&path, &bytes).unwrap();
    rig.hub.send_voice_note(2_400);
    rig.settle();
    assert!(rig.hub.safety_held, "the voice note is held");
    path
}

#[test]
fn a_held_voice_note_goes_with_send_anyway() {
    let mut rig = changed("chat-ana");
    let path = held_voice_note(&mut rig);
    rig.hub.send_anyway();
    rig.settle();
    assert!(!rig.hub.safety_held);
    assert_eq!(rig.hub.last_error, "");
    assert!(
        !std::path::Path::new(&path).exists(),
        "the core sent it, and deleted it"
    );
    rig.finish();
}

#[test]
fn a_cancelled_voice_note_is_kept_to_send_again() {
    let mut rig = changed("chat-ana");
    let path = held_voice_note(&mut rig);
    rig.hub.cancel_held_send();
    assert!(!rig.hub.safety_held);
    assert_eq!(rig.hub.voice_kept_ms, 2_400, "kept, not thrown away");
    assert!(std::path::Path::new(&path).exists());
    rig.hub.cancel_voice_note();
    rig.settle();
    rig.finish();
}
