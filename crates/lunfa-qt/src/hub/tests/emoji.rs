//! The composer's emoji picker: tabs, search and the recent emoji.

use super::*;

fn sections(rig: &mut Rig) -> Vec<serde_json::Value> {
    serde_json::from_str(&rig.hub.emoji_sections()).expect("JSON")
}

#[test]
fn the_tabs_start_with_the_recent_ones_once_something_is_picked() {
    let mut rig = Rig::demo();
    let saved = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::clone(&saved);
    rig.hub.on_settings_changed(Box::new(move |change| {
        if let Change::RecentEmoji(recent) = change {
            log.borrow_mut().push(recent);
        }
    }));

    let first = sections(&mut rig);
    assert_eq!(
        first[0]["id"], "smileys",
        "nothing picked yet: no recent tab"
    );
    assert!(
        first
            .iter()
            .all(|s| !s["emoji"].as_array().unwrap().is_empty())
    );

    rig.hub.emoji_used("🧉".into());
    rig.hub.emoji_used("👍".into());
    rig.hub.emoji_used("🧉".into());
    rig.hub.emoji_used("not an emoji".into());
    let now = sections(&mut rig);
    assert_eq!(now[0]["id"], "recent");
    assert_eq!(now[0]["emoji"], serde_json::json!(["🧉", "👍"]));
    assert_eq!(now.len(), first.len() + 1);
    assert_eq!(
        saved.borrow().last(),
        Some(&vec!["🧉".to_owned(), "👍".to_owned()]),
        "each pick is saved; text that isn't an emoji is not"
    );
    assert_eq!(saved.borrow().len(), 3);
    rig.finish();
}

#[test]
fn saved_recent_emoji_come_back_without_unknown_ones() {
    let mut rig = Rig::demo();
    rig.hub
        .set_recent_emoji_saved(vec!["😂".into(), "<b>".into(), "❤️".into()]);
    let tabs = sections(&mut rig);
    assert_eq!(tabs[0]["emoji"], serde_json::json!(["😂", "❤️"]));
    rig.finish();
}

#[test]
fn search_finds_by_words() {
    let mut rig = Rig::demo();
    let found: Vec<String> =
        serde_json::from_str(&rig.hub.emoji_matches("thumbs up".into())).expect("JSON");
    assert_eq!(found, ["👍"]);
    assert_eq!(rig.hub.emoji_matches(String::new()), "[]");
    rig.finish();
}
