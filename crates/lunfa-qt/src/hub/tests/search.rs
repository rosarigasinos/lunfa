//! Message search (#42).

use super::*;

fn hits(rig: &Rig) -> Vec<serde_json::Value> {
    serde_json::from_str(&rig.hub.search_hits).unwrap()
}

#[test]
fn typing_two_letters_finds_messages_with_bold_matches() {
    let mut rig = Rig::demo();
    rig.hub.search_messages(String::from("a"), String::new());
    assert_eq!(rig.hub.search_state, "", "one letter waits");
    rig.hub
        .search_messages(String::from("asado"), String::new());
    assert_eq!(rig.hub.search_state, "searching");
    rig.settle();
    assert_eq!(rig.hub.search_state, "found");
    let found = hits(&rig);
    assert!(!found.is_empty());
    let snippet = found[0]["snippet"].as_str().unwrap();
    assert!(snippet.contains("<b>"), "{snippet}");
    rig.hub
        .search_messages(String::from("zzzqqq"), String::new());
    rig.settle();
    assert_eq!(rig.hub.search_state, "none");
    rig.hub.search_messages(String::new(), String::new());
    assert_eq!(rig.hub.search_state, "", "cleared");
    assert!(hits(&rig).is_empty());
    rig.finish();
}

#[test]
fn only_the_latest_answer_counts() {
    let mut rig = Rig::demo();
    rig.hub
        .search_messages(String::from("zzzqqq"), String::new());
    rig.hub
        .search_messages(String::from("asado"), String::new());
    rig.settle();
    assert_eq!(
        rig.hub.search_state, "found",
        "the older empty answer was dropped"
    );
    assert!(rig.hub.pending.is_empty(), "{:?}", rig.hub.pending);
    rig.finish();
}

#[test]
fn a_hit_opens_its_chat_at_the_message() {
    let mut rig = Rig::demo();
    rig.hub
        .search_messages(String::from("asado"), String::new());
    rig.settle();
    let want = rig.hub.search.hits.first().cloned().unwrap();
    rig.hub.open_search_hit(0);
    rig.settle();
    assert_eq!(rig.hub.current_chat_id, want.chat.as_str());
    assert!(
        rig.hub.timeline.position(&want.message).is_some(),
        "the hit is loaded"
    );
    assert!(rig.hub.open_at.is_none());
    assert_eq!(rig.hub.last_error, "");
    rig.finish();
}
