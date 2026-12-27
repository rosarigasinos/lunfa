//! The new-chat dialog: contacts, the filter, and opening or making their chat.

use super::*;

fn contacts(rig: &Rig) -> Vec<serde_json::Value> {
    serde_json::from_str(&rig.hub.new_chat_contacts).expect("JSON")
}

fn named<'a>(rows: &'a [serde_json::Value], name: &str) -> &'a serde_json::Value {
    rows.iter().find(|r| r["name"] == name).expect(name)
}

#[test]
fn a_contact_without_a_chat_gets_one_and_it_opens() {
    let mut rig = Rig::demo();
    rig.hub.open_new_chat();
    assert_eq!(rig.hub.new_chat_state, "loading");
    rig.settle();
    assert_eq!(rig.hub.new_chat_state, "ready");
    let all = contacts(&rig);
    let valentina = named(&all, "Valentina");
    assert_eq!(valentina["hasChat"], false);
    assert_eq!(named(&all, "Martín")["hasChat"], true);
    assert!(
        all.iter().all(|r| r["name"] != "Diego"),
        "message requests aren't contacts: {all:?}"
    );
    assert!(
        all.iter().all(|r| !r.to_string().contains('+')),
        "no phone numbers: {all:?}"
    );

    rig.hub.filter_new_chat("VAL".into());
    let found = contacts(&rig);
    assert_eq!(found.len(), 1, "case ignored: {found:?}");
    let recipient = found[0]["recipient"].as_str().unwrap().to_owned();

    rig.hub.start_chat(recipient.clone());
    assert_eq!(rig.hub.new_chat_state, "opening");
    rig.settle();
    assert_eq!(rig.hub.new_chat_state, "", "the dialog closes");
    assert_eq!(rig.hub.current_chat_id, recipient, "the new chat is open");
    assert_eq!(
        rig.hub.current_chat_gate, "",
        "accepted: the composer shows"
    );
    assert_eq!(rig.models.chat_titles()[0], "Valentina", "it comes first");
    rig.finish();
}

#[test]
fn a_contact_with_a_chat_opens_it_without_asking() {
    let mut rig = Rig::demo();
    rig.hub.open_new_chat();
    rig.settle();
    let martin = named(&contacts(&rig), "Martín")["recipient"]
        .as_str()
        .unwrap()
        .to_owned();
    rig.hub.start_chat(martin.clone());
    assert_eq!(rig.hub.new_chat_state, "");
    rig.settle();
    assert_eq!(rig.hub.current_chat_id, martin);
    rig.finish();
}

#[test]
fn closing_or_switching_accounts_drops_the_dialog_and_late_answers() {
    let mut rig = Rig::demo();
    rig.hub.open_new_chat();
    rig.hub.close_new_chat();
    rig.settle();
    assert_eq!(
        rig.hub.new_chat_state, "",
        "a late answer doesn't reopen it"
    );
    assert_eq!(rig.hub.new_chat_contacts, "[]");

    rig.hub.open_new_chat();
    rig.settle();
    rig.hub.apply_events(vec![Event::Error {
        request_id: None,
        code: ErrorCode::NotFound,
        message: "x".into(),
    }]);
    assert_eq!(
        rig.hub.new_chat_state, "ready",
        "errors for others don't touch it"
    );
    rig.finish();
}
