use super::*;
use lunfa_core::{DEMO_SCHEDULED, DEMO_STATIC_NOW_MS, ScheduleId, ScheduleState, ScheduledSend};

const CHAT: &str = "chat-ana";

fn open_ana() -> Rig {
    let mut rig = Rig::demo();
    rig.hub.open_chat(CHAT.to_owned());
    rig.settle();
    rig
}

fn keys(rig: &Rig) -> Vec<String> {
    let rows: serde_json::Value = serde_json::from_str(&rig.hub.chat_scheduled).unwrap_or_default();
    rows.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|r| r["key"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn the_dialog_offers_presets_and_thirty_days() {
    let mut rig = open_ana();
    let options: serde_json::Value =
        serde_json::from_str(&rig.hub.schedule_options()).unwrap_or_default();
    let labels: Vec<&str> = options["presets"]
        .as_array()
        .map(|a| a.iter().filter_map(|p| p["label"].as_str()).collect())
        .unwrap_or_default();
    // 13:00 local: an hour from now, tonight and tomorrow morning.
    assert_eq!(labels, ["In 1 hour", "Tonight, 20:00", "Tomorrow, 09:00"]);
    assert_eq!(options["presets"][0]["hour"], 14);
    let days = options["days"].as_array().map(Vec::len).unwrap_or(0);
    assert_eq!(days, 30);
    assert_eq!(options["days"][0]["label"], "Today");
    assert_eq!(options["days"][1]["label"], "Tomorrow");
    rig.finish();
}

#[test]
fn the_open_chat_shows_its_schedules() {
    let rig = open_ana();
    assert_eq!(rig.hub.chat_scheduled_count, 2);
    assert_eq!(rig.hub.chat_scheduled_attention, 0);
    assert_eq!(keys(&rig).first().map(String::as_str), Some(DEMO_SCHEDULED));
    rig.finish();
}

#[test]
fn scheduling_adds_one_and_refuses_a_time_too_soon() {
    let mut rig = open_ana();
    let today = "2026-12-06";
    // 13:00 local now: 13:00 is not ahead.
    assert!(!rig.hub.schedule_send("Hola".into(), today.into(), 13, 0));
    assert!(
        rig.hub.last_error.contains("a minute from now"),
        "{}",
        rig.hub.last_error
    );
    assert!(
        !rig.hub
            .schedule_send("Hola".into(), "not a day".into(), 20, 0)
    );
    assert!(!rig.hub.schedule_send("   ".into(), today.into(), 20, 0));
    rig.hub.last_error.clear();
    // The core checks against the real clock, the hub against the demo's: go far ahead.
    assert!(
        rig.hub
            .schedule_send("Hola".into(), "2099-01-01".into(), 20, 0)
    );
    rig.settle();
    assert_eq!(rig.hub.last_error, "");
    assert_eq!(rig.hub.chat_scheduled_count, 3);
    let rows: serde_json::Value = serde_json::from_str(&rig.hub.chat_scheduled).unwrap_or_default();
    assert_eq!(rows[2]["text"], "Hola", "earliest first");
    assert_eq!(rows[2]["when"], "Thu 1 Jan 2099, 20:00");
    rig.finish();
}

#[test]
fn edit_send_now_and_delete_change_the_list() {
    let mut rig = open_ana();
    let fields: serde_json::Value =
        serde_json::from_str(&rig.hub.scheduled_fields(DEMO_SCHEDULED.into())).unwrap_or_default();
    assert!(fields["text"].as_str().is_some_and(|t| !t.is_empty()));
    let date = fields["date"].as_str().unwrap_or_default().to_owned();
    assert!(
        rig.hub
            .edit_scheduled(DEMO_SCHEDULED.into(), "Nuevo".into(), date, 9, 30)
    );
    rig.settle();
    let fields: serde_json::Value =
        serde_json::from_str(&rig.hub.scheduled_fields(DEMO_SCHEDULED.into())).unwrap_or_default();
    assert_eq!(fields["text"], "Nuevo");
    assert_eq!(
        (fields["hour"].as_i64(), fields["minute"].as_i64()),
        (Some(9), Some(30))
    );

    rig.hub.cancel_scheduled(DEMO_SCHEDULED.into());
    rig.settle();
    assert_eq!(rig.hub.chat_scheduled_count, 1);
    assert!(!keys(&rig).contains(&DEMO_SCHEDULED.to_owned()));

    let before = rig.models.message_count();
    let last = keys(&rig).remove(0);
    rig.hub.send_scheduled_now(last);
    rig.settle();
    assert_eq!(rig.hub.last_error, "");
    assert_eq!(rig.hub.chat_scheduled_count, 0);
    assert_eq!(
        rig.models.message_count(),
        before + 1,
        "sent now shows in the chat"
    );
    assert_eq!(rig.hub.last_error, "");
    rig.finish();
}

fn with_missed() -> FakeBackend {
    FakeBackend::demo_static().with_scheduled(vec![ScheduledSend {
        id: ScheduleId::try_from("missed-1").unwrap(),
        chat: ChatId::try_from(CHAT).unwrap(),
        text: String::from("Feliz cumple"),
        files: Vec::new(),
        quote: None,
        send_at_ms: DEMO_STATIC_NOW_MS - 3_600_000,
        state: ScheduleState::Missed,
    }])
}

#[test]
fn a_missed_schedule_is_reported_once_and_marked() {
    let mut rig = rig(with_missed, None);
    rig.hub.refresh();
    rig.settle();
    assert!(
        rig.hub.last_error.contains("to Ana wasn't sent"),
        "{}",
        rig.hub.last_error
    );
    rig.hub.last_error.clear();
    // Every chat list asks again; it is not told twice.
    rig.hub.refresh();
    rig.settle();
    assert_eq!(rig.hub.last_error, "");
    rig.hub.open_chat(CHAT.to_owned());
    rig.settle();
    assert_eq!(rig.hub.chat_scheduled_count, 1);
    assert_eq!(rig.hub.chat_scheduled_attention, 1);
    let rows: serde_json::Value = serde_json::from_str(&rig.hub.chat_scheduled).unwrap_or_default();
    assert_eq!(rows[0]["state"], "missed");
    rig.finish();
}

#[test]
fn picked_files_are_scheduled_with_an_empty_caption_and_listed() {
    let mut rig = open_ana();
    // A file URL as the file dialog gives it, on Windows too (`file:///C:/...`).
    let (dir, url) = super::files::temp_file("plan.pdf", 2048);
    rig.hub.add_files(url);
    assert!(
        rig.hub
            .schedule_send(String::new(), "2099-01-01".into(), 20, 0),
        "files alone are enough"
    );
    assert_eq!(rig.hub.picked_files, "[]", "the composer is free at once");
    rig.settle();
    assert_eq!(rig.hub.last_error, "");
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(&rig.hub.chat_scheduled).unwrap_or_default();
    let row = rows
        .iter()
        .find(|r| r["files"] != "")
        .unwrap_or_else(|| panic!("no row with files: {rows:?}"));
    assert_eq!(row["files"], "📎 plan.pdf · 2.0 KB");
    assert_eq!(row["text"], "");
    // The caption may stay empty in an edit: there are files to send.
    let key = row["key"].as_str().unwrap().to_owned();
    assert!(
        rig.hub
            .edit_scheduled(key, String::new(), "2099-01-02".into(), 9, 0)
    );
    rig.settle();
    assert_eq!(rig.hub.last_error, "");
    let _ = std::fs::remove_dir_all(dir);
    rig.finish();
}

#[test]
fn a_view_once_photo_is_not_scheduled() {
    let mut rig = open_ana();
    let (dir, url) = super::files::temp_file("beach.jpg", 2048);
    rig.hub.add_files(url);
    rig.hub.set_view_once(true);
    assert!(
        rig.hub.picked_once,
        "a photo in a one-to-one chat can go view-once"
    );
    assert!(
        !rig.hub
            .schedule_send(String::new(), "2099-01-01".into(), 20, 0)
    );
    assert!(
        rig.hub.last_error.contains("view-once"),
        "{}",
        rig.hub.last_error
    );
    assert_ne!(rig.hub.picked_files, "[]", "the photo stays picked");
    rig.hub.set_view_once(false);
    assert!(
        rig.hub
            .schedule_send(String::new(), "2099-01-01".into(), 20, 0),
        "with view-once off it goes as a kept photo"
    );
    rig.settle();
    let _ = std::fs::remove_dir_all(dir);
    rig.finish();
}

#[test]
fn schedules_say_they_are_paused_while_unlinked() {
    let mut rig = open_ana();
    let problems = |rig: &Rig| -> Vec<String> {
        let rows: serde_json::Value = serde_json::from_str(&rig.hub.chat_scheduled).unwrap();
        rows.as_array()
            .unwrap()
            .iter()
            .map(|r| r["problem"].as_str().unwrap_or_default().to_owned())
            .collect()
    };
    assert!(problems(&rig).iter().all(String::is_empty));
    rig.hub.apply_events(vec![Event::ConnectionState {
        request_id: None,
        account: Rig::account(),
        state: ConnectionState::Unlinked,
    }]);
    assert!(
        problems(&rig).iter().all(|p| p.starts_with("Paused until")),
        "{:?}",
        problems(&rig)
    );
    assert_eq!(rig.hub.current_chat_gate, "unlinked");
    rig.finish();
}
