use super::*;
use crate::db::{APP_DB_FILE, DbKey};

async fn open(dir: &tempfile::TempDir) -> AppDb {
    AppDb::open(&dir.path().join(APP_DB_FILE), &DbKey::from_bytes([7; 32]))
        .await
        .unwrap()
}

fn chat_id(s: &str) -> ChatId {
    ChatId::try_from(s).unwrap()
}

fn msg_id(s: &str) -> MessageId {
    MessageId::try_from(s).unwrap()
}

fn who(s: &str) -> RecipientId {
    RecipientId::try_from(s).unwrap()
}

async fn with_chat(dir: &tempfile::TempDir) -> AppDb {
    let db = open(dir).await;
    db.save_chat(&NewChat {
        id: chat_id("aci:ana"),
        kind: ChatKind::Direct,
        title: "Ana".into(),
    })
    .await
    .unwrap();
    db
}

fn from_ana(sent_at_ms: u64, body: Option<&str>) -> NewMessage {
    NewMessage {
        id: msg_id(&format!("{sent_at_ms}:aci:ana")),
        chat: chat_id("aci:ana"),
        author: who("aci:ana"),
        from_me: false,
        sent_at_ms,
        received_at_ms: sent_at_ms + 5,
        body: body.map(str::to_owned),
        status: None,
        attachments: Vec::new(),
        extras: NewExtras::default(),
    }
}

fn mine(sent_at_ms: u64, status: Option<MessageStatus>) -> NewMessage {
    NewMessage {
        id: msg_id(&format!("{sent_at_ms}:aci:me")),
        author: who("aci:me"),
        from_me: true,
        status,
        ..from_ana(sent_at_ms, Some("dale"))
    }
}

fn photo() -> NewAttachment {
    NewAttachment {
        content_type: "image/jpeg".into(),
        size_bytes: 1000,
        width: Some(4),
        height: Some(3),
        blurhash: None,
        file_name: None,
        voice_note: false,
        gif: false,
        state: AttachmentState::NotDownloaded,
        pointer: Some(vec![1, 2, 3]),
    }
}

async fn scalar_i64(db: &AppDb, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(db.pool()).await.unwrap()
}

async fn status_of(db: &AppDb, id: &str) -> Option<String> {
    sqlx::query_scalar("SELECT status FROM messages WHERE id = ?")
        .bind(id)
        .fetch_one(db.pool())
        .await
        .unwrap()
}

#[tokio::test]
async fn saving_a_chat_twice_updates_its_title_and_keeps_its_kind() {
    let dir = tempfile::tempdir().unwrap();
    let db = with_chat(&dir).await;
    db.save_chat(&NewChat {
        id: chat_id("aci:ana"),
        kind: ChatKind::Group,
        title: "Ana B.".into(),
    })
    .await
    .unwrap();
    let (kind, title): (String, String) =
        sqlx::query_as("SELECT kind, title FROM chats WHERE id = 'aci:ana'")
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!((kind.as_str(), title.as_str()), ("direct", "Ana B."));
    assert_eq!(scalar_i64(&db, "SELECT count(*) FROM chats").await, 1);
    db.close().await;
}

#[tokio::test]
async fn why_a_group_takes_no_sends_is_kept_and_read_back() {
    use crate::chat::SendBlocked;
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    let group = chat_id("group:asado");
    db.save_chat(&NewChat {
        id: group.clone(),
        kind: ChatKind::Group,
        title: "Asado".into(),
    })
    .await
    .unwrap();
    db.save_message(&NewMessage {
        chat: group.clone(),
        ..from_ana(10, Some("hola"))
    })
    .await
    .unwrap();
    let blocked = || async { db.chat(&group).await.unwrap().unwrap().send_blocked };
    assert_eq!(blocked().await, None);

    assert!(
        db.set_send_blocked(&group, Some(SendBlocked::NotMember))
            .await
            .unwrap()
    );
    assert!(
        !db.set_send_blocked(&group, Some(SendBlocked::NotMember))
            .await
            .unwrap(),
        "no change, nothing to push"
    );
    assert_eq!(blocked().await, Some(SendBlocked::NotMember));
    assert_eq!(
        db.chat(&group).await.unwrap().unwrap().closed_to_sends(),
        Some("you're not a member of this group")
    );
    assert!(db.set_send_blocked(&group, None).await.unwrap());
    assert_eq!(blocked().await, None);
    assert!(
        !db.set_send_blocked(&chat_id("group:none"), None)
            .await
            .unwrap()
    );
    db.close().await;
}

#[tokio::test]
async fn a_group_message_keeps_who_it_reached_and_a_retry_updates_only_its_members() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    let group = chat_id("group:asado");
    db.save_chat(&NewChat {
        id: group.clone(),
        kind: ChatKind::Group,
        title: "Asado".into(),
    })
    .await
    .unwrap();
    let sent = NewMessage {
        chat: group.clone(),
        ..mine(10, Some(MessageStatus::Sent))
    };
    db.save_message(&sent).await.unwrap();
    let delivery = || async {
        db.message(&sent.id)
            .await
            .unwrap()
            .unwrap()
            .extras
            .group_delivery
    };
    assert_eq!(delivery().await, None, "nothing known: from the phone");

    db.set_group_delivery(
        &sent.id,
        &[
            (who("aci:ana"), false),
            (who("aci:beto"), true),
            (who("aci:caro"), false),
        ],
    )
    .await
    .unwrap();
    let first = delivery().await.unwrap();
    assert_eq!((first.sent, first.total), (1, 3));
    assert_eq!(
        first
            .failed
            .iter()
            .map(|m| m.recipient.as_str())
            .collect::<Vec<_>>(),
        ["aci:ana", "aci:caro"]
    );

    // The retry went to Ana and Caro; only Caro got it.
    db.set_group_delivery(
        &sent.id,
        &[(who("aci:ana"), false), (who("aci:caro"), true)],
    )
    .await
    .unwrap();
    let after = delivery().await.unwrap();
    assert_eq!((after.sent, after.total), (2, 3));
    assert_eq!(after.failed.len(), 1);

    assert!(matches!(
        db.set_group_delivery(&msg_id("nope"), &[]).await,
        Err(DbError::NotFound(_))
    ));

    // Whether only admins send: unknown until the group server says.
    assert_eq!(db.announcements_only(&group).await.unwrap(), None);
    db.set_announcements_only(&group, true).await.unwrap();
    assert_eq!(db.announcements_only(&group).await.unwrap(), Some(true));
    db.close().await;
}

#[tokio::test]
async fn a_group_call_is_open_until_the_calling_server_says_it_ended() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    let group = chat_id("group:asado");
    db.save_chat(&NewChat {
        id: group.clone(),
        kind: ChatKind::Group,
        title: "Asado".into(),
    })
    .await
    .unwrap();
    let started = 1_000_000;
    let call = NewMessage {
        chat: group.clone(),
        body: Some("Ana started a group call".into()),
        extras: NewExtras {
            kind: MessageKind::Call,
            ..NewExtras::default()
        },
        ..from_ana(started, None)
    };
    assert!(
        db.claim_group_call(&group, "era-1", 7, &call.id)
            .await
            .unwrap()
    );
    db.save_message(&call).await.unwrap();
    let open = db.open_group_calls().await.unwrap();
    assert_eq!(open.len(), 1);
    assert!(!open[0].active, "not asked yet");
    assert_eq!(open[0].started_at_ms, started);
    let row = || async { db.message(&call.id).await.unwrap().unwrap() };
    assert!(!row().await.extras.call_active);

    let running = GroupCallState::Active;
    assert_eq!(
        db.set_group_call_state(&group, "era-1", running)
            .await
            .unwrap(),
        Some(call.id.clone())
    );
    assert!(row().await.extras.call_active);
    assert!(db.open_group_calls().await.unwrap()[0].active);
    assert_eq!(
        db.set_group_call_state(&group, "era-1", running)
            .await
            .unwrap(),
        None,
        "nothing changed"
    );

    let ended = GroupCallState::Ended {
        at_ms: Some(started + 12 * 60_000 - 5_000),
    };
    db.set_group_call_state(&group, "era-1", ended)
        .await
        .unwrap();
    let after = row().await;
    assert!(!after.extras.call_active);
    assert_eq!(
        after.extras.call_ended_at_ms,
        Some(started + 12 * 60_000 - 5_000)
    );
    assert_eq!(after.text, "Group call, 12 min");
    let chats = db.chats().await.unwrap();
    assert_eq!(
        chats[0].last_message_preview.as_deref(),
        Some("Group call, 12 min")
    );
    assert!(db.open_group_calls().await.unwrap().is_empty());

    // One that ended while we weren't looking keeps its words and has no end time.
    let other = NewMessage {
        chat: group.clone(),
        body: Some("Beto started a group call".into()),
        extras: NewExtras {
            kind: MessageKind::Call,
            ..NewExtras::default()
        },
        ..from_ana(started + 99_000_000, None)
    };
    db.claim_group_call(&group, "era-2", 8, &other.id)
        .await
        .unwrap();
    db.save_message(&other).await.unwrap();
    db.set_group_call_state(&group, "era-2", GroupCallState::Ended { at_ms: None })
        .await
        .unwrap();
    let unseen = db.message(&other.id).await.unwrap().unwrap();
    assert_eq!(unseen.text, "Beto started a group call");
    assert_eq!(unseen.extras.call_ended_at_ms, None);
    assert!(db.open_group_calls().await.unwrap().is_empty());
    db.close().await;
}

#[test]
fn a_group_call_says_how_long_it_lasted() {
    use crate::chat::group_call_ended_text as text;
    assert_eq!(text(0, 1_000), "Group call, 1 min");
    assert_eq!(text(0, 12 * 60_000), "Group call, 12 min");
    assert_eq!(text(0, 60 * 60_000), "Group call, 1 h");
    assert_eq!(text(0, 65 * 60_000), "Group call, 1 h 5 min");
    assert_eq!(text(5, 0), "Group call, 1 min", "a clock that went back");
}

#[test]
fn kinds_and_states_are_stored_as_the_contract_spells_them() {
    for kind in [ChatKind::Direct, ChatKind::Group, ChatKind::NoteToSelf] {
        assert_eq!(serde_json::to_value(kind).unwrap(), kind_str(kind));
    }
    for status in [
        MessageStatus::Sending,
        MessageStatus::Sent,
        MessageStatus::Delivered,
        MessageStatus::Read,
        MessageStatus::Failed,
    ] {
        assert_eq!(serde_json::to_value(status).unwrap(), status_str(status));
        assert_eq!(status_from_str(status_str(status)), Some(status));
    }
    for state in [
        AttachmentState::NotDownloaded,
        AttachmentState::Downloading,
        AttachmentState::Ready,
        AttachmentState::Failed,
    ] {
        assert_eq!(
            serde_json::to_value(state).unwrap(),
            attachment_state_str(state)
        );
    }
}

#[tokio::test]
async fn a_new_message_is_saved_with_its_attachments_and_moves_the_chat_up() {
    let dir = tempfile::tempdir().unwrap();
    let db = with_chat(&dir).await;
    let mut message = from_ana(100, Some("mirá"));
    message.attachments = vec![photo(), photo()];
    assert_eq!(db.save_message(&message).await.unwrap(), Saved::Inserted);

    assert_eq!(scalar_i64(&db, "SELECT count(*) FROM messages").await, 1);
    assert_eq!(scalar_i64(&db, "SELECT count(*) FROM attachments").await, 2);
    assert_eq!(
        scalar_i64(&db, "SELECT max(position) FROM attachments").await,
        1
    );
    assert_eq!(
        scalar_i64(&db, "SELECT last_activity_ms FROM chats").await,
        100
    );
    // An older message (an import) doesn't move the chat back.
    db.save_message(&from_ana(50, Some("antes"))).await.unwrap();
    assert_eq!(
        scalar_i64(&db, "SELECT last_activity_ms FROM chats").await,
        100
    );
    db.close().await;
}

#[tokio::test]
async fn saving_the_same_message_again_only_fills_gaps() {
    let dir = tempfile::tempdir().unwrap();
    let db = with_chat(&dir).await;
    // Seen live first with no text (an attachment still being described, say).
    db.save_message(&from_ana(100, None)).await.unwrap();

    // The import brings the text and an attachment, and a later receive time.
    let mut import = from_ana(100, Some("hola"));
    import.received_at_ms = 999;
    import.attachments = vec![photo()];
    assert_eq!(db.save_message(&import).await.unwrap(), Saved::Merged);

    // A third copy with other text changes nothing.
    let mut again = from_ana(100, Some("otra cosa"));
    again.attachments = vec![photo(), photo()];
    assert_eq!(db.save_message(&again).await.unwrap(), Saved::Merged);

    let (body, received): (String, i64) =
        sqlx::query_as("SELECT body, received_at_ms FROM messages")
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!((body.as_str(), received), ("hola", 105));
    assert_eq!(scalar_i64(&db, "SELECT count(*) FROM messages").await, 1);
    assert_eq!(scalar_i64(&db, "SELECT count(*) FROM attachments").await, 1);
    db.close().await;
}

#[tokio::test]
async fn an_import_never_moves_a_status_back() {
    let dir = tempfile::tempdir().unwrap();
    let db = with_chat(&dir).await;
    db.save_message(&mine(100, Some(MessageStatus::Read)))
        .await
        .unwrap();
    db.save_message(&mine(100, Some(MessageStatus::Sent)))
        .await
        .unwrap();
    assert_eq!(status_of(&db, "100:aci:me").await.as_deref(), Some("read"));

    // A status the import knows fills one that was missing.
    db.save_message(&mine(200, None)).await.unwrap();
    db.save_message(&mine(200, Some(MessageStatus::Delivered)))
        .await
        .unwrap();
    assert_eq!(
        status_of(&db, "200:aci:me").await.as_deref(),
        Some("delivered")
    );
    db.close().await;
}

#[tokio::test]
async fn a_status_on_someone_elses_message_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let db = with_chat(&dir).await;
    let mut message = from_ana(100, Some("hola"));
    message.status = Some(MessageStatus::Read);
    let err = db.save_message(&message).await.unwrap_err();
    assert!(matches!(err, DbError::Invalid(_)), "{err:?}");
    assert_eq!(scalar_i64(&db, "SELECT count(*) FROM messages").await, 0);
    db.close().await;
}

#[tokio::test]
async fn a_message_in_an_unsaved_chat_saves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    let mut message = from_ana(100, Some("hola"));
    message.attachments = vec![photo()];
    assert!(db.save_message(&message).await.is_err());
    assert_eq!(scalar_i64(&db, "SELECT count(*) FROM messages").await, 0);
    assert_eq!(scalar_i64(&db, "SELECT count(*) FROM attachments").await, 0);
    db.close().await;
}

#[tokio::test]
async fn a_time_past_what_sqlite_holds_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let db = with_chat(&dir).await;
    let message = from_ana(u64::MAX - 10, Some("hola"));
    let err = db.save_message(&message).await.unwrap_err();
    assert!(matches!(err, DbError::Invalid("sent_at_ms")), "{err:?}");
    db.close().await;
}

#[tokio::test]
async fn statuses_only_move_forward() {
    let dir = tempfile::tempdir().unwrap();
    let db = with_chat(&dir).await;
    db.save_message(&mine(100, Some(MessageStatus::Sending)))
        .await
        .unwrap();
    let id = msg_id("100:aci:me");
    let set = |status| db.set_status(&id, status);

    assert!(set(MessageStatus::Failed).await.unwrap());
    assert!(!set(MessageStatus::Failed).await.unwrap());
    // Sent again.
    assert!(set(MessageStatus::Sending).await.unwrap());
    assert!(set(MessageStatus::Delivered).await.unwrap());
    // A late "sent" and a failure after delivery are both stale.
    assert!(!set(MessageStatus::Sent).await.unwrap());
    assert!(!set(MessageStatus::Failed).await.unwrap());
    assert!(set(MessageStatus::Read).await.unwrap());
    assert_eq!(status_of(&db, "100:aci:me").await.as_deref(), Some("read"));

    // Someone else's message, and one that isn't there, have no status to move.
    db.save_message(&from_ana(200, Some("hola"))).await.unwrap();
    assert!(
        !db.set_status(&msg_id("200:aci:ana"), MessageStatus::Read)
            .await
            .unwrap()
    );
    assert!(
        !db.set_status(&msg_id("300:aci:me"), MessageStatus::Read)
            .await
            .unwrap()
    );
    assert_eq!(status_of(&db, "200:aci:ana").await, None);
    db.close().await;
}

#[test]
fn the_status_rules_in_full() {
    use MessageStatus::{Delivered, Failed, Read, Sending, Sent};
    let all = [Sending, Sent, Delivered, Read, Failed];
    for new in all {
        assert!(status_advances(None, new), "None -> {new:?}");
        assert!(!status_advances(Some(new), new), "{new:?} -> itself");
    }
    for (old, new) in [
        (Sending, Sent),
        (Sending, Delivered),
        (Sending, Read),
        (Sent, Delivered),
        (Sent, Read),
        (Delivered, Read),
        (Sending, Failed),
        (Failed, Sending),
        (Failed, Sent),
        (Failed, Read),
    ] {
        assert!(status_advances(Some(old), new), "{old:?} -> {new:?}");
    }
    for (old, new) in [
        (Read, Delivered),
        (Read, Sending),
        (Delivered, Sent),
        (Sent, Sending),
        (Sent, Failed),
        (Delivered, Failed),
        (Read, Failed),
    ] {
        assert!(!status_advances(Some(old), new), "{old:?} -> {new:?}");
    }
}

#[tokio::test]
async fn the_read_mark_only_moves_forward() {
    let dir = tempfile::tempdir().unwrap();
    let db = with_chat(&dir).await;
    let chat = chat_id("aci:ana");
    assert!(db.mark_read(&chat, 100).await.unwrap());
    assert!(!db.mark_read(&chat, 50).await.unwrap());
    assert!(!db.mark_read(&chat, 100).await.unwrap());
    assert!(!db.mark_read(&chat_id("aci:nobody"), 500).await.unwrap());
    assert_eq!(
        scalar_i64(&db, "SELECT read_up_to_ms FROM chats").await,
        100
    );
    db.close().await;
}

#[tokio::test]
async fn attachment_state_changes_reach_the_right_attachment() {
    let dir = tempfile::tempdir().unwrap();
    let db = with_chat(&dir).await;
    let mut message = from_ana(100, None);
    message.attachments = vec![photo(), photo()];
    db.save_message(&message).await.unwrap();
    let id = msg_id("100:aci:ana");
    assert!(
        db.set_attachment_state(&id, 1, AttachmentState::Ready)
            .await
            .unwrap()
    );
    assert!(
        !db.set_attachment_state(&id, 2, AttachmentState::Ready)
            .await
            .unwrap()
    );
    let states: Vec<String> = sqlx::query_scalar("SELECT state FROM attachments ORDER BY position")
        .fetch_all(db.pool())
        .await
        .unwrap();
    assert_eq!(states, ["not_downloaded", "ready"]);
    db.close().await;
}

#[tokio::test]
async fn one_reaction_per_person_and_the_newest_wins() {
    let dir = tempfile::tempdir().unwrap();
    let db = with_chat(&dir).await;
    db.save_message(&from_ana(100, Some("hola"))).await.unwrap();
    let id = msg_id("100:aci:ana");
    let me = who("aci:me");

    assert!(db.save_reaction(&id, &me, "👍", 200).await.unwrap());
    assert!(db.save_reaction(&id, &me, "❤️", 300).await.unwrap());
    // Arrives late: older than the one there.
    assert!(!db.save_reaction(&id, &me, "😂", 250).await.unwrap());
    let emoji: String = sqlx::query_scalar("SELECT emoji FROM reactions")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(emoji, "❤️");

    // A removal older than the reaction leaves it; a newer one removes it.
    assert!(!db.remove_reaction(&id, &me, 250).await.unwrap());
    assert!(db.remove_reaction(&id, &me, 400).await.unwrap());
    assert_eq!(scalar_i64(&db, LIVE_REACTIONS).await, 0);
    // Removing again finds nothing shown.
    assert!(!db.remove_reaction(&id, &me, 450).await.unwrap());

    // A reaction to a message we don't have is not saved.
    assert!(
        !db.save_reaction(&msg_id("1:aci:x"), &me, "👍", 500)
            .await
            .unwrap()
    );
    db.close().await;
}

const LIVE_REACTIONS: &str = "SELECT count(*) FROM reactions WHERE emoji != ''";

#[tokio::test]
async fn a_removed_reaction_stays_removed_when_it_arrives_again() {
    let dir = tempfile::tempdir().unwrap();
    let db = with_chat(&dir).await;
    db.save_message(&from_ana(100, Some("hola"))).await.unwrap();
    let id = msg_id("100:aci:ana");
    let me = who("aci:me");

    assert!(db.save_reaction(&id, &me, "👍", 200).await.unwrap());
    assert!(db.remove_reaction(&id, &me, 300).await.unwrap());
    // The same reaction again: late delivery, or an import after we saw it live.
    assert!(!db.save_reaction(&id, &me, "👍", 200).await.unwrap());
    assert_eq!(scalar_i64(&db, LIVE_REACTIONS).await, 0);
    // A newer one after the removal does show.
    assert!(db.save_reaction(&id, &me, "🔥", 350).await.unwrap());
    assert_eq!(scalar_i64(&db, LIVE_REACTIONS).await, 1);

    // A removal that arrives before its reaction still wins over it.
    let ana = who("aci:ana");
    assert!(!db.remove_reaction(&id, &ana, 500).await.unwrap());
    assert!(!db.save_reaction(&id, &ana, "😂", 400).await.unwrap());
    assert_eq!(scalar_i64(&db, LIVE_REACTIONS).await, 1);

    // An empty emoji would read as a removal: refused.
    let err = db.save_reaction(&id, &me, "", 900).await.unwrap_err();
    assert!(matches!(err, DbError::Invalid("emoji")), "{err:?}");
    db.close().await;
}

#[tokio::test]
async fn the_same_message_in_another_chat_is_refused_and_touches_neither() {
    let dir = tempfile::tempdir().unwrap();
    let db = with_chat(&dir).await;
    db.save_chat(&NewChat {
        id: chat_id("group:g"),
        kind: ChatKind::Group,
        title: "G".into(),
    })
    .await
    .unwrap();
    db.save_message(&from_ana(100, Some("hola"))).await.unwrap();
    let mut elsewhere = from_ana(100, Some("hola"));
    elsewhere.chat = chat_id("group:g");
    let err = db.save_message(&elsewhere).await.unwrap_err();
    assert!(matches!(err, DbError::Invalid(_)), "{err:?}");
    assert_eq!(
        scalar_i64(
            &db,
            "SELECT last_activity_ms FROM chats WHERE id = 'group:g'"
        )
        .await,
        0
    );
    assert_eq!(
        scalar_i64(&db, "SELECT count(*) FROM messages WHERE chat = 'aci:ana'").await,
        1
    );
    db.close().await;
}

#[tokio::test]
async fn a_save_that_fails_on_an_attachment_leaves_nothing_behind() {
    let dir = tempfile::tempdir().unwrap();
    let db = with_chat(&dir).await;
    let mut message = from_ana(100, Some("hola"));
    message.attachments = vec![
        photo(),
        NewAttachment {
            size_bytes: u64::MAX,
            ..photo()
        },
    ];
    let err = db.save_message(&message).await.unwrap_err();
    assert!(matches!(err, DbError::Invalid("size_bytes")), "{err:?}");
    assert_eq!(scalar_i64(&db, "SELECT count(*) FROM messages").await, 0);
    assert_eq!(scalar_i64(&db, "SELECT count(*) FROM attachments").await, 0);
    assert_eq!(
        scalar_i64(&db, "SELECT last_activity_ms FROM chats").await,
        0
    );
    db.close().await;
}

#[tokio::test]
async fn recipients_keep_the_newest_name() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    let ana = who("aci:ana");
    db.save_recipient(&ana, "Ana").await.unwrap();
    db.save_recipient(&ana, "Ana B.").await.unwrap();
    let name: String = sqlx::query_scalar("SELECT name FROM recipients")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(name, "Ana B.");
    db.close().await;
}

#[test]
fn debug_output_leaves_out_content_names_ids_and_keys() {
    let mut message = from_ana(100, Some("secreto"));
    message.attachments = vec![NewAttachment {
        file_name: Some("contrato.pdf".into()),
        ..photo()
    }];
    let chat = NewChat {
        id: chat_id("aci:ana"),
        kind: ChatKind::Direct,
        title: "Ana Pérez".into(),
    };
    let printed = format!("{message:?} {chat:?} {:?}", who("aci:ana"));
    for hidden in ["secreto", "contrato", "Ana Pérez", "[1, 2, 3]", "author"] {
        assert!(!printed.contains(hidden), "{hidden} in {printed}");
    }
}

#[test]
fn recipient_ids_reject_phone_numbers() {
    assert!(RecipientId::try_from("+31612345678").is_err());
    assert!(RecipientId::try_from("aci:1b3c5f2e-0a6d-4c55-9f0e-7d2a1c9b8e44").is_ok());
}

#[tokio::test]
async fn a_batch_saves_on_commit_and_a_refused_message_costs_only_itself() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    let mut batch = db.batch().await.unwrap();
    batch
        .save_chat(&NewChat {
            id: chat_id("aci:ana"),
            kind: ChatKind::Direct,
            title: "Ana".into(),
        })
        .await
        .unwrap();
    batch.save_recipient(&who("aci:ana"), "Ana").await.unwrap();
    assert_eq!(
        batch
            .save_message(&from_ana(100, Some("hola")))
            .await
            .unwrap(),
        Saved::Inserted
    );
    // Fails on its second attachment, after the message row went in: the savepoint
    // takes it back, and the batch goes on.
    let mut broken = from_ana(200, Some("chau"));
    broken.attachments = vec![
        photo(),
        NewAttachment {
            size_bytes: u64::MAX,
            ..photo()
        },
    ];
    assert!(batch.save_message(&broken).await.is_err());
    assert!(
        batch
            .save_reaction(&msg_id("100:aci:ana"), &who("aci:me"), "👍", 150)
            .await
            .unwrap()
    );
    assert_eq!(
        batch
            .save_message(&from_ana(100, Some("hola")))
            .await
            .unwrap(),
        Saved::Merged
    );
    batch.commit().await.unwrap();

    assert_eq!(scalar_i64(&db, "SELECT count(*) FROM messages").await, 1);
    assert_eq!(scalar_i64(&db, "SELECT count(*) FROM attachments").await, 0);
    assert_eq!(scalar_i64(&db, "SELECT count(*) FROM reactions").await, 1);
    assert_eq!(
        scalar_i64(&db, "SELECT last_activity_ms FROM chats").await,
        100
    );
    db.close().await;
}

#[tokio::test]
async fn a_batch_dropped_without_commit_saves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let db = with_chat(&dir).await;
    let mut batch = db.batch().await.unwrap();
    batch
        .save_message(&from_ana(100, Some("hola")))
        .await
        .unwrap();
    drop(batch);
    assert_eq!(scalar_i64(&db, "SELECT count(*) FROM messages").await, 0);
    db.close().await;
}

#[tokio::test]
async fn only_a_call_row_gets_its_outcome_written() {
    let dir = tempfile::tempdir().unwrap();
    let db = with_chat(&dir).await;
    let mut call = from_ana(100, Some("Incoming voice call"));
    call.extras.kind = MessageKind::Call;
    db.save_message(&call).await.unwrap();
    db.save_message(&from_ana(200, Some("hola"))).await.unwrap();

    let call_id = msg_id("100:aci:ana");
    assert!(
        db.set_call_text(&call_id, "Missed voice call")
            .await
            .unwrap()
    );
    assert!(
        !db.set_call_text(&call_id, "Missed voice call")
            .await
            .unwrap(),
        "the same text again changes nothing"
    );
    assert!(
        !db.set_call_text(&msg_id("200:aci:ana"), "Missed voice call")
            .await
            .unwrap(),
        "a text is not a call"
    );
    assert!(
        !db.set_call_text(&msg_id("300:aci:ana"), "Missed voice call")
            .await
            .unwrap(),
        "nothing to change yet"
    );
    // Saving the offer again (the next backfill) keeps the outcome.
    db.save_message(&call).await.unwrap();
    assert_eq!(
        db.message(&call_id).await.unwrap().unwrap().text,
        "Missed voice call"
    );
    assert_eq!(
        db.message(&msg_id("200:aci:ana"))
            .await
            .unwrap()
            .unwrap()
            .text,
        "hola"
    );
    db.close().await;
}

#[tokio::test]
async fn changes_that_waited_too_long_for_their_message_are_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let db = with_chat(&dir).await;
    let day = 24 * 60 * 60 * 1000;
    let start = 100 * day;
    let author = who("aci:ana");
    // Two deletes for messages never saved, received 31 and 29 days before `now`.
    let now = start + 31 * day;
    db.delete_message(&msg_id("1:aci:ana"), &author, 1, start)
        .await
        .unwrap();
    db.delete_message(&msg_id("2:aci:ana"), &author, 2, start + 2 * day)
        .await
        .unwrap();
    let count = "SELECT count(*) FROM pending_changes";
    assert_eq!(scalar_i64(&db, count).await, 2);

    assert_eq!(db.drop_stale_changes(now).await.unwrap(), 1);
    assert_eq!(scalar_i64(&db, count).await, 1);
    let left: String = sqlx::query_scalar("SELECT target FROM pending_changes")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(left, "2:aci:ana");
    // Again: nothing more is stale yet.
    assert_eq!(db.drop_stale_changes(now).await.unwrap(), 0);
    // A clock earlier than the longest wait drops nothing (no underflow).
    assert_eq!(db.drop_stale_changes(0).await.unwrap(), 0);
    assert_eq!(PENDING_CHANGE_MAX_AGE_MS, 30 * day);
    db.close().await;
}

#[tokio::test]
async fn a_chat_is_muted_until_a_time_or_for_good_and_unmuted() {
    let dir = tempfile::tempdir().unwrap();
    let db = with_chat(&dir).await;
    let chats = db.chats().await.unwrap();
    let id = chats[0].id.clone();
    assert_eq!(chats[0].muted_until_ms, None);
    assert!(!chats[0].is_muted(0));

    assert!(db.set_muted(&id, Some(5_000)).await.unwrap());
    // The same again changes nothing.
    assert!(!db.set_muted(&id, Some(5_000)).await.unwrap());
    let row = db.chat(&id).await.unwrap().unwrap();
    assert_eq!(row.muted_until_ms, Some(5_000));
    assert!(row.is_muted(4_999) && !row.is_muted(5_000));
    assert_eq!(db.muted_until(&id).await.unwrap(), Some(5_000));

    let forever = crate::chat::MUTED_FOREVER_MS;
    assert!(db.set_muted(&id, Some(forever)).await.unwrap());
    assert!(
        db.chat(&id)
            .await
            .unwrap()
            .unwrap()
            .is_muted(4_102_444_800_000)
    ); // 2100

    assert!(db.set_muted(&id, None).await.unwrap());
    assert_eq!(db.muted_until(&id).await.unwrap(), None);
    // An unsaved chat: nothing to change, and not muted.
    let nobody = chat_id("aci:nobody");
    assert!(!db.set_muted(&nobody, Some(1)).await.unwrap());
    assert_eq!(db.muted_until(&nobody).await.unwrap(), None);
    // Past what SQLite holds: refused.
    assert!(matches!(
        db.set_muted(&id, Some(u64::MAX)).await,
        Err(DbError::Invalid(_))
    ));
    db.close().await;
}

#[tokio::test]
async fn drafts_and_scroll_anchors_are_kept_per_chat_and_cleared() {
    let dir = tempfile::tempdir().unwrap();
    let db = with_chat(&dir).await;
    let ana = chat_id("aci:ana");
    // Ana's chat is a request until answered (#208); nothing else is kept yet.
    let empty = crate::db::ChatLocalState {
        request: true,
        ..crate::db::ChatLocalState::default()
    };
    assert_eq!(db.local_state(&ana).await.unwrap(), empty);

    db.set_draft(&ana, Some("ya voy")).await.unwrap();
    let anchor = msg_id("10:aci:ana");
    db.set_scroll_anchor(&ana, Some((&anchor, -40)))
        .await
        .unwrap();
    db.set_muted(&ana, Some(77)).await.unwrap();
    let row = db.chat(&ana).await.unwrap().unwrap();
    assert_eq!(row.draft.as_deref(), Some("ya voy"));
    assert_eq!(row.scroll_anchor, Some((anchor.clone(), -40)));
    let state = db.local_state(&ana).await.unwrap();
    assert_eq!(
        state,
        crate::db::ChatLocalState {
            muted_until_ms: Some(77),
            draft: Some("ya voy".into()),
            scroll_anchor: Some((anchor, -40)),
            // Ana wrote first and nobody answered: a request (#208).
            request: true,
            blocked: false,
            expire_timer_s: None,
        }
    );
    // Filling a row built elsewhere copies all three.
    let mut other = row.clone();
    other.draft = None;
    other.scroll_anchor = None;
    other.muted_until_ms = None;
    state.fill(&mut other);
    assert_eq!(other, row);

    // Empty text and no anchor clear them.
    db.set_draft(&ana, Some("")).await.unwrap();
    db.set_scroll_anchor(&ana, None).await.unwrap();
    let row = db.chat(&ana).await.unwrap().unwrap();
    assert_eq!((row.draft, row.scroll_anchor), (None, None));

    // An unsaved chat is not found, and has no state.
    let nobody = chat_id("aci:nobody");
    assert!(matches!(
        db.set_draft(&nobody, Some("x")).await,
        Err(DbError::NotFound("chat"))
    ));
    assert!(matches!(
        db.set_scroll_anchor(&nobody, None).await,
        Err(DbError::NotFound("chat"))
    ));
    assert_eq!(db.local_state(&nobody).await.unwrap(), empty);
    db.close().await;
}

#[tokio::test]
async fn a_message_removed_for_us_is_gone_with_what_hangs_off_it() {
    let dir = tempfile::tempdir().unwrap();
    let db = with_chat(&dir).await;
    let mut kept = from_ana(100, Some("hola"));
    kept.attachments = vec![photo()];
    db.save_message(&kept).await.unwrap();
    db.save_message(&from_ana(200, Some("chau"))).await.unwrap();
    let id = msg_id("100:aci:ana");
    assert!(
        db.save_reaction(&id, &who("aci:me"), "👍", 150)
            .await
            .unwrap()
    );

    assert!(db.remove_message(&id).await.unwrap());
    assert!(db.message(&id).await.unwrap().is_none());
    assert_eq!(scalar_i64(&db, "SELECT count(*) FROM attachments").await, 0);
    assert_eq!(scalar_i64(&db, "SELECT count(*) FROM reactions").await, 0);
    assert_eq!(scalar_i64(&db, "SELECT count(*) FROM messages").await, 1);
    assert!(!db.remove_message(&id).await.unwrap(), "only once");

    // A change waiting for a message that's removed waits no more.
    let later = msg_id("300:aci:ana");
    db.save_reaction(&later, &who("aci:me"), "👍", 350)
        .await
        .unwrap();
    assert_eq!(
        scalar_i64(&db, "SELECT count(*) FROM pending_changes").await,
        1
    );
    assert!(!db.remove_message(&later).await.unwrap());
    assert_eq!(
        scalar_i64(&db, "SELECT count(*) FROM pending_changes").await,
        0
    );
    db.close().await;
}

#[tokio::test]
async fn many_messages_are_removed_in_one_go() {
    let dir = tempfile::tempdir().unwrap();
    let db = with_chat(&dir).await;
    for t in [100, 200, 300] {
        db.save_message(&from_ana(t, Some("hola"))).await.unwrap();
    }
    let gone = [
        msg_id("100:aci:ana"),
        msg_id("200:aci:ana"),
        msg_id("999:aci:ana"),
    ];
    // Only the ones that were there come back.
    assert_eq!(db.remove_messages(&gone).await.unwrap(), gone[..2].to_vec());
    assert_eq!(scalar_i64(&db, "SELECT count(*) FROM messages").await, 1);
    assert!(db.remove_messages(&gone).await.unwrap().is_empty());
    db.close().await;
}

mod expiry;
mod view_once;

#[tokio::test]
async fn an_early_view_is_kept_until_its_message_comes_or_it_is_too_old() {
    let dir = tempfile::tempdir().unwrap();
    let db = with_chat(&dir).await;
    let day = 24 * 60 * 60 * 1000;
    let early = msg_id("5:aci:ana");
    db.note_early_view(&early, 100 * day).await.unwrap();
    db.note_early_view(&early, 101 * day).await.unwrap();
    assert!(db.take_early_view(&early).await.unwrap());
    assert!(!db.take_early_view(&early).await.unwrap(), "only once");

    let stale = msg_id("6:aci:ana");
    db.note_early_view(&stale, 100 * day).await.unwrap();
    assert_eq!(db.drop_stale_changes(131 * day).await.unwrap(), 1);
    assert!(!db.take_early_view(&stale).await.unwrap());
    db.close().await;
}
