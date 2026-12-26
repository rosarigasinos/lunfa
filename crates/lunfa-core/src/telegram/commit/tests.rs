//! Saving and removing Telegram imports in a real (encrypted) app database. Made-up
//! exports only.

use std::path::Path;

use super::*;
use crate::chat::AttachmentId;
use crate::db::{APP_DB_FILE, DbKey};
use crate::fake::{DEMO_ACCOUNT, DEMO_ATTACHMENT_CHAT, FakeBackend};
use crate::telegram::parse_export;
use crate::telegram::stage::{demo_phones, stage};

/// Sofía (the demo's, by phone) with a photo, one outside the folder and one left out;
/// a group where Martín writes twice in one second; an empty channel.
const EXPORT: &str = r#"{
  "personal_information": {"user_id": 9000, "first_name": "Demo"},
  "contacts": {"list": [
    {"user_id": 9001, "first_name": "Sofía", "phone_number": "+54 9 11 5555 0001"}
  ]},
  "chats": {"list": [
    {"name": "Sofía", "type": "personal_chat", "id": 9001, "messages": [
      {"id": 1, "type": "message", "date_unixtime": "1640995200", "from": "Sofía",
       "from_id": "user9001", "text": "¡Feliz año!"},
      {"id": 2, "type": "message", "date_unixtime": "1640995300", "from": "Demo",
       "from_id": "user9000", "text": "¡Igualmente!"},
      {"id": 3, "type": "message", "date_unixtime": "1640995400", "from": "Sofía",
       "from_id": "user9001", "photo": "photos/one.jpg", "text": ""},
      {"id": 4, "type": "message", "date_unixtime": "1640995500", "from": "Sofía",
       "from_id": "user9001", "photo": "photos/out.jpg", "text": "afuera"},
      {"id": 5, "type": "message", "date_unixtime": "1640995600", "from": "Sofía",
       "from_id": "user9001", "photo": "(File not included. Change data exporting settings to download.)",
       "text": "sin foto"}
    ]},
    {"name": "Los del fútbol", "type": "private_supergroup", "id": 9003, "messages": [
      {"id": 6, "type": "message", "date_unixtime": "1600000100", "from": "Martín",
       "from_id": "user9002", "text": "Jueves 21 h"},
      {"id": 7, "type": "message", "date_unixtime": "1600000100", "from": "Martín",
       "from_id": "user9002", "text": "cancha 3"}
    ]},
    {"name": "Noticias", "type": "public_channel", "id": 9004, "messages": []}
  ]}
}"#;

const PHOTO: &[u8] = b"\xff\xd8 a made-up jpeg";

fn demo() -> AccountId {
    AccountId::try_from(DEMO_ACCOUNT).unwrap()
}

/// The export folder: `result.json`, one photo inside, and a link to one outside.
fn export_folder(outside: &Path) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("result.json"), EXPORT).unwrap();
    std::fs::create_dir(dir.path().join("photos")).unwrap();
    std::fs::write(dir.path().join("photos/one.jpg"), PHOTO).unwrap();
    let secret = outside.join("secret.jpg");
    std::fs::write(&secret, b"not yours").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&secret, dir.path().join("photos/out.jpg")).unwrap();
    dir
}

async fn open(dir: &tempfile::TempDir) -> AppDb {
    AppDb::open(&dir.path().join(APP_DB_FILE), &DbKey::from_bytes([7; 32]))
        .await
        .unwrap()
}

/// Stages `json` from `folder` as batch `batch`, matched against the demo's chats.
async fn stage_in(backend: &FakeBackend, db: &AppDb, folder: &Path, json: &str, batch: &str) {
    let export = parse_export(json.as_bytes()).unwrap();
    let signal = backend.chats(&demo()).await.unwrap();
    let (staged, data) = stage(
        batch.into(),
        folder.to_owned(),
        export,
        &signal,
        &demo_phones(),
    );
    db.save_telegram_staged(&staged, &data).await.unwrap();
}

async fn commit_now(backend: &FakeBackend, db: &AppDb, batch: &str) -> (Event, Vec<Event>) {
    let mut pushed = Vec::new();
    let answer = commit(
        backend,
        ImportStore::Db(db),
        RequestId(1),
        demo(),
        batch.into(),
        &mut |e| pushed.push(e),
        &CancellationToken::new(),
    )
    .await;
    (answer, pushed)
}

fn sofia() -> ChatId {
    ChatId::try_from(DEMO_ATTACHMENT_CHAT).unwrap()
}

#[tokio::test]
async fn a_commit_saves_matched_and_local_chats_with_media_unread_free() {
    let outside = tempfile::tempdir().unwrap();
    let folder = export_folder(outside.path());
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    let backend = FakeBackend::demo_static();
    stage_in(&backend, &db, folder.path(), EXPORT, "tg-1").await;

    let (answer, pushed) = commit_now(&backend, &db, "tg-1").await;
    let Event::TelegramImported {
        chats,
        messages,
        media,
        skipped_media,
        ..
    } = answer
    else {
        panic!("{answer:?}");
    };
    // Sofía's five and the group's two; the empty channel is skipped.
    assert_eq!((chats, messages, media, skipped_media), (2, 7, 1, 2));
    assert!(pushed.iter().any(|e| matches!(
        e,
        Event::TelegramCommitting {
            done_messages: 7,
            total_messages: 7,
            ..
        }
    )));
    let rows: Vec<_> = pushed
        .iter()
        .filter_map(|e| match e {
            Event::ChatUpdated { chat, .. } => Some(chat.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(rows.len(), 2, "{pushed:?}");

    // The group is a Lunfa-only chat, read-only, read, with Martín's two messages in
    // order although Telegram gave them the same second.
    let group = db.chat(&local_chat_id(9003)).await.unwrap().unwrap();
    assert!(group.local_only && !group.request);
    assert_eq!(group.unread_count, 0);
    assert!(group.closed_to_sends().is_some());
    let page = db.messages(&group.id, None, 10).await.unwrap();
    let texts: Vec<_> = page.messages.iter().map(|m| m.text.as_str()).collect();
    assert_eq!(texts, ["Jueves 21 h", "cancha 3"]);
    assert_eq!(page.messages[0].sent_at_ms + 1, page.messages[1].sent_at_ms);
    assert_eq!(page.messages[0].sender_name.as_deref(), Some("Martín"));
    assert!(
        page.messages
            .iter()
            .all(|m| m.extras.imported_from.as_deref() == Some("telegram"))
    );

    // Sofía's chat got hers, read; the photo inside the folder is kept, the linked one
    // outside it and the one left out are not.
    let row = db.chat(&sofia()).await.unwrap().unwrap();
    assert!(!row.local_only);
    assert_eq!(row.unread_count, 0);
    let page = db.messages(&sofia(), None, 10).await.unwrap();
    assert_eq!(page.messages.len(), 5);
    assert!(page.messages[1].from_me);
    let photo = |id: i64| crate::telegram::telegram_message_id(Some(9000), 9001, id);
    let first = AttachmentId::try_from("0").unwrap();
    assert_eq!(
        db.attachment_data(&photo(3), &first)
            .await
            .unwrap()
            .as_deref(),
        Some(PHOTO)
    );
    assert_eq!(db.attachment_data(&photo(4), &first).await.unwrap(), None);
    assert_eq!(db.attachment_data(&photo(5), &first).await.unwrap(), None);
    let with_photo = page.messages.iter().find(|m| m.id == photo(3)).unwrap();
    assert_eq!(with_photo.attachments[0].state, AttachmentState::Ready);

    // The staging is gone; the import is listed.
    assert_eq!(db.telegram_staged().await.unwrap(), None);
    let (again, _) = commit_now(&backend, &db, "tg-1").await;
    assert!(matches!(
        again,
        Event::Error {
            code: ErrorCode::NotFound,
            ..
        }
    ));
    let Event::TelegramImports { imports, .. } =
        list(ImportStore::Db(&db), RequestId(2), demo()).await
    else {
        panic!();
    };
    assert_eq!(imports.len(), 1);
    assert_eq!((imports[0].chats, imports[0].messages), (2, 7));

    // Removing it takes the group away and leaves Sofía's chat as it was.
    let mut pushed = Vec::new();
    let answer = remove(
        &backend,
        ImportStore::Db(&db),
        RequestId(3),
        demo(),
        "tg-1".into(),
        &mut |e| pushed.push(e),
    )
    .await;
    assert!(
        matches!(answer, Event::TelegramImportRemoved { messages: 7, .. }),
        "{answer:?}"
    );
    assert!(
        pushed
            .iter()
            .any(|e| matches!(e, Event::ChatRemoved { chat, .. } if *chat == group.id))
    );
    assert!(
        pushed
            .iter()
            .any(|e| matches!(e, Event::ChatUpdated { chat, .. } if chat.id == sofia()))
    );
    assert_eq!(db.chat(&group.id).await.unwrap(), None);
    assert!(
        db.messages(&sofia(), None, 10)
            .await
            .unwrap()
            .messages
            .is_empty()
    );
    assert_eq!(db.attachment_data(&photo(3), &first).await.unwrap(), None);
    db.close().await;
}

#[tokio::test]
async fn a_failed_commit_keeps_nothing_and_stays_staged() {
    let outside = tempfile::tempdir().unwrap();
    let folder = export_folder(outside.path());
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    let backend = FakeBackend::demo_static();
    stage_in(&backend, &db, folder.path(), EXPORT, "tg-1").await;
    // The group goes to a Signal chat the account doesn't have (it went since).
    db.set_telegram_choice(
        "tg-1",
        "9003",
        &TelegramChoice::Signal {
            chat: ChatId::try_from("chat-gone").unwrap(),
        },
    )
    .await
    .unwrap();
    let (answer, _) = commit_now(&backend, &db, "tg-1").await;
    assert!(
        matches!(
            answer,
            Event::Error {
                code: ErrorCode::NotFound,
                ..
            }
        ),
        "{answer:?}"
    );
    // Not even Sofía's chat was saved.
    assert_eq!(db.chat(&sofia()).await.unwrap(), None);
    assert!(db.telegram_staged().await.unwrap().is_some());
    assert!(db.telegram_imports().await.unwrap().is_empty());

    // Halfway: Sofía's messages were saved when the app closed. Trying again starts
    // from nothing and saves each once.
    let staged = db.telegram_staged().await.unwrap().unwrap();
    let me = RecipientId::try_from("tg:me").unwrap();
    let messages = db
        .telegram_staged_messages("tg-1", "9001")
        .await
        .unwrap()
        .unwrap();
    let mut tx = db.batch().await.unwrap();
    let chat = TelegramChat {
        telegram_id: 9001,
        owner: staged
            .chats
            .iter()
            .find(|c| c.key == "9001")
            .and_then(|c| c.owner),
        kind: TelegramChatKind::Personal,
        name: "Sofía".into(),
        messages: Vec::new(),
        skipped: 0,
    };
    let first = messages[0].to_new_message(&chat, sofia(), me);
    tx.save_chat(&NewChat {
        id: sofia(),
        kind: ChatKind::Direct,
        title: "Sofía".into(),
    })
    .await
    .unwrap();
    assert!(tx.save_imported(&first, "tg-1", &[]).await.unwrap());
    tx.commit().await.unwrap();
    db.set_telegram_choice("tg-1", "9003", &TelegramChoice::Local)
        .await
        .unwrap();
    assert_eq!(staged.batch, "tg-1");
    let (answer, _) = commit_now(&backend, &db, "tg-1").await;
    assert!(
        matches!(answer, Event::TelegramImported { messages: 7, .. }),
        "{answer:?}"
    );
    db.close().await;
}

#[tokio::test]
async fn a_newer_export_of_the_same_chats_adds_only_what_is_new() {
    let outside = tempfile::tempdir().unwrap();
    let folder = export_folder(outside.path());
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    let backend = FakeBackend::demo_static();
    stage_in(&backend, &db, folder.path(), EXPORT, "tg-1").await;
    commit_now(&backend, &db, "tg-1").await;

    let newer = EXPORT.replace(
        r#""text": "cancha 3"}"#,
        r#""text": "cancha 3"},
      {"id": 8, "type": "message", "date_unixtime": "1600000200", "from": "Martín",
       "from_id": "user9002", "text": "¿Quién trae la pelota?"}"#,
    );
    stage_in(&backend, &db, folder.path(), &newer, "tg-2").await;
    let (answer, _) = commit_now(&backend, &db, "tg-2").await;
    assert!(
        matches!(
            answer,
            Event::TelegramImported {
                messages: 1,
                chats: 1,
                ..
            }
        ),
        "{answer:?}"
    );
    let page = db.messages(&local_chat_id(9003), None, 10).await.unwrap();
    assert_eq!(page.messages.len(), 3);
    db.close().await;
}

#[tokio::test]
async fn senders_get_ids_that_never_hold_more_than_their_telegram_id() {
    let message = |id: Option<&str>| TelegramMessage {
        telegram_id: 1,
        sender_id: id.map(str::to_owned),
        sender_name: None,
        from_me: false,
        sent_at_ms: 0,
        edited_at_ms: None,
        body: String::new(),
        kind: crate::chat::MessageKind::Text,
        reply_to: None,
        forwarded_from: None,
        file: None,
    };
    assert_eq!(
        telegram_sender(&message(Some("user123"))).as_str(),
        "tg:user123"
    );
    assert_eq!(telegram_sender(&message(Some("../ x;"))).as_str(), "tg:x");
    assert_eq!(telegram_sender(&message(None)).as_str(), "tg:unknown");
}

#[tokio::test]
async fn imported_history_is_never_unread_nor_reported_read() {
    let outside = tempfile::tempdir().unwrap();
    let folder = export_folder(outside.path());
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    let backend = FakeBackend::demo_static();
    // One Signal message from Sofía, unread, older than her whole Telegram history.
    db.save_chat(&NewChat {
        id: sofia(),
        kind: ChatKind::Direct,
        title: "Sofía".into(),
    })
    .await
    .unwrap();
    let unread = crate::MessageId::try_from("1500000000000:sofia").unwrap();
    db.save_message(&crate::db::NewMessage {
        id: unread.clone(),
        chat: sofia(),
        author: RecipientId::try_from(sofia().as_str()).unwrap(),
        from_me: false,
        sent_at_ms: 1_500_000_000_000,
        received_at_ms: 1_500_000_000_000,
        body: Some("hola".into()),
        status: None,
        attachments: Vec::new(),
        extras: crate::db::NewExtras::default(),
    })
    .await
    .unwrap();
    stage_in(&backend, &db, folder.path(), EXPORT, "tg-1").await;
    let (answer, _) = commit_now(&backend, &db, "tg-1").await;
    assert!(
        matches!(answer, Event::TelegramImported { .. }),
        "{answer:?}"
    );

    // Her four imported messages are newer than the unread one, yet only it counts.
    let row = db.chat(&sofia()).await.unwrap().unwrap();
    assert_eq!(row.unread_count, 1);
    // Reading up to now reports only the Signal message (receipts, read syncs).
    let read = db
        .incoming_between(&sofia(), 0, u64::MAX >> 1, 100)
        .await
        .unwrap();
    assert_eq!(read, [unread]);
    db.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_named_pipe_in_the_export_is_skipped_without_waiting() {
    let folder = tempfile::tempdir().unwrap();
    let pipe = folder.path().join("pipe.jpg");
    let made = std::process::Command::new("mkfifo")
        .arg(&pipe)
        .status()
        .unwrap();
    assert!(made.success());
    let real = std::fs::canonicalize(folder.path()).unwrap();
    let read = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        media_bytes(&real, Path::new("pipe.jpg")),
    )
    .await
    .expect("opening a named pipe must not block");
    assert_eq!(read, Err(Skipped::Missing));
}

#[tokio::test]
async fn a_file_over_the_cap_keeps_its_real_size_and_counts_as_too_large() {
    let export = r#"{
  "personal_information": {"user_id": 9000, "first_name": "Demo", "last_name": ""},
  "contacts": {"list": [
    {"user_id": 9001, "first_name": "Sofía", "last_name": "", "phone_number": "+54 9 11 5555 0001"}
  ]},
  "chats": {"list": [
    {"name": "Sofía", "type": "personal_chat", "id": 9001, "messages": [
      {"id": 1, "type": "message", "date_unixtime": "1640995200", "from": "Sofía",
       "from_id": "user9001", "file": "video_files/big.mp4", "file_size": 1000,
       "media_type": "video_file", "mime_type": "video/mp4", "text": "la peli"},
      {"id": 2, "type": "message", "date_unixtime": "1640995300", "from": "Sofía",
       "from_id": "user9001", "file": "video_files/gone.mp4", "file_size": 2000,
       "media_type": "video_file", "mime_type": "video/mp4", "text": "otra"}
    ]}
  ]}
}"#;
    let folder = tempfile::tempdir().unwrap();
    std::fs::write(folder.path().join("result.json"), export).unwrap();
    std::fs::create_dir(folder.path().join("video_files")).unwrap();
    // Over the cap without writing 100 MiB: a sparse file.
    let big = TELEGRAM_MEDIA_MAX_BYTES + 1;
    std::fs::File::create(folder.path().join("video_files/big.mp4"))
        .unwrap()
        .set_len(big)
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    let backend = FakeBackend::demo_static();
    stage_in(&backend, &db, folder.path(), export, "tg-big").await;
    let (answer, _) = commit_now(&backend, &db, "tg-big").await;
    assert!(
        matches!(
            answer,
            Event::TelegramImported {
                messages: 2,
                media: 0,
                skipped_media: 2,
                too_large_media: 1,
                ..
            }
        ),
        "{answer:?}"
    );
    let page = db.messages(&sofia(), None, 10).await.unwrap();
    let sizes: Vec<_> = page
        .messages
        .iter()
        .flat_map(|m| &m.attachments)
        .map(|a| (a.size_bytes, a.state))
        .collect();
    // The big one by the file, the missing one by the export.
    assert_eq!(
        sizes,
        [
            (big, AttachmentState::Failed),
            (2000, AttachmentState::Failed)
        ]
    );
    db.close().await;
}

#[tokio::test]
async fn a_cancelled_commit_keeps_nothing_and_stays_staged() {
    let outside = tempfile::tempdir().unwrap();
    let folder = export_folder(outside.path());
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    let backend = FakeBackend::demo_static();
    stage_in(&backend, &db, folder.path(), EXPORT, "tg-1").await;
    let stop = CancellationToken::new();
    stop.cancel();
    let answer = commit(
        &backend,
        ImportStore::Db(&db),
        RequestId(1),
        demo(),
        "tg-1".into(),
        &mut |_| {},
        &stop,
    )
    .await;
    assert!(
        matches!(
            answer,
            Event::Error {
                code: ErrorCode::Cancelled,
                ..
            }
        ),
        "{answer:?}"
    );
    // Sofía's chat is not even in the database: nothing reached it.
    let kept = db
        .messages(&sofia(), None, 50)
        .await
        .map(|page| page.messages)
        .unwrap_or_default();
    assert!(
        kept.iter().all(|m| m.extras.imported_from.is_none()),
        "an imported message was kept"
    );
    assert!(db.telegram_imports().await.unwrap().is_empty());
    assert_eq!(
        db.telegram_staged().await.unwrap().map(|s| s.batch),
        Some("tg-1".to_owned())
    );
    // And it saves later as if nothing happened.
    let (answer, _) = commit_now(&backend, &db, "tg-1").await;
    assert!(
        matches!(answer, Event::TelegramImported { messages: 7, .. }),
        "{answer:?}"
    );
    db.close().await;
}

async fn rematch_now(
    backend: &FakeBackend,
    db: &AppDb,
    key: &str,
    choice: TelegramChoice,
) -> (Event, Vec<Event>) {
    let mut pushed = Vec::new();
    let answer = rematch(
        backend,
        ImportStore::Db(db),
        RequestId(3),
        demo(),
        "tg-1".into(),
        key.into(),
        choice,
        &mut |e| pushed.push(e),
    )
    .await;
    (answer, pushed)
}

#[tokio::test]
async fn a_saved_chat_can_be_matched_again_with_its_media() {
    let outside = tempfile::tempdir().unwrap();
    let folder = export_folder(outside.path());
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    let backend = FakeBackend::demo_static();
    stage_in(&backend, &db, folder.path(), EXPORT, "tg-1").await;
    commit_now(&backend, &db, "tg-1").await;

    // The list says where each chat went.
    let imports = db.telegram_imports().await.unwrap();
    let saved: Vec<_> = imports[0]
        .saved_chats
        .iter()
        .map(|c| (c.key.as_str(), c.chat.clone(), c.messages))
        .collect();
    assert_eq!(
        saved,
        [("9003", local_chat_id(9003), 2), ("9001", sofia(), 5),]
    );

    // Sofía's chat goes local: her messages are her Telegram self's again, the photo too.
    let (answer, pushed) = rematch_now(&backend, &db, "9001", TelegramChoice::Local).await;
    assert!(
        matches!(&answer, Event::TelegramImportMatchSet { moved_to: Some(to), messages: 5, .. } if *to == local_chat_id(9001)),
        "{answer:?}"
    );
    assert!(
        pushed.iter().any(
            |e| matches!(e, Event::ChatUpdated { chat, .. } if chat.id == local_chat_id(9001))
        )
    );
    let page = db.messages(&local_chat_id(9001), None, 10).await.unwrap();
    assert_eq!(page.messages.len(), 5);
    let hers = page.messages.iter().find(|m| !m.from_me).unwrap();
    assert_eq!(hers.sender_name.as_deref(), Some("Sofía"));
    let photo = crate::telegram::telegram_message_id(Some(9000), 9001, 3);
    let first = AttachmentId::try_from("0").unwrap();
    assert_eq!(
        db.attachment_data(&photo, &first).await.unwrap().as_deref(),
        Some(PHOTO)
    );
    let left = db
        .messages(&sofia(), None, 10)
        .await
        .map(|p| p.messages)
        .unwrap_or_default();
    assert!(left.iter().all(|m| m.extras.imported_from.is_none()));

    // And back: the local chat goes, Sofía's Signal chat has them again.
    let (answer, pushed) = rematch_now(
        &backend,
        &db,
        "9001",
        TelegramChoice::Signal { chat: sofia() },
    )
    .await;
    assert!(
        matches!(answer, Event::TelegramImportMatchSet { messages: 5, .. }),
        "{answer:?}"
    );
    assert!(
        pushed
            .iter()
            .any(|e| matches!(e, Event::ChatRemoved { chat, .. } if *chat == local_chat_id(9001)))
    );
    assert_eq!(
        db.messages(&sofia(), None, 10)
            .await
            .unwrap()
            .messages
            .len(),
        5
    );

    // Skipping the group removes it for good, and the list follows.
    let (answer, pushed) = rematch_now(&backend, &db, "9003", TelegramChoice::Skip).await;
    assert!(
        matches!(
            answer,
            Event::TelegramImportMatchSet {
                moved_to: None,
                messages: 2,
                ..
            }
        ),
        "{answer:?}"
    );
    assert!(
        pushed
            .iter()
            .any(|e| matches!(e, Event::ChatRemoved { chat, .. } if *chat == local_chat_id(9003)))
    );
    let imports = db.telegram_imports().await.unwrap();
    assert_eq!((imports[0].chats, imports[0].messages), (1, 5));
    assert_eq!(imports[0].saved_chats.len(), 1);
    let (answer, _) = rematch_now(&backend, &db, "9003", TelegramChoice::Local).await;
    assert!(
        matches!(
            answer,
            Event::Error {
                code: ErrorCode::NotFound,
                ..
            }
        ),
        "{answer:?}"
    );
    db.close().await;
}

#[tokio::test]
async fn the_demo_matches_a_saved_chat_again() {
    let backend = FakeBackend::demo_static();
    let mut memory = TelegramMemory::default();
    let mut ignore = |_: Event| {};
    let stage = crate::Command::StageTelegramImport {
        request_id: RequestId(9),
        account: demo(),
        path: crate::telegram::stage::DEMO_TELEGRAM_PATH.to_owned(),
    };
    let Event::TelegramStaged { batch: staged, .. } = crate::telegram::stage::handle(
        &backend,
        crate::telegram::stage::StagingStore::Memory(&mut memory),
        stage,
        &mut ignore,
    )
    .await
    else {
        panic!("not staged");
    };
    let answer = commit(
        &backend,
        ImportStore::Memory(&mut memory),
        RequestId(1),
        demo(),
        staged.clone(),
        &mut ignore,
        &CancellationToken::new(),
    )
    .await;
    assert!(
        matches!(answer, Event::TelegramImported { .. }),
        "{answer:?}"
    );
    let mut pushed = Vec::new();
    let answer = rematch(
        &backend,
        ImportStore::Memory(&mut memory),
        RequestId(2),
        demo(),
        staged,
        "9002".into(),
        TelegramChoice::Signal {
            chat: ChatId::try_from("chat-martin").unwrap(),
        },
        &mut |e| pushed.push(e),
    )
    .await;
    assert!(
        matches!(&answer, Event::TelegramImportMatchSet { moved_to: Some(to), .. } if to.as_str() == "chat-martin"),
        "{answer:?}"
    );
    assert!(
        pushed
            .iter()
            .any(|e| matches!(e, Event::ChatRemoved { chat, .. } if *chat == local_chat_id(9002)))
    );
}

#[tokio::test]
async fn a_move_that_collides_shifts_by_a_millisecond_and_never_drops() {
    let outside = tempfile::tempdir().unwrap();
    let folder = export_folder(outside.path());
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    let backend = FakeBackend::demo_static();
    stage_in(&backend, &db, folder.path(), EXPORT, "tg-1").await;
    commit_now(&backend, &db, "tg-1").await;
    rematch_now(&backend, &db, "9001", TelegramChoice::Local).await;
    let page = db.messages(&local_chat_id(9001), None, 10).await.unwrap();
    let mut hers: Vec<_> = page.messages.iter().filter(|m| !m.from_me).collect();
    hers.sort_by_key(|m| m.sent_at_ms);
    let [first, second, ..] = hers.as_slice() else {
        panic!("Sofía has two messages in the export: {hers:?}");
    };
    // Meanwhile Sofía wrote on Signal at the same millisecond as the first, and (made
    // up, to fill it) at every millisecond of the second's second.
    let sofia_signal = RecipientId::try_from(sofia().as_str()).unwrap();
    let blockers =
        std::iter::once(first.sent_at_ms).chain((0..=999).map(|ms| second.sent_at_ms + ms));
    for (n, at) in blockers.enumerate() {
        db.save_message(&crate::db::NewMessage {
            id: crate::chat::MessageId::try_from(format!("signal-{n}").as_str()).unwrap(),
            chat: sofia(),
            author: sofia_signal.clone(),
            from_me: false,
            sent_at_ms: at,
            received_at_ms: at,
            body: Some("hola".into()),
            status: None,
            attachments: Vec::new(),
            extras: crate::db::NewExtras::default(),
        })
        .await
        .unwrap();
    }

    let (answer, _) = rematch_now(
        &backend,
        &db,
        "9001",
        TelegramChoice::Signal { chat: sofia() },
    )
    .await;
    assert!(
        matches!(
            answer,
            Event::TelegramImportMatchSet {
                messages: 4,
                not_moved: 1,
                ..
            }
        ),
        "{answer:?}"
    );
    let moved = db.message(&first.id).await.unwrap().unwrap();
    assert_eq!(moved.chat, sofia());
    assert_eq!(moved.sent_at_ms, first.sent_at_ms + 1);
    // The one with no free millisecond stayed in the local chat, so nothing was lost.
    let left = db.messages(&local_chat_id(9001), None, 10).await.unwrap();
    assert_eq!(
        left.messages.iter().map(|m| &m.id).collect::<Vec<_>>(),
        [&second.id]
    );
    db.close().await;
}

#[tokio::test]
async fn imported_messages_of_ours_never_accept_a_message_request() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    let diego = ChatId::try_from(crate::fake::DEMO_REQUEST_CHAT).unwrap();
    db.save_chat(&NewChat {
        id: diego.clone(),
        kind: ChatKind::Direct,
        title: "Diego".into(),
    })
    .await
    .unwrap();
    // A message of ours, imported (Telegram), lands in the request somehow.
    let me = RecipientId::try_from("me-aci").unwrap();
    let mut tx = db.batch().await.unwrap();
    let saved = tx
        .save_imported(
            &crate::db::NewMessage {
                id: crate::chat::MessageId::try_from("tg:9000:9005:1").unwrap(),
                chat: diego.clone(),
                author: me,
                from_me: true,
                sent_at_ms: 1_600_000_000_000,
                received_at_ms: 1_600_000_000_000,
                body: Some("hola Diego".into()),
                status: None,
                attachments: Vec::new(),
                extras: crate::db::NewExtras::default(),
            },
            "tg-1",
            &[],
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(saved);
    // Still a request: no receipts or typing go to Diego, and the request bar stays.
    assert!(!db.has_sent_in(&diego).await.unwrap());
    assert!(db.chat(&diego).await.unwrap().unwrap().request);
    db.close().await;
}
