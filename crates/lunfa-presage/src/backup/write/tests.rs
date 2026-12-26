//! A backup made from an app database is checked by libsignal's validator (in
//! [`make`]), and reads back into another one as it was.

use lunfa_core::backup::RecoveryKey;
use lunfa_core::db::AppDb;
use lunfa_core::{ChatSummary, HistoryImport, MessageId};

use super::*;
use crate::import::tests::{ANA, GROUP_KEY, me, open, sample};

const KEY: &str = "abcd0123efgh4567ijkl89mnopqrstuvwxyz0123456789abcdefghijklmnopqr";

fn owner() -> Owner {
    Owner {
        me: me(),
        backup_key: super::super::backup_key(&RecoveryKey::new(KEY.to_owned()).unwrap()),
        media_root_key: Zeroizing::new([8; 32]),
        profile_key: Zeroizing::new([6; 32]),
        settings: Settings {
            read_receipts: false,
            typing_indicators: true,
            link_previews: true,
            sealed_sender_indicators: false,
            stories: true,
            story_view_receipts: None,
        },
    }
}

fn known() -> Known {
    let group = presage::model::groups::Group {
        title: "Asado".to_owned(),
        avatar: String::new(),
        disappearing_messages_timer: None,
        access_control: None,
        revision: 3,
        members: Vec::new(),
        pending_members: Vec::new(),
        requesting_members: Vec::new(),
        invite_link_password: Vec::new(),
        description: Some("los domingos".to_owned()),
    };
    let (identifier, frame) = group_frame(GROUP_KEY, &group);
    Known {
        people: HashMap::from([(
            Aci::from_uuid_bytes(ANA),
            Person {
                profile_key: Some([5; 32]),
                e164: Some(15_555_550_100),
            },
        )]),
        groups: HashMap::from([(identifier, frame)]),
    }
}

/// An app database with the import tests' sample history in it.
async fn sample_db(dir: &tempfile::TempDir) -> AppDb {
    let db = open(dir).await;
    crate::import::import(std::io::Cursor::new(sample()), me(), &db, None)
        .await
        .unwrap();
    db
}

async fn make_one(db: &AppDb, target: &Path) -> (Result<Written, MakeError>, Vec<BackupCreation>) {
    let (updates, mut rx) = mpsc::channel(64);
    let reporter = Reporter {
        updates,
        account: AccountId::try_from("acc-1").unwrap(),
    };
    let made = make(
        db,
        &owner(),
        &known(),
        target,
        "signal-backup-2026-12-26-10-00-00",
        &reporter,
    )
    .await;
    let mut seen = Vec::new();
    while let Ok(Update::BackupCreate { progress, .. }) = rx.try_recv() {
        seen.push(progress);
    }
    (made, seen)
}

/// Every chat's messages, as (chat title, from me, sent, text).
async fn history(db: &AppDb) -> Vec<(String, bool, u64, String)> {
    let mut rows = Vec::new();
    let chats: Vec<ChatSummary> = db.chats().await.unwrap();
    for chat in chats {
        let page = db
            .messages(&chat.id, None::<&MessageId>, 100)
            .await
            .unwrap();
        for m in page.messages {
            rows.push((chat.title.clone(), m.from_me, m.sent_at_ms, m.text));
        }
    }
    rows.sort();
    rows
}

#[tokio::test]
async fn a_backup_passes_libsignals_check_and_reads_back_the_same() {
    let dir = tempfile::tempdir().unwrap();
    let db = sample_db(&dir).await;
    let target = tempfile::tempdir().unwrap();

    let (made, seen) = make_one(&db, target.path()).await;
    let made = made.unwrap();
    let folder = target.path().join(BACKUPS_FOLDER);
    assert_eq!(made.folder, folder);
    assert_eq!(made.snapshot, "signal-backup-2026-12-26-10-00-00");
    assert!(matches!(
        seen.first(),
        Some(BackupCreation::Writing {
            done_messages: 0,
            ..
        })
    ));
    assert_eq!(seen.last(), Some(&BackupCreation::Checking));
    // The sample's 3 chats (Ana, Asado, Note to Self) and its texts; the two messages
    // with only files are left out, and their 3 files counted.
    assert_eq!((made.chats, made.messages), (3, 5), "{made:?}");
    assert_eq!((made.skipped, made.files_left_out), (2, 3), "{made:?}");
    let snapshot = folder.join(&made.snapshot);
    for file in ["main", "metadata", "files"] {
        assert!(snapshot.join(file).is_file(), "{file}");
    }
    assert!(folder.join("files").is_dir());
    let left: Vec<_> = std::fs::read_dir(&folder)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert!(
        !left.iter().any(|name| name.ends_with(".partial")),
        "{left:?}"
    );

    // Imported as any Signal backup is, into an empty database: the same texts.
    let other_dir = tempfile::tempdir().unwrap();
    let other = open(&other_dir).await;
    let key = RecoveryKey::new(KEY.to_owned()).unwrap();
    let found = super::super::find(
        &folder,
        &key,
        &me(),
        lunfa_core::backup::BackupMedia::InFolder,
    )
    .await
    .unwrap();
    let (updates, mut rx) = mpsc::channel(16);
    super::super::run(
        found,
        me(),
        other.clone(),
        super::super::Progress {
            updates,
            account: AccountId::try_from("acc-1").unwrap(),
        },
        std::sync::Arc::default(),
    )
    .await;
    let mut end = None;
    while let Ok(Update::BackupImport { progress, .. }) = rx.try_recv() {
        end = Some(progress);
    }
    assert!(matches!(end, Some(HistoryImport::Done { .. })), "{end:?}");
    let texts = |rows: Vec<(String, bool, u64, String)>| {
        rows.into_iter()
            .filter(|(_, _, _, text)| !text.is_empty())
            .collect::<Vec<_>>()
    };
    assert_eq!(texts(history(&other).await), texts(history(&db).await));
    other.close().await;
    db.close().await;
}

#[tokio::test]
async fn a_backup_that_cant_be_written_leaves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let db = sample_db(&dir).await;
    let target = tempfile::tempdir().unwrap();
    let (first, _) = make_one(&db, target.path()).await;
    first.unwrap();
    // The same name again: refused, and the first one stays as it was.
    let (again, seen) = make_one(&db, target.path()).await;
    assert!(matches!(again, Err(MakeError::Write(_))), "{again:?}");
    assert_eq!(again.unwrap_err().reason(), BackupCreateFailure::NotWritten);
    assert!(seen.is_empty());
    // A file where the folder should be.
    let blocked = target.path().join("blocked");
    std::fs::write(&blocked, b"").unwrap();
    let (made, _) = make_one(&db, &blocked).await;
    assert!(matches!(made, Err(MakeError::Write(_))), "{made:?}");
    db.close().await;
}

#[test]
fn backups_go_in_a_signal_backups_folder() {
    assert_eq!(
        backups_folder(Path::new("/media/usb")),
        Path::new("/media/usb/SignalBackups")
    );
    assert_eq!(
        backups_folder(Path::new("/media/usb/SignalBackups")),
        Path::new("/media/usb/SignalBackups")
    );
    let at = jiff::civil::date(2026, 12, 26).at(9, 5, 7, 0);
    assert_eq!(snapshot_name(&at), "signal-backup-2026-12-26-09-05-07");
    assert!(super::super::snapshot_name(&snapshot_name(&at)));
}

#[test]
fn quoted_text_is_cut_at_a_character() {
    assert_eq!(truncate("añb", 2), "a");
    assert_eq!(truncate("añb", 3), "añ");
    assert_eq!(truncate("ab", 9), "ab");
}

#[tokio::test]
async fn replies_mentions_deletes_and_timers_pass_the_check() {
    use lunfa_core::db::{NewExtras, NewMention, NewMessage, NewQuote, RecipientId};
    use lunfa_core::{ChatId, MessageStatus};
    let dir = tempfile::tempdir().unwrap();
    let db = sample_db(&dir).await;
    let ana = crate::convert::Chat::Direct(Aci::from_uuid_bytes(ANA).into())
        .id()
        .unwrap();
    let ana_id = RecipientId::try_from(ana.as_str()).unwrap();
    let me_id = crate::mirror::recipient_id(me().into()).unwrap();
    let group = ChatId::try_from(format!(
        "group:{}",
        group_identifier(GROUP_KEY)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    ))
    .unwrap();
    let now = now_ms();
    let message = |id: &str, chat: &ChatId, author: &RecipientId, at: u64, body: &str| {
        let from_me = author == &me_id;
        NewMessage {
            id: MessageId::try_from(id).unwrap(),
            chat: chat.clone(),
            author: author.clone(),
            from_me,
            sent_at_ms: at,
            received_at_ms: at + 5,
            body: Some(body.to_owned()),
            status: from_me.then_some(MessageStatus::Read),
            attachments: Vec::new(),
            extras: NewExtras::default(),
        }
    };
    let mut reply = message("t-reply", &group, &me_id, 8000, "dale, @Ana");
    reply.extras.quote = Some(NewQuote {
        author: Some(ana_id.clone()),
        sent_at_ms: 4000,
        text: "x".repeat(3000),
        has_attachments: true,
    });
    reply.extras.mentions = vec![NewMention {
        start: 6,
        length: 4,
        recipient: ana_id.clone(),
    }];
    db.save_message(&reply).await.unwrap();
    db.save_message(&message("t-gone", &ana, &ana_id, 8100, "ups"))
        .await
        .unwrap();
    db.delete_message(&MessageId::try_from("t-gone").unwrap(), &ana_id, 8200, 8201)
        .await
        .unwrap();
    // A week-long timer stays; one that ends within a day is left out.
    let mut week = message("t-week", &ana, &me_id, now, "por una semana");
    week.extras.expire_timer_s = Some(7 * 24 * 3600);
    db.save_message(&week).await.unwrap();
    let mut hour = message("t-hour", &ana, &me_id, now + 1, "por una hora");
    hour.extras.expire_timer_s = Some(3600);
    db.save_message(&hour).await.unwrap();

    let target = tempfile::tempdir().unwrap();
    let (made, _) = make_one(&db, target.path()).await;
    let made = made.unwrap();
    assert_eq!((made.messages, made.skipped), (8, 3), "{made:?}");
    db.close().await;
}

#[tokio::test]
async fn a_backup_the_check_refuses_leaves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let db = sample_db(&dir).await;
    let target = tempfile::tempdir().unwrap();
    let mut known = known();
    for group in known.groups.values_mut() {
        group.master_key = vec![7; 5];
    }
    let (updates, _rx) = mpsc::channel(64);
    let reporter = Reporter {
        updates,
        account: AccountId::try_from("acc-1").unwrap(),
    };
    let made = make(
        &db,
        &owner(),
        &known,
        target.path(),
        "signal-backup-2026-12-26-10-00-00",
        &reporter,
    )
    .await;
    assert!(matches!(made, Err(MakeError::Check(_))), "{made:?}");
    assert_eq!(made.unwrap_err().reason(), BackupCreateFailure::CheckFailed);
    let left: Vec<_> = std::fs::read_dir(target.path().join(BACKUPS_FOLDER))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(left, ["files"]);
    db.close().await;
}

#[tokio::test]
async fn telegram_imports_local_chats_and_view_once_stay_out() {
    use lunfa_core::db::{NewChat, NewExtras, NewMessage, RecipientId};
    let dir = tempfile::tempdir().unwrap();
    let db = sample_db(&dir).await;
    let ana = crate::convert::Chat::Direct(Aci::from_uuid_bytes(ANA).into())
        .id()
        .unwrap();
    let ana_id = RecipientId::try_from(ana.as_str()).unwrap();
    let message = |id: &str, chat: &lunfa_core::ChatId, author: &RecipientId, at: u64| NewMessage {
        id: MessageId::try_from(id).unwrap(),
        chat: chat.clone(),
        author: author.clone(),
        from_me: false,
        sent_at_ms: at,
        received_at_ms: at,
        body: Some("de Telegram".to_owned()),
        status: None,
        attachments: Vec::new(),
        extras: NewExtras::default(),
    };
    let local = lunfa_core::ChatId::try_from("tg-chat:42").unwrap();
    let mut batch = db.batch().await.unwrap();
    batch
        .save_local_chat(&NewChat {
            id: local.clone(),
            kind: ChatKind::Direct,
            title: "Viejo".to_owned(),
        })
        .await
        .unwrap();
    let telegram = RecipientId::try_from("tg:7").unwrap();
    batch
        .save_imported(&message("tg:1:42:1", &local, &telegram, 9000), "b1", &[])
        .await
        .unwrap();
    // Imported into a Signal chat: still a Telegram message.
    batch
        .save_imported(&message("tg:1:42:2", &ana, &ana_id, 9100), "b1", &[])
        .await
        .unwrap();
    batch.commit().await.unwrap();
    let mut view_once = message("v-1", &ana, &ana_id, 9200);
    view_once.extras.view_once = true;
    db.save_message(&view_once).await.unwrap();

    let target = tempfile::tempdir().unwrap();
    let (made, _) = make_one(&db, target.path()).await;
    let made = made.unwrap();
    // As the sample alone: 3 chats, 5 messages; the view-once one is skipped, the
    // Telegram ones are never even read.
    assert_eq!(
        (made.chats, made.messages, made.skipped),
        (3, 5, 3),
        "{made:?}"
    );
    db.close().await;
}

#[tokio::test]
async fn an_unfinished_backup_from_a_crash_is_swept_and_a_fresh_one_stays() {
    let dir = tempfile::tempdir().unwrap();
    let db = sample_db(&dir).await;
    let target = tempfile::tempdir().unwrap();
    let folder = target.path().join(BACKUPS_FOLDER);
    let old = folder.join(".signal-backup-2026-12-01-10-00-00.0000000000000001.partial");
    let fresh = folder.join(".signal-backup-2026-12-26-10-00-00.0000000000000002.partial");
    for dir in [&old, &fresh] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("main"), b"half").unwrap();
    }
    let long_ago = std::time::SystemTime::now() - STALE_PARTIAL * 2;
    std::fs::File::open(&old)
        .unwrap()
        .set_modified(long_ago)
        .unwrap();
    let (made, _) = make_one(&db, target.path()).await;
    made.unwrap();
    assert!(!old.exists());
    assert!(fresh.exists(), "another run's may still be writing");
    db.close().await;
}

#[tokio::test]
async fn a_folder_with_another_accounts_backups_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let db = sample_db(&dir).await;
    let target = tempfile::tempdir().unwrap();
    let ours = owner();
    // Empty, or holding only our own backups: fine.
    check_folder(target.path(), &ours.backup_key, &me())
        .await
        .unwrap();
    make_one(&db, target.path()).await.0.unwrap();
    check_folder(target.path(), &ours.backup_key, &me())
        .await
        .unwrap();
    // Someone else's account, or another key.
    let err = check_folder(target.path(), &ours.backup_key, &Aci::from_uuid_bytes(ANA))
        .await
        .unwrap_err();
    assert_eq!(err.kind, lunfa_core::BackendErrorKind::NotAllowed);
    assert!(check_folder(target.path(), &[1; 32], &me()).await.is_err());
    db.close().await;
}
