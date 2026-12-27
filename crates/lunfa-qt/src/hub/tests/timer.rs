//! Disappearing messages (#38): the header's timer, the menu, the notice and the ⏱.

use super::*;

const WEEK: i32 = 7 * 24 * 3600;

fn ana() -> Rig {
    let mut rig = Rig::demo();
    rig.hub.open_chat(DEMO_EXAMPLE_CHAT.to_owned());
    rig.settle();
    rig
}

#[test]
fn setting_a_timer_shows_in_the_header_and_as_a_notice() {
    let mut rig = ana();
    assert_eq!(rig.hub.current_chat_timer, 0);
    assert_eq!(rig.hub.current_chat_timer_text, "");
    rig.hub.set_chat_timer(WEEK);
    rig.settle();
    assert_eq!(rig.hub.current_chat_timer, WEEK);
    assert_eq!(rig.hub.current_chat_timer_text, "1 week");
    let notice = rig.models.newest();
    assert_eq!(notice.kind, "timer");
    assert_eq!(notice.text, "You set disappearing messages to 1 week");
    assert_eq!(rig.hub.last_error, "");
    assert!(rig.hub.pending.is_empty(), "the answer was taken");

    rig.hub.send_text("se borra".to_owned());
    rig.settle();
    let sent = rig.models.newest();
    assert!(
        sent.extras.contains("\"disappears\":true"),
        "{}",
        sent.extras
    );

    rig.hub.set_chat_timer(0);
    rig.settle();
    assert_eq!(rig.hub.current_chat_timer, 0);
    assert_eq!(rig.hub.current_chat_timer_text, "");
    let notice = rig.models.newest();
    assert_eq!(notice.text, "You turned off disappearing messages");
    assert!(
        !notice.extras.contains("disappears"),
        "a notice has no timer of its own"
    );
    rig.finish();
}

#[test]
fn picking_the_timer_already_set_sends_nothing() {
    let mut rig = ana();
    rig.hub.set_chat_timer(0);
    assert!(rig.hub.pending.is_empty());
    rig.hub.set_chat_timer(-5);
    assert!(
        rig.hub.pending.is_empty(),
        "out of range is off, already off"
    );
    rig.finish();
}

#[test]
fn a_groups_timer_changes_too() {
    let mut rig = Rig::demo();
    rig.hub.open_chat(String::from("group-asado"));
    rig.settle();
    rig.hub.set_chat_timer(WEEK);
    rig.settle();
    assert_eq!(rig.hub.last_error, "");
    assert_eq!(rig.hub.current_chat_timer, WEEK);
    rig.finish();
}

#[test]
fn only_admins_are_told_why_they_can_t() {
    assert_eq!(
        crate::hub::timer::timer_failure_text(
            lunfa_core::ErrorCode::NotAllowed,
            "only the group's admins can change its disappearing-message timer"
        ),
        "Only the group's admins can change disappearing messages."
    );
}

#[test]
fn the_menu_offers_off_then_30_seconds_to_4_weeks() {
    let choices: Vec<serde_json::Value> =
        serde_json::from_str(&crate::hub::timer::timer_choices()).unwrap();
    let labels: Vec<&str> = choices
        .iter()
        .map(|c| c["label"].as_str().unwrap())
        .collect();
    assert_eq!(
        labels,
        [
            "Off",
            "30 seconds",
            "5 minutes",
            "1 hour",
            "8 hours",
            "1 day",
            "1 week",
            "4 weeks"
        ]
    );
    assert_eq!(choices[0]["seconds"], 0);
    assert_eq!(choices[7]["seconds"], 4 * WEEK);
}
