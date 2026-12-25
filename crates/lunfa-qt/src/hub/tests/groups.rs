//! Sending to groups (#255): text goes, a closed group says why, a message that missed
//! someone says who with a Retry, and @-mentions go as Signal mentions.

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
fn a_group_takes_files_and_offers_every_action() {
    let mut rig = open_asado();
    let (dir, a) = temp_file("plan.pdf", 10);
    rig.hub.add_files(a);
    assert_ne!(rig.hub.picked_files, "[]");
    assert_eq!(rig.hub.last_error, "");
    let (ours, _) = super::compose::ours_and_theirs(&rig);
    let actions: serde_json::Value =
        serde_json::from_str(&rig.hub.message_actions(ours)).expect("JSON");
    for action in ["reply", "react", "delete", "copy"] {
        assert_eq!(actions[action], true, "{action} works in groups now");
    }
    let _ = std::fs::remove_dir_all(dir);
    rig.finish();
}

#[test]
fn the_picker_lists_members_and_a_picked_name_goes_as_a_mention() {
    let mut rig = open_asado();
    let matches = |rig: &mut Rig, q: &str| -> Vec<String> {
        let list: Vec<serde_json::Value> =
            serde_json::from_str(&rig.hub.mention_matches(q.into())).expect("JSON");
        list.iter()
            .map(|m| m["name"].as_str().unwrap_or_default().to_owned())
            .collect()
    };
    let all = matches(&mut rig, "");
    assert!(all.contains(&String::from("Ana")), "{all:?}");
    assert_eq!(matches(&mut rig, "mar"), ["Martín"]);
    assert_eq!(rig.hub.pick_mention(String::from("chat-ana")), "Ana");
    assert_eq!(rig.hub.pick_mention(String::from("chat-nobody")), "");
    assert!(rig.hub.send_text(String::from("@Ana ¿traés hielo?")));
    let echo = rig.models.newest();
    assert_eq!(echo.text, "\u{FFFC} ¿traés hielo?");
    assert!(echo.extras.contains("@Ana"), "{}", echo.extras);
    rig.settle();
    assert_eq!(rig.hub.last_error, "", "the core took the mention");
    assert!(rig.hub.send_text(String::from("@Ana otra vez")));
    assert_eq!(
        rig.models.newest().text,
        "@Ana otra vez",
        "a pick goes with one send only"
    );
    rig.settle();
    rig.finish();
}

#[test]
fn a_one_to_one_chat_has_no_one_to_mention() {
    let mut rig = Rig::demo();
    rig.hub.open_chat(String::from("chat-ana"));
    rig.settle();
    assert_eq!(rig.hub.mention_matches(String::new()), "[]");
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

#[test]
fn an_edit_keeps_the_mentions_left_in_its_text_and_takes_new_ones() {
    let mut rig = open_asado();
    rig.hub.pick_mention(String::from("chat-ana"));
    assert!(rig.hub.send_text(String::from("@Ana ¿traés hielo?")));
    rig.settle();
    let ours = rig.models.newest().key.clone();
    assert_eq!(rig.hub.start_edit(ours.clone()), "@Ana ¿traés hielo?");
    assert_eq!(rig.hub.pick_mention(String::from("chat-lucia")), "Lucía");
    assert!(
        rig.hub
            .send_text(String::from("@Ana y @Lucía ¿traen hielo?"))
    );
    rig.settle();
    assert_eq!(rig.hub.last_error, "", "the core took both mentions");
    let row = rig
        .models
        .messages
        .borrow()
        .iter()
        .find(|r| r.key == ours)
        .cloned()
        .expect("the edited message");
    assert_eq!(row.text, "\u{FFFC} y \u{FFFC} ¿traen hielo?");
    assert!(
        row.extras.contains("@Ana") && row.extras.contains("@Lucía"),
        "{}",
        row.extras
    );
    rig.finish();
}

#[test]
fn view_once_media_that_missed_someone_says_who_but_offers_no_retry() {
    use lunfa_core::DEMO_RETRY_MESSAGE;
    let mut rig = open_asado();
    let id = MessageId::try_from(DEMO_RETRY_MESSAGE).unwrap();
    let mut message = rig.hub.timeline.find(&id).cloned().expect("loaded");
    message.extras.view_once = true;
    rig.hub.apply(Event::MessageUpdated {
        account: Rig::account(),
        message,
    });
    let row = rig
        .models
        .messages
        .borrow()
        .iter()
        .find(|r| r.key == DEMO_RETRY_MESSAGE)
        .cloned()
        .expect("row");
    let extras: serde_json::Value = serde_json::from_str(&row.extras).expect("JSON");
    assert_eq!(
        extras["delivery"]["missed"], "Ana",
        "who it missed still shows"
    );
    assert_eq!(extras["delivery"]["retry"], false);
    rig.hub.retry_send(DEMO_RETRY_MESSAGE.to_owned());
    assert!(rig.hub.pending.is_empty(), "nothing sent");
    rig.finish();
}
