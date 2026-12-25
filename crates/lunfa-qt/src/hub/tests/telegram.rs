//! Import from Telegram (#87): the screen over the core's staged import.

use super::*;

fn rows(rig: &Rig) -> Vec<serde_json::Value> {
    serde_json::from_str(&rig.hub.telegram_chats).unwrap()
}

fn staged(rig: &mut Rig) {
    rig.hub.open_telegram();
    rig.settle();
    assert_eq!(rig.hub.telegram_state, "", "nothing staged: pick a folder");
    rig.hub.stage_telegram(String::from("demo:telegram"));
    assert_eq!(rig.hub.telegram_state, "reading");
    rig.settle();
    assert_eq!(
        rig.hub.telegram_state, "ready",
        "{}",
        rig.hub.telegram_problem
    );
}

#[test]
fn the_demo_export_shows_its_chats_with_the_phone_match_chosen() {
    let mut rig = Rig::demo();
    staged(&mut rig);
    let rows = rows(&rig);
    assert!(rows.len() >= 4, "{rows:?}");
    let by_phone = rows
        .iter()
        .find(|r| r["suggested_by"] == "same phone number")
        .expect("a phone match");
    assert_eq!(by_phone["to"], "signal");
    assert_eq!(by_phone["target"], by_phone["suggestion"]);
    assert!(!by_phone["target_name"].as_str().unwrap().is_empty());
    let by_name = rows
        .iter()
        .find(|r| r["suggested_by"] == "same name")
        .expect("a name match");
    assert_eq!(by_name["to"], "local", "a name alone isn't chosen");
    assert!(rig.hub.telegram_summary.contains("into Signal chats"));
    let targets: Vec<serde_json::Value> = serde_json::from_str(&rig.hub.telegram_targets).unwrap();
    assert!(!targets.is_empty());
    assert_eq!(rig.hub.last_error, "");
    rig.finish();
}

#[test]
fn a_choice_is_kept_and_shown_and_reopening_shows_it_again() {
    let mut rig = Rig::demo();
    staged(&mut rig);
    let by_name = rows(&rig)
        .into_iter()
        .find(|r| r["suggested_by"] == "same name")
        .unwrap();
    let key = by_name["key"].as_str().unwrap().to_owned();
    let chat = by_name["suggestion"].as_str().unwrap().to_owned();
    rig.hub
        .set_telegram_match(key.clone(), String::from("signal"), chat.clone());
    rig.settle();
    let row = |rig: &Rig| {
        rows(rig)
            .into_iter()
            .find(|r| r["key"] == key.as_str())
            .unwrap()
    };
    assert_eq!(row(&rig)["to"], "signal");
    assert_eq!(row(&rig)["target"], chat.as_str());
    rig.hub
        .set_telegram_match(key.clone(), String::from("skip"), String::new());
    rig.settle();
    assert_eq!(row(&rig)["to"], "skip");

    rig.hub.close_telegram();
    assert_eq!(rig.hub.telegram_chats, "[]");
    rig.hub.open_telegram();
    rig.settle();
    assert_eq!(rig.hub.telegram_state, "ready");
    assert_eq!(row(&rig)["to"], "skip", "the core kept it");
    rig.finish();
}

#[test]
fn a_gone_signal_chat_is_said_on_the_screen_not_the_error_bar() {
    let mut rig = Rig::demo();
    staged(&mut rig);
    let key = rows(&rig)[0]["key"].as_str().unwrap().to_owned();
    rig.hub
        .set_telegram_match(key, String::from("signal"), String::from("chat-nobody"));
    rig.settle();
    assert!(
        rig.hub.telegram_problem.contains("gone"),
        "{}",
        rig.hub.telegram_problem
    );
    assert_eq!(rig.hub.last_error, "");
    rig.finish();
}

#[test]
fn discarding_goes_back_to_picking_a_folder() {
    let mut rig = Rig::demo();
    staged(&mut rig);
    rig.hub.discard_telegram();
    assert_eq!(rig.hub.telegram_state, "");
    rig.settle();
    rig.hub.open_telegram();
    rig.settle();
    assert_eq!(rig.hub.telegram_state, "", "nothing staged any more");
    assert!(rig.hub.pending.is_empty(), "{:?}", rig.hub.pending);
    rig.finish();
}

#[test]
fn a_folder_without_an_export_says_what_to_pick() {
    let mut rig = Rig::demo();
    let dir = std::env::temp_dir().join(format!("lunfa-tg-none-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    rig.hub.open_telegram();
    rig.settle();
    rig.hub.stage_telegram(dir.to_string_lossy().into_owned());
    rig.settle();
    assert_eq!(rig.hub.telegram_state, "");
    assert!(
        rig.hub.telegram_problem.contains("result.json"),
        "{}",
        rig.hub.telegram_problem
    );
    let _ = std::fs::remove_dir_all(&dir);
    rig.finish();
}
