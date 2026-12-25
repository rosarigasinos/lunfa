//! Sending to groups, part 1 (#255): text goes, a closed group says why, and the rest
//! (files, reactions, edits, deletes, schedules) waits for the core's next part.

use super::files::temp_file;
use super::*;
use lunfa_core::DEMO_SECOND_ACCOUNT;

fn open_asado() -> Rig {
    let mut rig = Rig::demo();
    rig.hub.open_chat(String::from("group-asado"));
    rig.settle();
    rig
}

#[test]
fn text_goes_to_a_group_we_can_write_to() {
    let mut rig = open_asado();
    assert_eq!(rig.hub.current_chat_gate, "", "the composer shows");
    let count = rig.models.message_count();
    assert!(rig.hub.send_text(String::from("Llevo el vacío")));
    rig.settle();
    assert_eq!(rig.hub.last_error, "");
    assert_eq!(rig.models.message_count(), count + 1);
    let sent = rig.models.newest();
    assert!(sent.mine);
    assert_eq!(sent.text, "Llevo el vacío");
    rig.finish();
}

#[test]
fn an_admins_only_group_shows_why_instead_of_the_composer() {
    let mut rig = rig(FakeBackend::demo_static_two_accounts, Some("two-futbol"));
    rig.hub.refresh();
    rig.settle();
    assert_eq!(rig.hub.current_account, DEMO_SECOND_ACCOUNT);
    assert_eq!(rig.hub.current_chat_gate, "admins_only");
    rig.finish();
}

#[test]
fn a_group_takes_replies_but_no_files_reactions_or_schedules_yet() {
    let mut rig = open_asado();
    let (dir, a) = temp_file("plan.pdf", 10);
    rig.hub.add_files(a);
    assert_eq!(rig.hub.picked_files, "[]");
    assert!(
        rig.hub.last_error.contains("only text"),
        "{}",
        rig.hub.last_error
    );
    let key = rig
        .models
        .messages
        .borrow()
        .iter()
        .rev()
        .find(|r| r.kind == "text" && !r.text.is_empty())
        .map(|r| r.key.clone())
        .expect("a text message");
    let actions: serde_json::Value =
        serde_json::from_str(&rig.hub.message_actions(key.clone())).expect("JSON");
    assert_eq!(actions["reply"], true, "replies go to groups already");
    for action in ["react", "edit", "delete", "delete_for_everyone"] {
        assert_eq!(actions[action], false, "{action} waits for part 3");
    }
    assert_eq!(actions["copy"], true, "copying needs nothing from the core");
    assert!(rig.hub.start_reply(key));
    rig.hub.cancel_reply();
    assert!(
        !rig.hub
            .schedule_send(String::from("Mañana"), String::from("2099-01-01"), 20, 0)
    );
    assert!(
        rig.hub.last_error.contains("schedule"),
        "{}",
        rig.hub.last_error
    );
    let _ = std::fs::remove_dir_all(dir);
    rig.finish();
}

#[test]
fn a_group_message_that_missed_someone_says_who_and_retry_reaches_them() {
    use lunfa_core::DEMO_RETRY_MESSAGE;
    let mut rig = open_asado();
    let delivery = |rig: &Rig| -> serde_json::Value {
        let row = rig
            .models
            .messages
            .borrow()
            .iter()
            .find(|r| r.key == DEMO_RETRY_MESSAGE)
            .cloned()
            .expect("the message that missed Ana");
        if row.extras.is_empty() {
            return serde_json::Value::Null;
        }
        serde_json::from_str::<serde_json::Value>(&row.extras).expect("JSON")["delivery"].clone()
    };
    assert_eq!(delivery(&rig)["missed"], "Ana");
    assert_eq!(delivery(&rig)["sent"], 2);
    rig.hub.retry_send(DEMO_RETRY_MESSAGE.to_owned());
    rig.settle();
    assert_eq!(rig.hub.last_error, "");
    assert!(delivery(&rig).is_null(), "it reached everyone: no line");
    rig.hub.retry_send(DEMO_RETRY_MESSAGE.to_owned());
    assert!(
        rig.hub.pending.is_empty(),
        "nothing left to retry, nothing sent"
    );
    rig.finish();
}
