//! Find in this chat (#42).

use super::*;

const CHAT: &str = lunfa_core::fake::DEMO_EXAMPLE_CHAT;

fn in_chat() -> Rig {
    let mut rig = Rig::demo();
    rig.hub.open_chat(CHAT.into());
    rig.settle();
    rig
}

#[test]
fn find_shows_the_newest_hit_in_this_chat_and_steps_through_the_rest() {
    let mut rig = in_chat();
    rig.hub.find_in_chat(String::from("lago"));
    assert_eq!(rig.hub.find_state, "searching");
    rig.settle();
    assert_eq!(rig.hub.find_state, "found");
    let hits = rig.hub.find.hits.clone();
    assert!(hits.len() >= 2, "{}", hits.len());
    assert!(
        hits.iter().all(|h| h.chat.as_str() == CHAT),
        "only this chat"
    );
    assert!(
        rig.hub.find_position.starts_with("1 of "),
        "{}",
        rig.hub.find_position
    );
    assert!(rig.hub.find_older && !rig.hub.find_newer);
    assert!(rig.hub.timeline.position(&hits[0].message).is_some());

    rig.hub.find_step(true);
    rig.settle();
    assert!(
        rig.hub.find_position.starts_with("2 of "),
        "{}",
        rig.hub.find_position
    );
    assert!(rig.hub.find_newer);
    assert!(
        rig.hub.timeline.position(&hits[1].message).is_some(),
        "the timeline holds the older hit"
    );
    rig.hub.find_step(false);
    rig.hub.find_step(false);
    assert!(
        rig.hub.find_position.starts_with("1 of "),
        "stops at the newest"
    );

    rig.hub.find_in_chat(String::from("zzzqqq"));
    rig.settle();
    assert_eq!(rig.hub.find_state, "none");
    assert_eq!(rig.hub.find_position, "");
    rig.finish();
}

#[test]
fn another_chat_or_closing_the_bar_ends_the_find() {
    let mut rig = in_chat();
    rig.hub.find_in_chat(String::from("lago"));
    rig.settle();
    assert_eq!(rig.hub.find_state, "found");
    rig.hub.close_find();
    assert_eq!(rig.hub.find_state, "");
    rig.hub.find_in_chat(String::from("lago"));
    // The answer arrives after another chat opened: it's dropped.
    rig.hub
        .open_chat(lunfa_core::fake::DEMO_ATTACHMENT_CHAT.into());
    rig.settle();
    assert_eq!(rig.hub.find_state, "");
    assert_eq!(
        rig.hub.search_state, "",
        "the chat-list search is untouched"
    );
    assert!(rig.hub.pending.is_empty(), "{:?}", rig.hub.pending);
    rig.finish();
}

#[test]
fn stepping_past_the_first_page_asks_for_the_next() {
    let mut rig = in_chat();
    // The demo's chat repeats its lines: more than a page of hits.
    rig.hub.find_in_chat(String::from("lago"));
    rig.settle();
    let first = rig.hub.find.hits.len();
    assert!(rig.hub.find.next.is_some(), "more than a page");
    for _ in 1..first {
        rig.hub.find_step(true);
    }
    assert!(
        rig.hub.find_position.ends_with('+'),
        "{}",
        rig.hub.find_position
    );
    rig.hub.find_step(true);
    rig.settle();
    assert!(rig.hub.find.hits.len() > first);
    assert!(
        rig.hub
            .find_position
            .starts_with(&format!("{} of", first + 1))
    );
    rig.finish();
}

#[test]
fn the_shown_hit_marks_the_matching_word_and_no_other_bubble_does() {
    let mut rig = in_chat();
    rig.hub.find_in_chat(String::from("lago"));
    rig.settle();
    let hit = rig.hub.find.hits[0].message.as_str().to_owned();
    assert_eq!(rig.hub.find_key, hit);
    let styled = rig.hub.find_styled(hit.clone());
    assert!(
        styled.contains("background-color") && styled.contains(">Lago</span>"),
        "{styled}"
    );
    let other = rig.hub.find.hits[1].message.as_str().to_owned();
    assert_eq!(rig.hub.find_styled(other.clone()), "", "only the shown hit");
    rig.hub.find_step(true);
    rig.settle();
    assert_eq!(rig.hub.find_key, other, "the mark moves with the step");
    rig.hub.close_find();
    assert_eq!(rig.hub.find_key, "");
    assert_eq!(rig.hub.find_styled(hit), "");
    rig.finish();
}
