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
fn bulk_choices_change_many_rows_and_leave_the_rest() {
    let mut rig = Rig::demo();
    staged(&mut rig);
    let before = rows(&rig);
    let is_group = |r: &serde_json::Value| r["kind"] == "Group" || r["kind"] == "Channel";
    assert!(before.iter().any(is_group), "{before:?}");

    rig.hub.bulk_telegram(String::from("accept_suggestions"));
    rig.settle();
    let after = rows(&rig);
    for r in after.iter().filter(|r| r["suggestion"] != "") {
        assert_eq!(r["to"], "signal", "{r}");
        assert_eq!(r["target"], r["suggestion"], "{r}");
    }

    rig.hub.bulk_telegram(String::from("skip_groups"));
    rig.settle();
    let after = rows(&rig);
    assert!(
        after
            .iter()
            .filter(|r| is_group(r))
            .all(|r| r["to"] == "skip")
    );

    rig.hub.bulk_telegram(String::from("skip_unmatched"));
    rig.settle();
    let after = rows(&rig);
    assert!(after.iter().all(|r| r["to"] != "local"), "{after:?}");
    assert!(
        after.iter().any(|r| r["to"] == "signal"),
        "matched chats are kept"
    );

    rig.hub.bulk_telegram(String::from("no_such_action"));
    rig.settle();
    assert_eq!(rows(&rig), after);
    assert_eq!(rig.hub.last_error, "");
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

#[test]
fn importing_saves_the_chats_and_settings_lists_and_removes_it() {
    let mut rig = Rig::demo();
    staged(&mut rig);
    rig.hub.commit_telegram();
    assert_eq!(rig.hub.telegram_state, "importing");
    rig.settle();
    assert_eq!(
        rig.hub.telegram_state, "done",
        "{}",
        rig.hub.telegram_problem
    );
    assert!(
        rig.hub.telegram_done_text.starts_with("Imported "),
        "{}",
        rig.hub.telegram_done_text
    );
    // A Lunfa-only chat came in: it reads only.
    let local = rig
        .hub
        .chats
        .all_ids()
        .into_iter()
        .find(|id| rig.hub.chats.get(id).is_some_and(|c| c.local_only))
        .expect("a Lunfa-only chat");
    rig.hub.open_chat(local.as_str().to_owned());
    rig.settle();
    assert_eq!(rig.hub.current_chat_gate, "imported");

    rig.hub.list_telegram_imports();
    rig.settle();
    let imports: Vec<serde_json::Value> = serde_json::from_str(&rig.hub.telegram_imports).unwrap();
    assert_eq!(imports.len(), 1, "{imports:?}");
    let batch = imports[0]["batch"].as_str().unwrap().to_owned();
    rig.hub.remove_telegram_import(batch);
    rig.settle();
    assert_eq!(rig.hub.telegram_imports, "[]");
    assert!(
        rig.hub.chats.get(&local).is_none(),
        "the Lunfa-only chat went with it"
    );
    assert_eq!(rig.hub.last_error, "");
    rig.finish();
}

#[test]
fn imported_messages_offer_no_reply_react_or_delete() {
    let mut rig = Rig::demo();
    staged(&mut rig);
    rig.hub.commit_telegram();
    rig.settle();
    rig.hub.open_chat(String::from("chat-sofia"));
    rig.settle();
    let imported = rig
        .hub
        .timeline
        .messages()
        .find(|m| m.extras.imported_from.is_some())
        .map(|m| m.id.as_str().to_owned())
        .expect("Sofía's Telegram messages are in her chat");
    let actions: serde_json::Value =
        serde_json::from_str(&rig.hub.message_actions(imported)).unwrap();
    assert_eq!(actions["reply"], false);
    assert_eq!(actions["react"], false);
    assert_eq!(actions["delete"], false);
    rig.finish();
}

#[test]
fn stopping_an_import_goes_back_to_the_choices_and_a_late_stop_changes_nothing() {
    let mut rig = Rig::demo();
    staged(&mut rig);
    rig.hub.commit_telegram();
    rig.hub.cancel_telegram();
    assert_eq!(rig.hub.telegram_state, "cancelling");
    let commit = rig
        .hub
        .pending
        .iter()
        .find(|(_, p)| matches!(p, Pending::TelegramCommit))
        .map(|(id, _)| *id)
        .expect("the save is waiting");
    // The core undid the save: the choices show again, with no problem.
    rig.hub
        .pending
        .retain(|_, p| !matches!(p, Pending::TelegramCancel));
    rig.hub.apply(Event::Error {
        request_id: Some(commit),
        code: ErrorCode::Cancelled,
        message: String::from("cancelled"),
    });
    assert_eq!(rig.hub.telegram_state, "ready");
    assert_eq!(rig.hub.telegram_problem, "");
    assert_eq!(rig.hub.last_error, "");
    assert!(!rows(&rig).is_empty(), "the staged chats are still there");
    rig.settle();
    rig.finish();

    // In the demo the save is quick: a stop either undoes it or comes after it ended,
    // and then the save's answer wins, quietly.
    let mut rig = Rig::demo();
    staged(&mut rig);
    rig.hub.commit_telegram();
    rig.hub.cancel_telegram();
    rig.settle();
    assert!(
        rig.hub.telegram_state == "done" || rig.hub.telegram_state == "ready",
        "{}",
        rig.hub.telegram_state
    );
    assert_eq!(rig.hub.telegram_problem, "");
    assert_eq!(rig.hub.last_error, "");
    rig.finish();
}

#[test]
fn stop_does_nothing_unless_an_import_is_saving() {
    let mut rig = Rig::demo();
    staged(&mut rig);
    rig.hub.cancel_telegram();
    assert_eq!(rig.hub.telegram_state, "ready");
    assert!(
        !rig.hub
            .pending
            .values()
            .any(|p| matches!(p, Pending::TelegramCancel)),
        "nothing sent"
    );
    rig.finish();
}

#[test]
fn a_saved_chat_moves_into_a_signal_chat_and_its_own_chat_goes() {
    let mut rig = Rig::demo();
    staged(&mut rig);
    rig.hub.commit_telegram();
    rig.settle();
    assert_eq!(rig.hub.telegram_state, "done");
    rig.hub.close_telegram();
    rig.hub.list_telegram_imports();
    rig.settle();
    let imports: Vec<serde_json::Value> = serde_json::from_str(&rig.hub.telegram_imports).unwrap();
    let batch = imports[0]["batch"].as_str().unwrap().to_owned();
    let chats = imports[0]["chats"].as_array().unwrap();
    let local = chats
        .iter()
        .find(|c| c["local"] == true && c["kind"] == "Person")
        .unwrap_or_else(|| panic!("a person in a Lunfa-only chat: {chats:?}"));
    assert_eq!(local["place"], "In a Lunfa-only chat");
    let key = local["key"].as_str().unwrap().to_owned();
    let own = ChatId::try_from(local["chat"].as_str().unwrap().to_owned()).unwrap();
    assert!(rig.hub.chats.get(&own).is_some());
    // Settings' picker offers Signal chats, not the Lunfa-only ones.
    let targets: Vec<serde_json::Value> = serde_json::from_str(&rig.hub.telegram_targets).unwrap();
    assert!(
        targets
            .iter()
            .any(|t| t["chat"] == own.as_str() && t["local"] == true)
    );

    rig.hub
        .rematch_telegram_chat(batch, key.clone(), "signal".into(), "chat-martin".into());
    rig.settle();
    assert_eq!(rig.hub.last_error, "");
    assert!(
        rig.hub.chats.get(&own).is_none(),
        "its own chat emptied and went"
    );
    let imports: Vec<serde_json::Value> = serde_json::from_str(&rig.hub.telegram_imports).unwrap();
    let moved = imports[0]["chats"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == key.as_str())
        .expect("still listed");
    assert_eq!(moved["chat"], "chat-martin");
    assert_eq!(moved["local"], false);
    assert!(
        moved["place"].as_str().unwrap().starts_with("In "),
        "{moved}"
    );
    rig.finish();
}

#[test]
fn a_message_request_is_never_offered_as_a_target() {
    let mut rig = Rig::demo();
    staged(&mut rig);
    let targets: Vec<serde_json::Value> = serde_json::from_str(&rig.hub.telegram_targets).unwrap();
    assert!(!targets.is_empty());
    assert!(
        targets.iter().all(|t| t["chat"] != "chat-request-diego"),
        "{targets:?}"
    );
    rig.finish();
}
