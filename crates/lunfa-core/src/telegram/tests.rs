//! Made-up exports only: never a real person's data.

use proptest::prelude::*;

use super::*;

/// A full account export ("Export Telegram data", JSON) with one of each kind of chat.
const FULL: &str = r#"{
  "about": "Here is the data you requested.",
  "personal_information": {
    "user_id": 1000, "first_name": "Yo", "last_name": "Mismo",
    "phone_number": "+54 9 11 0000 0000"
  },
  "contacts": {"about": "", "list": [
    {"first_name": "Ana", "last_name": "Prueba", "phone_number": "+31 6 0000 0001",
     "date": "2020-01-01T00:00:00", "date_unixtime": "1577836800"},
    {"first_name": "Sin", "last_name": "", "phone_number": ""}
  ]},
  "chats": {"about": "", "list": [
    {"name": "Ana Prueba", "type": "personal_chat", "id": 2001, "messages": [
      {"id": 2, "type": "message", "date": "2021-03-04T05:06:08", "date_unixtime": "1614834368",
       "from": "Yo Mismo", "from_id": "user1000", "reply_to_message_id": 1,
       "text": ["¿Vamos al ", {"type": "bold", "text": "asado"}, "?"],
       "text_entities": []},
      {"id": 1, "type": "message", "date": "2021-03-04T05:06:07", "date_unixtime": "1614834367",
       "edited": "2021-03-04T05:10:00", "edited_unixtime": "1614834600",
       "from": "Ana Prueba", "from_id": "user2001", "text": "hola"},
      {"id": 3, "type": "message", "date_unixtime": "1614834400", "from": "Ana Prueba",
       "from_id": "user2001", "photo": "photos/photo_1@04-03-2021_05-06-40.jpg",
       "photo_file_size": 1234, "width": 800, "height": 600, "text": ""},
      {"id": 4, "type": "message", "date_unixtime": "1614834500", "from": "Ana Prueba",
       "from_id": "user2001", "file": "voice_messages/audio_1.ogg",
       "media_type": "voice_message", "mime_type": "audio/ogg", "duration_seconds": 3,
       "text": ""},
      {"id": 5, "type": "message", "date_unixtime": "1614834600", "from": "Ana Prueba",
       "from_id": "user2001", "file": "stickers/sticker.webp", "media_type": "sticker",
       "sticker_emoji": "🔥", "text": ""},
      {"id": 6, "type": "message", "date_unixtime": "1614834700", "from": "Ana Prueba",
       "from_id": "user2001",
       "file": "(File not included. Change data exporting settings to download.)",
       "file_name": "plan.pdf", "mime_type": "application/pdf", "text": "el plan"},
      {"id": 7, "type": "message", "date_unixtime": "1614834800", "from": "Ana Prueba",
       "from_id": "user2001", "poll": {"question": "¿?"}, "text": ""},
      {"id": "eight", "type": "message", "date_unixtime": "1614834900", "text": "bad id"},
      {"id": 9, "type": "service", "date_unixtime": "1614835000", "actor": "Ana Prueba",
       "actor_id": "user2001", "action": "phone_call", "duration_seconds": 60, "text": ""}
    ]},
    {"name": "Familia", "type": "private_supergroup", "id": 3001, "messages": [
      {"id": 10, "type": "service", "date_unixtime": "1600000000", "actor": "Ana Prueba",
       "actor_id": "user2001", "action": "invite_members", "members": ["Yo Mismo"],
       "text": ""},
      {"id": 11, "type": "message", "date_unixtime": "1600000100", "from": "Tío",
       "from_id": "user4001", "forwarded_from": "Diario", "text": "mirá esto"}
    ]},
    {"type": "saved_messages", "id": 1000, "messages": [
      {"id": 12, "type": "message", "date_unixtime": "1600000200", "from": "Yo Mismo",
       "from_id": "user1000", "file": "../../etc/passwd", "file_name": "passwd",
       "text": "nota"}
    ]},
    {"name": "Noticias", "type": "public_channel", "id": 5001, "messages": []},
    {"name": "no id", "type": "personal_chat", "messages": []}
  ]}
}"#;

fn full() -> TelegramExport {
    parse_export(FULL.as_bytes()).unwrap()
}

#[test]
fn the_account_and_its_contacts_are_read_for_matching() {
    let export = full();
    let me = export.me.unwrap();
    assert_eq!(me.telegram_id, Some(1000));
    assert_eq!(me.name, "Yo Mismo");
    assert_eq!(me.phone.as_deref(), Some("+5491100000000"));
    assert_eq!(export.contacts.len(), 2);
    assert_eq!(export.contacts[0].phone.as_deref(), Some("+31600000001"));
    assert_eq!(export.contacts[1].phone, None, "no digits, no number");
    assert_eq!(export.contacts[1].name, "Sin");
}

#[test]
fn chats_keep_their_kind_and_a_chat_with_no_id_is_left_out() {
    assert_eq!(full().skipped_chats, 1);
    let kinds: Vec<_> = full()
        .chats
        .iter()
        .map(|c| (c.telegram_id, c.kind, c.name.clone()))
        .collect();
    assert_eq!(
        kinds,
        vec![
            (2001, TelegramChatKind::Personal, "Ana Prueba".to_owned()),
            (3001, TelegramChatKind::Group, "Familia".to_owned()),
            (1000, TelegramChatKind::Saved, String::new()),
            (5001, TelegramChatKind::Channel, "Noticias".to_owned()),
        ]
    );
}

#[test]
fn messages_come_oldest_first_with_text_joined_and_ours_marked() {
    let export = full();
    let ana = &export.chats[0];
    let ids: Vec<i64> = ana.messages.iter().map(|m| m.telegram_id).collect();
    assert_eq!(ids, vec![1, 2, 3, 4, 5, 6, 9]);
    // A poll (nothing to show) and a message with a broken id are skipped, and counted.
    assert_eq!(ana.skipped, 2);

    let hola = &ana.messages[0];
    assert_eq!(hola.body, "hola");
    assert!(!hola.from_me);
    assert_eq!(hola.sender_name.as_deref(), Some("Ana Prueba"));
    assert_eq!(hola.sent_at_ms, 1_614_834_367_000);
    assert_eq!(hola.edited_at_ms, Some(1_614_834_600_000));

    let ours = &ana.messages[1];
    assert_eq!(ours.body, "¿Vamos al asado?");
    assert!(ours.from_me);
    assert_eq!(ours.reply_to, Some(1));
    assert_eq!(ours.kind, MessageKind::Text);
}

#[test]
fn media_files_and_service_lines_become_lunfa_kinds() {
    let export = full();
    let ana = &export.chats[0].messages;

    let photo = ana[2].file.as_ref().unwrap();
    assert_eq!(
        photo.path.as_deref(),
        Some(Path::new("photos/photo_1@04-03-2021_05-06-40.jpg"))
    );
    assert_eq!(photo.content_type, "image/jpeg");
    assert_eq!(
        (photo.width, photo.height, photo.size_bytes),
        (Some(800), Some(600), 1234)
    );
    assert_eq!(photo.file_name, None);

    let voice = ana[3].file.as_ref().unwrap();
    assert!(voice.voice_note);
    assert_eq!(voice.content_type, "audio/ogg");
    assert_eq!(voice.file_name, None);

    assert_eq!(ana[4].kind, MessageKind::Sticker);
    assert_eq!(ana[4].body, "🔥");

    // Left out of the export: listed, with no path.
    let plan = ana[5].file.as_ref().unwrap();
    assert_eq!(plan.path, None);
    assert_eq!(plan.file_name.as_deref(), Some("plan.pdf"));
    assert_eq!(plan.content_type, "application/pdf");

    assert_eq!(ana[6].kind, MessageKind::Call);
    assert_eq!(ana[6].body, "Call, 1 min");

    let family = &export.chats[1].messages;
    assert_eq!(family[0].kind, MessageKind::GroupUpdate);
    assert_eq!(family[0].body, "Ana Prueba added Yo Mismo");
    assert_eq!(family[1].forwarded_from.as_deref(), Some("Diario"));
}

#[test]
fn saved_messages_are_ours_and_a_path_out_of_the_export_is_dropped() {
    let export = full();
    let note = &export.chats[2].messages[0];
    assert!(note.from_me);
    let file = note.file.as_ref().unwrap();
    assert_eq!(file.path, None, "../ never leaves the export folder");
    for bad in ["/etc/passwd", "photos/../../x", "", "./x"] {
        assert_eq!(inside(bad), None, "{bad:?}");
    }
    assert_eq!(
        inside("files/a b.pdf"),
        Some(PathBuf::from("files/a b.pdf"))
    );
}

#[test]
fn a_message_becomes_an_app_database_row_with_a_stable_id() {
    let export = full();
    let ana = &export.chats[0];
    let row = ana.messages[2].to_new_message(
        ana,
        ChatId::try_from("aci:ana").unwrap(),
        RecipientId::try_from("aci:ana").unwrap(),
    );
    assert_eq!(row.id.as_str(), "tg:1000:2001:3");
    assert_eq!(row.body, None);
    assert_eq!(row.sent_at_ms, 1_614_834_400_000);
    assert_eq!(row.attachments.len(), 1);
    assert_eq!(row.attachments[0].state, AttachmentState::NotDownloaded);
    assert_eq!(row.attachments[0].pointer, None);
    // A newer export of the same chat gives the same id.
    assert_eq!(
        telegram_message_id(Some(1000), -1_001_234, 7).as_str(),
        "tg:1000:-1001234:7"
    );
    assert_eq!(telegram_message_id(None, 5, 7).as_str(), "tg:_:5:7");
}

#[test]
fn a_single_chat_export_and_an_old_export_without_unix_times_read_too() {
    let one = r#"{"name": "Ana", "type": "personal_chat", "id": 2001, "messages": [
        {"id": 1, "type": "message", "date": "2021-03-04T05:06:07", "from": "Ana",
         "from_id": "user2001", "text": "hola"},
        {"id": 2, "type": "message", "date": "2021-02-30T25:00:00", "text": "bad date"},
        {"id": 3, "type": "message", "date": "2021-03-04T05:07:00", "from": "Yo",
         "from_id": "user9", "text": "¡hola!"}
    ]}"#;
    let export = parse_export(one.as_bytes()).unwrap();
    assert_eq!(export.me, None);
    let chat = &export.chats[0];
    assert_eq!(chat.messages.len(), 2);
    assert_eq!(chat.skipped, 1);
    // No account in the export, but a personal chat's id is the other person's: Ana
    // isn't us, whoever else wrote is.
    assert!(!chat.messages[0].from_me);
    assert!(chat.messages[1].from_me);
    // Our own message says who exported it, for the ids.
    assert_eq!(chat.owner, Some(9));
    // Read as UTC.
    assert_eq!(chat.messages[0].sent_at_ms, 1_614_834_367_000);
}

#[test]
fn what_is_not_an_export_is_refused() {
    for bad in ["", "[]", "{}", "{\"chats\": 1}", "not json", "null"] {
        assert!(
            matches!(
                parse_export(bad.as_bytes()),
                Err(TelegramError::NotAnExport)
            ),
            "{bad:?}"
        );
    }
}

#[test]
fn long_text_is_cut_on_a_char_boundary() {
    let long = "ñ".repeat(TELEGRAM_TEXT_MAX_BYTES);
    let cut = text(&Value::String(long));
    assert!(cut.len() <= TELEGRAM_TEXT_MAX_BYTES);
    assert!(cut.chars().all(|c| c == 'ñ'));
}

#[test]
fn read_export_reads_result_json_from_the_folder() {
    let dir = tempfile::tempdir().unwrap();
    assert!(matches!(read_export(dir.path()), Err(TelegramError::Io(_))));
    std::fs::write(dir.path().join(TELEGRAM_EXPORT_FILE), FULL).unwrap();
    assert_eq!(read_export(dir.path()).unwrap(), full());
}

/// Any JSON value, a few levels deep, with the keys the reader looks for.
fn json() -> impl Strategy<Value = Value> {
    let key = prop::sample::select(vec![
        "id",
        "type",
        "date",
        "date_unixtime",
        "from",
        "from_id",
        "text",
        "photo",
        "file",
        "media_type",
        "messages",
        "chats",
        "list",
        "action",
        "actor",
        "width",
        "personal_information",
        "user_id",
        "phone_number",
        "edited_unixtime",
    ]);
    let leaf = prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::Bool),
        any::<i64>().prop_map(Value::from),
        any::<f64>().prop_map(Value::from),
        "[ -~ñ¿🔥]{0,12}".prop_map(Value::String),
        prop::sample::select(vec![
            "personal_chat",
            "service",
            "message",
            "sticker",
            "voice_message",
            "1614834367",
            "2021-03-04T05:06:07",
            "../x",
            "user1",
        ])
        .prop_map(Value::from),
    ];
    leaf.prop_recursive(4, 64, 6, move |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..6).prop_map(Value::Array),
            prop::collection::vec((key.clone(), inner), 0..8).prop_map(|pairs| {
                Value::Object(pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
            }),
        ]
    })
}

proptest! {
    #[test]
    fn nothing_panics(value in json(), bytes in prop::collection::vec(any::<u8>(), 0..64)) {
        let _ = parse_export(&serde_json::to_vec(&value).unwrap());
        let _ = parse_export(&bytes);
        let wrapped = serde_json::json!({"chats": {"list": [
            {"id": 1, "type": "personal_chat", "messages": [value]}
        ]}});
        let _ = parse_export(&serde_json::to_vec(&wrapped).unwrap());
    }
}

#[test]
fn service_messages_read_as_sentences() {
    let line = |json: &str| {
        let raw: RawMessage = serde_json::from_str(json).unwrap();
        service_line(&raw, "Martín")
    };
    let cases = [
        (
            r#"{"id":1,"action":"create_group"}"#,
            "Martín created the group",
        ),
        (
            r#"{"id":1,"action":"invite_members","members":["Ana","Lucía",null]}"#,
            "Martín added Ana, Lucía and Deleted Account",
        ),
        (
            r#"{"id":1,"action":"invite_members","members":["Martín"]}"#,
            "Martín joined",
        ),
        (
            r#"{"id":1,"action":"remove_members","members":["Martín"]}"#,
            "Martín left",
        ),
        (
            r#"{"id":1,"action":"remove_members","members":["Ana"]}"#,
            "Martín removed Ana",
        ),
        (
            r#"{"id":1,"action":"edit_group_title","title":"Asado"}"#,
            "Martín changed the title to “Asado”",
        ),
        (
            r#"{"id":1,"action":"pin_message"}"#,
            "Martín pinned a message",
        ),
        (
            r#"{"id":1,"action":"something_new"}"#,
            "Martín changed the group",
        ),
        (r#"{"id":1}"#, "Martín changed the group"),
    ];
    for (json, want) in cases {
        assert_eq!(
            line(json),
            (MessageKind::GroupUpdate, want.to_owned()),
            "{json}"
        );
    }
    let many: Vec<String> = (1..=300).map(|n| format!("\"P{n}\"")).collect();
    let bulk = format!(
        r#"{{"id":1,"action":"invite_members","members":[{}]}}"#,
        many.join(",")
    );
    assert_eq!(
        line(&bulk).1,
        "Martín added P1, P2, P3, P4, P5 and 295 others"
    );
    assert_eq!(
        line(r#"{"id":1,"action":"phone_call","discard_reason":"missed"}"#),
        (MessageKind::Call, "Missed call".to_owned())
    );
    assert_eq!(
        line(r#"{"id":1,"action":"group_call"}"#),
        (MessageKind::Call, "Martín started a group call".to_owned())
    );
}
