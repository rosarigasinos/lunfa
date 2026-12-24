//! The message menu, replies, reactions and deletes (#36), against the demo core.

use super::*;

fn actions(rig: &mut Rig, key: &str) -> serde_json::Value {
    serde_json::from_str(&rig.hub.message_actions(key.to_owned())).expect("JSON")
}

/// The keys of our newest message and of the newest one from someone else.
fn ours_and_theirs(rig: &Rig) -> (String, String) {
    let rows = rig.models.messages.borrow();
    let ours = rows
        .iter()
        .find(|r| r.mine && r.kind == "text")
        .map(|r| r.key.clone())
        .expect("one of ours");
    let theirs = rows
        .iter()
        .find(|r| !r.mine && r.kind == "text" && !r.text.is_empty())
        .map(|r| r.key.clone())
        .expect("one of theirs");
    (ours, theirs)
}

fn row(rig: &Rig, key: &str) -> Option<MessageRow> {
    rig.models
        .messages
        .borrow()
        .iter()
        .find(|r| r.key == key)
        .cloned()
}

fn extras(row: &MessageRow) -> serde_json::Value {
    if row.extras.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_str(&row.extras).expect("JSON")
    }
}

#[test]
fn the_menu_offers_edit_and_delete_for_everyone_only_on_ours() {
    let mut rig = Rig::demo();
    rig.hub.open_chat(String::from("group-asado"));
    rig.settle();
    let (ours, theirs) = ours_and_theirs(&rig);
    let mine = actions(&mut rig, &ours);
    assert_eq!(mine["edit"], true);
    assert_eq!(mine["delete_for_everyone"], true);
    assert_eq!(mine["reply"], true);
    assert_eq!(mine["copy"], true);
    let other = actions(&mut rig, &theirs);
    assert_eq!(other["edit"], false);
    assert_eq!(other["delete_for_everyone"], false);
    assert_eq!(other["delete"], true);
    assert_eq!(other["react"], true);
    let none = actions(&mut rig, "not-loaded");
    assert_eq!(none["reply"], false, "{none}");
    assert_eq!(
        rig.hub.message_text(theirs.clone()),
        row(&rig, &theirs).unwrap().text
    );
    rig.finish();
}

#[test]
fn edit_from_the_menu_works_on_ours_only() {
    let mut rig = Rig::demo();
    rig.hub.open_chat(String::from("group-asado"));
    rig.settle();
    let (ours, theirs) = ours_and_theirs(&rig);
    assert_eq!(rig.hub.start_edit(theirs), "");
    assert_eq!(rig.hub.editing_text, "");
    let text = rig.hub.start_edit(ours);
    assert!(!text.is_empty());
    assert_eq!(rig.hub.editing_text, text);
    rig.finish();
}

#[test]
fn a_reply_quotes_the_message_and_the_bar_clears_after_sending() {
    let mut rig = Rig::demo();
    rig.hub.open_chat(String::from("group-asado"));
    rig.settle();
    let (_, theirs) = ours_and_theirs(&rig);
    let quoted_text = row(&rig, &theirs).unwrap().text;
    assert!(rig.hub.start_reply(theirs.clone()));
    assert!(!rig.hub.replying_name.is_empty());
    assert_eq!(rig.hub.replying_text, quoted_text);
    assert!(rig.hub.send_text(String::from("Dale")));
    assert_eq!(rig.hub.replying_name, "", "the bar closes at once");
    let echo = rig.models.newest();
    assert_eq!(
        extras(&echo)["quote"]["key"],
        theirs.as_str(),
        "the echo quotes it"
    );
    rig.settle();
    let stored = rig.models.newest();
    assert!(
        !stored.key.starts_with(LOCAL_ID_PREFIX),
        "the core stored it"
    );
    assert_eq!(extras(&stored)["quote"]["key"], theirs.as_str());
    rig.finish();
}

#[test]
fn replying_and_editing_take_turns_and_a_chat_switch_ends_a_reply() {
    let mut rig = Rig::demo();
    rig.hub.open_chat(String::from("group-asado"));
    rig.settle();
    let (ours, theirs) = ours_and_theirs(&rig);
    assert!(rig.hub.start_reply(theirs.clone()));
    rig.hub.start_edit(ours);
    assert_eq!(rig.hub.replying_name, "", "an edit ends the reply");
    assert!(rig.hub.start_reply(theirs));
    assert_eq!(rig.hub.editing_text, "", "a reply ends the edit");
    rig.hub.cancel_reply();
    assert_eq!(rig.hub.replying_name, "");
    let (_, theirs) = ours_and_theirs(&rig);
    rig.hub.start_reply(theirs);
    rig.hub.open_chat(DEMO_EXAMPLE_CHAT.to_owned());
    rig.settle();
    assert!(
        rig.hub.replying.is_none(),
        "the reply stays behind with its chat"
    );
    assert_eq!(rig.hub.replying_name, "");
    rig.finish();
}

#[test]
fn a_reaction_shows_and_picking_it_again_takes_it_off() {
    let mut rig = Rig::demo();
    rig.hub.open_chat(String::from("group-asado"));
    rig.settle();
    let (_, theirs) = ours_and_theirs(&rig);
    let ours_on = |rig: &Rig| -> Option<String> {
        let row = row(rig, &theirs)?;
        extras(&row)["reactions"]
            .as_array()?
            .iter()
            .find(|r| r["mine"] == true)
            .and_then(|r| r["emoji"].as_str().map(str::to_owned))
    };
    rig.hub.react(theirs.clone(), String::from("👍"));
    rig.settle();
    assert_eq!(ours_on(&rig).as_deref(), Some("👍"));
    assert_eq!(actions(&mut rig, &theirs)["reaction"], "👍");
    rig.hub.react(theirs.clone(), String::from("❤️"));
    rig.settle();
    assert_eq!(
        ours_on(&rig).as_deref(),
        Some("❤️"),
        "a new one replaces ours"
    );
    rig.hub.react(theirs.clone(), String::from("❤️"));
    rig.settle();
    assert_eq!(ours_on(&rig), None, "the same one again takes it off");
    assert!(rig.hub.pending.is_empty());
    rig.finish();
}

#[test]
fn delete_for_me_takes_the_row_out_and_for_everyone_leaves_a_line() {
    let mut rig = Rig::demo();
    rig.hub.open_chat(String::from("group-asado"));
    rig.settle();
    let (ours, theirs) = ours_and_theirs(&rig);
    let count = rig.models.message_count();
    rig.hub.delete_message(theirs.clone(), true);
    assert!(
        rig.hub.pending.is_empty(),
        "theirs can't go for everyone: not even asked"
    );
    rig.hub.delete_message(theirs.clone(), false);
    rig.settle();
    assert!(row(&rig, &theirs).is_none());
    assert_eq!(rig.models.message_count(), count - 1);
    rig.hub.delete_message(ours.clone(), true);
    rig.settle();
    assert_eq!(row(&rig, &ours).expect("still there").kind, "deleted");
    assert_eq!(actions(&mut rig, &ours)["reply"], false);
    rig.finish();
}

#[test]
fn ctrl_up_and_down_walk_the_message_to_reply_to() {
    let mut rig = Rig::demo();
    rig.hub.open_chat(String::from("group-asado"));
    rig.settle();
    assert_eq!(
        rig.hub.step_reply(false),
        -1,
        "Ctrl+Down with no reply picks nothing"
    );
    let first = rig.hub.step_reply(true);
    assert!(first >= 0);
    let first_key = rig.hub.replying.clone().expect("replying");
    let second = rig.hub.step_reply(true);
    assert!(second > first, "Ctrl+Up again goes older");
    assert_ne!(rig.hub.replying.as_ref(), Some(&first_key));
    assert_eq!(rig.hub.step_reply(false), first, "Ctrl+Down comes back");
    assert_eq!(rig.hub.replying.as_ref(), Some(&first_key));
    assert_eq!(rig.hub.step_reply(false), -1);
    assert!(rig.hub.replying.is_none(), "past the newest: no reply");
    assert_eq!(rig.hub.replying_name, "");
    rig.finish();
}
