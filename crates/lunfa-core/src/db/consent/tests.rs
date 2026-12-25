use super::*;
use crate::chat::{ChatKind, MessageId, MessageStatus};
use crate::db::{APP_DB_FILE, DbKey, NewChat, NewExtras, NewMessage, RecipientId};

async fn open(dir: &tempfile::TempDir) -> AppDb {
    AppDb::open(&dir.path().join(APP_DB_FILE), &DbKey::from_bytes([9; 32]))
        .await
        .unwrap()
}

fn id(s: &str) -> ChatId {
    ChatId::try_from(s).unwrap()
}

async fn chat(db: &AppDb, chat: &str, kind: ChatKind) {
    db.save_chat(&NewChat {
        id: id(chat),
        kind,
        title: chat.into(),
    })
    .await
    .unwrap();
}

async fn say(db: &AppDb, chat: &str, author: &str, sent_at_ms: u64) {
    let from_me = author == "aci:me";
    db.save_message(&NewMessage {
        id: MessageId::try_from(format!("{sent_at_ms}:{author}")).unwrap(),
        chat: id(chat),
        author: RecipientId::try_from(author).unwrap(),
        from_me,
        sent_at_ms,
        received_at_ms: sent_at_ms,
        body: Some("hola".into()),
        status: from_me.then_some(MessageStatus::Sent),
        attachments: Vec::new(),
        extras: NewExtras::default(),
    })
    .await
    .unwrap();
}

async fn row(db: &AppDb, chat: &str) -> (bool, bool) {
    let row = db.chat(&id(chat)).await.unwrap().unwrap();
    (row.request, row.blocked)
}

#[tokio::test]
async fn a_stranger_s_chat_is_a_request_until_accepted_or_answered() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    chat(&db, "aci:ana", ChatKind::Direct).await;
    chat(&db, "aci:bea", ChatKind::Direct).await;
    chat(&db, "group:asado", ChatKind::Group).await;
    say(&db, "aci:ana", "aci:ana", 10).await;
    say(&db, "aci:bea", "aci:bea", 10).await;
    say(&db, "group:asado", "aci:ana", 11).await;
    assert_eq!(row(&db, "aci:ana").await, (true, false));
    assert!(!db.is_accepted(&id("aci:ana")).await.unwrap());
    // Groups take no requests here yet.
    assert_eq!(row(&db, "group:asado").await, (false, false));

    let accepted = Consent {
        accepted: true,
        blocked: false,
    };
    assert!(db.set_consent(&id("aci:ana"), accepted).await.unwrap());
    assert!(
        !db.set_consent(&id("aci:ana"), accepted).await.unwrap(),
        "no change"
    );
    assert_eq!(row(&db, "aci:ana").await, (false, false));
    assert!(db.is_accepted(&id("aci:ana")).await.unwrap());

    // Answering accepts too.
    say(&db, "aci:bea", "aci:me", 20).await;
    assert_eq!(row(&db, "aci:bea").await, (false, false));
    assert!(db.is_accepted(&id("aci:bea")).await.unwrap());
    db.close().await;
}

#[tokio::test]
async fn the_block_list_replaces_who_is_blocked() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    chat(&db, "aci:ana", ChatKind::Direct).await;
    say(&db, "aci:ana", "aci:me", 10).await;
    let mut changed = db
        .set_block_list(&[id("aci:ana"), id("aci:nobody")])
        .await
        .unwrap();
    changed.sort();
    assert_eq!(changed, [id("aci:ana"), id("aci:nobody")]);
    // Blocked: no longer accepted, and not a request either.
    assert_eq!(row(&db, "aci:ana").await, (false, true));
    assert!(!db.is_accepted(&id("aci:ana")).await.unwrap());

    assert_eq!(
        db.set_block_list(&[id("aci:nobody")]).await.unwrap(),
        [id("aci:ana")]
    );
    assert_eq!(row(&db, "aci:ana").await, (false, false));
    assert!(
        db.set_block_list(&[id("aci:nobody")])
            .await
            .unwrap()
            .is_empty()
    );
    db.close().await;
}

#[tokio::test]
async fn a_removed_chat_goes_but_its_person_s_answer_stays() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    chat(&db, "aci:ana", ChatKind::Direct).await;
    say(&db, "aci:ana", "aci:ana", 10).await;
    let blocked = Consent {
        accepted: false,
        blocked: true,
    };
    db.set_consent(&id("aci:ana"), blocked).await.unwrap();
    assert!(db.remove_chat(&id("aci:ana")).await.unwrap());
    assert!(db.chat(&id("aci:ana")).await.unwrap().is_none());
    assert!(!db.remove_chat(&id("aci:ana")).await.unwrap());
    assert_eq!(db.consent(&id("aci:ana")).await.unwrap(), blocked);
    // They write again: the chat is back, still blocked.
    chat(&db, "aci:ana", ChatKind::Direct).await;
    say(&db, "aci:ana", "aci:ana", 20).await;
    assert_eq!(row(&db, "aci:ana").await, (false, true));
    db.close().await;
}

#[tokio::test]
async fn rows_built_elsewhere_get_request_and_blocked_filled() {
    // A stranger's first message is pushed from presage's store before its row is
    // saved here: filling that row must still mark it a request.
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    let mut row = crate::ChatSummary {
        id: id("aci:ana"),
        kind: ChatKind::Direct,
        title: "Ana".into(),
        last_message_preview: None,
        last_activity_ms: 0,
        unread_count: 0,
        muted_until_ms: None,
        draft: None,
        scroll_anchor: None,
        request: false,
        blocked: false,
        expire_timer_s: None,
        send_blocked: None,
        local_only: false,
    };
    db.local_state(&id("aci:ana")).await.unwrap().fill(&mut row);
    assert!(row.request && !row.blocked);
    db.set_consent(
        &id("aci:ana"),
        Consent {
            accepted: false,
            blocked: true,
        },
    )
    .await
    .unwrap();
    db.local_state(&id("aci:ana")).await.unwrap().fill(&mut row);
    assert!(!row.request && row.blocked);
    // Groups take neither.
    let mut group = crate::ChatSummary {
        id: id("group:asado"),
        kind: ChatKind::Group,
        ..row
    };
    db.local_state(&id("group:asado"))
        .await
        .unwrap()
        .fill(&mut group);
    assert!(!group.request && !group.blocked);
    db.close().await;
}
