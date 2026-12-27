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

#[test]
fn from_a_person_finds_only_what_they_sent_with_or_without_words() {
    let mut rig = Rig::demo();
    let people: Vec<serde_json::Value> =
        serde_json::from_str(&rig.hub.search_people(String::from("an"))).unwrap();
    let ana = people
        .iter()
        .find(|p| p["chat"] == "chat-ana")
        .expect("Ana is offered");
    assert_eq!(ana["title"], "Ana");
    assert!(
        people
            .iter()
            .all(|p| p["title"].as_str().unwrap().to_lowercase().contains("an")),
        "{people:?}"
    );
    rig.hub.set_search_sender(String::from("chat-ana"));
    assert_eq!(rig.hub.search_sender, "Ana");
    assert_eq!(rig.hub.search_state, "searching", "a person alone searches");
    rig.settle();
    assert_eq!(rig.hub.search_state, "found");
    assert!(
        rig.hub
            .search
            .hits
            .iter()
            .all(|h| h.chat.as_str() == "chat-ana" && !h.from_me),
        "{:?}",
        rig.hub.search.hits
    );
    rig.hub
        .search_messages(String::from("zzzqqq"), String::new());
    assert_eq!(
        rig.hub.search_sender, "Ana",
        "the filter stays as words change"
    );
    rig.settle();
    assert_eq!(rig.hub.search_state, "none");
    rig.hub.clear_search_filters();
    rig.hub.search_messages(String::new(), String::new());
    assert_eq!(rig.hub.search_sender, "");
    assert_eq!(rig.hub.search_state, "", "nothing left to search for");
    rig.finish();
}

#[test]
fn a_group_or_an_unknown_chat_is_no_person() {
    let mut rig = Rig::demo();
    let people = rig.hub.search_people(String::new());
    assert!(!people.contains("group-asado"), "{people}");
    rig.hub.set_search_sender(String::from("group-asado"));
    rig.hub.set_search_sender(String::from("chat-nobody"));
    assert_eq!(rig.hub.search_sender, "");
    assert_eq!(rig.hub.search_state, "");
    rig.finish();
}

#[test]
fn a_date_range_keeps_hits_inside_it() {
    let mut rig = Rig::demo();
    let now = rig.hub.clock.now_ms();
    let week_ago = now - 7 * 24 * 60 * 60 * 1000;
    rig.hub
        .search_messages(String::from("asado"), String::new());
    rig.settle();
    let all = rig.hub.search.hits.len();
    rig.hub.set_search_dates(String::from("week"));
    assert_eq!(rig.hub.search_dates, "week");
    rig.settle();
    assert!(
        rig.hub.search.hits.iter().all(|h| h.sent_at_ms >= week_ago),
        "{:?}",
        rig.hub.search.hits
    );
    rig.hub.set_search_dates(String::from("older"));
    rig.settle();
    assert!(
        rig.hub
            .search
            .hits
            .iter()
            .all(|h| h.sent_at_ms <= now - 365 * 24 * 60 * 60 * 1000)
    );
    rig.hub.set_search_dates(String::from("someday"));
    assert_eq!(
        rig.hub.search_dates, "older",
        "an unknown range changes nothing"
    );
    rig.hub.set_search_dates(String::new());
    rig.settle();
    assert_eq!(rig.hub.search_dates, "");
    assert_eq!(rig.hub.search.hits.len(), all, "any time again");
    rig.finish();
}
