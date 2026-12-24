//! Disappearing messages (#38): timers, when they start, and what goes with a message.

use super::*;

const MIN: u64 = 60_000;

fn disappearing(mut message: NewMessage, timer_s: u32) -> NewMessage {
    message.extras.expire_timer_s = Some(timer_s);
    message
}

async fn expiry_of(db: &AppDb, id: &str) -> Option<i64> {
    sqlx::query_scalar("SELECT expires_at_ms FROM messages WHERE id = ?")
        .bind(id)
        .fetch_one(db.pool())
        .await
        .unwrap()
}

async fn count(db: &AppDb, sql: &'static str, bind: &str) -> i64 {
    sqlx::query_scalar(sql)
        .bind(bind)
        .fetch_one(db.pool())
        .await
        .unwrap()
}

#[tokio::test]
async fn ours_start_at_once_and_theirs_once_read() {
    let dir = tempfile::tempdir().unwrap();
    let db = with_chat(&dir).await;
    let now = u64::try_from(now_ms()).unwrap();
    db.save_message(&disappearing(mine(now - MIN, None), 60))
        .await
        .unwrap();
    db.save_message(&disappearing(from_ana(now - 2 * MIN, Some("hola")), 300))
        .await
        .unwrap();
    db.save_message(&from_ana(now - 3 * MIN, Some("plain")))
        .await
        .unwrap();

    let mine_id = format!("{}:aci:me", now - MIN);
    let theirs = format!("{}:aci:ana", now - 2 * MIN);
    assert_eq!(
        expiry_of(&db, &mine_id).await,
        Some(i64::try_from(now).unwrap())
    );
    assert_eq!(expiry_of(&db, &theirs).await, None, "unread: not started");
    assert_eq!(db.next_expiry().await.unwrap(), Some(now));

    db.mark_read(&chat_id("aci:ana"), now - 2 * MIN)
        .await
        .unwrap();
    let started = expiry_of(&db, &theirs).await.unwrap();
    let read_at = i64::try_from(now).unwrap();
    assert!(
        (read_at + 300_000..read_at + 360_000).contains(&started),
        "the whole timer from when it was read"
    );
    assert_eq!(
        expiry_of(&db, &format!("{}:aci:ana", now - 3 * MIN)).await,
        None,
        "no timer, never expires"
    );
    db.close().await;
}

#[tokio::test]
async fn an_already_read_message_starts_when_saved() {
    let dir = tempfile::tempdir().unwrap();
    let db = with_chat(&dir).await;
    let now = u64::try_from(now_ms()).unwrap();
    db.mark_read(&chat_id("aci:ana"), now).await.unwrap();
    db.save_message(&disappearing(from_ana(now - MIN, Some("hola")), 60))
        .await
        .unwrap();
    assert!(
        expiry_of(&db, &format!("{}:aci:ana", now - MIN))
            .await
            .is_some()
    );
    db.close().await;
}

#[tokio::test]
async fn an_expired_message_goes_with_everything_that_shows_it() {
    let dir = tempfile::tempdir().unwrap();
    let db = with_chat(&dir).await;
    let now = u64::try_from(now_ms()).unwrap();
    let mut secret = disappearing(mine(now - 2 * MIN, None), 60);
    secret.body = Some("secreto".into());
    secret.attachments = vec![photo()];
    db.save_message(&secret).await.unwrap();
    // A reply that quotes it, and a reaction to it.
    let mut reply = from_ana(now - MIN, Some("ok"));
    reply.extras.quote = Some(NewQuote {
        author: Some(who("aci:me")),
        sent_at_ms: now - 2 * MIN,
        text: "secreto".into(),
        has_attachments: true,
    });
    db.save_message(&reply).await.unwrap();
    let secret_id = msg_id(&format!("{}:aci:me", now - 2 * MIN));
    db.save_reaction(&secret_id, &who("aci:ana"), "👍", now)
        .await
        .unwrap();

    let gone = db.remove_expired(now).await.unwrap();
    assert_eq!(gone.removed, vec![(chat_id("aci:ana"), secret_id.clone())]);
    assert_eq!(
        gone.requoted,
        vec![msg_id(&format!("{}:aci:ana", now - MIN))]
    );
    assert_eq!(
        count(
            &db,
            "SELECT count(*) FROM messages WHERE id = ?",
            secret_id.as_str()
        )
        .await,
        0
    );
    assert_eq!(
        count(
            &db,
            "SELECT count(*) FROM messages_fts WHERE messages_fts MATCH ?",
            "secreto"
        )
        .await,
        0,
        "search can't find it"
    );
    assert_eq!(scalar_i64(&db, "SELECT count(*) FROM attachments").await, 0);
    assert_eq!(scalar_i64(&db, "SELECT count(*) FROM reactions").await, 0);
    let quote: Option<String> = sqlx::query_scalar("SELECT quote_text FROM messages WHERE id = ?")
        .bind(format!("{}:aci:ana", now - MIN))
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(quote, None, "the reply keeps no copy of the text");
    let row = db.chat(&chat_id("aci:ana")).await.unwrap().unwrap();
    assert_eq!(row.last_message_preview.as_deref(), Some("ok"));
    assert_eq!(db.next_expiry().await.unwrap(), None);
    assert_eq!(db.remove_expired(now).await.unwrap(), Expired::default());
    db.close().await;
}

#[tokio::test]
async fn a_message_saved_before_timers_gets_one_later() {
    let dir = tempfile::tempdir().unwrap();
    let db = with_chat(&dir).await;
    let now = u64::try_from(now_ms()).unwrap();
    db.save_message(&mine(now - 10 * MIN, None)).await.unwrap();
    let id = msg_id(&format!("{}:aci:me", now - 10 * MIN));
    assert!(db.set_expire_timer(&id, 60).await.unwrap());
    assert_eq!(
        expiry_of(&db, id.as_str()).await,
        Some(i64::try_from(now - 9 * MIN).unwrap()),
        "ours: from when we sent it, so already due"
    );
    // A second timer never replaces the first.
    db.set_expire_timer(&id, 3600).await.unwrap();
    assert_eq!(
        expiry_of(&db, id.as_str()).await,
        Some(i64::try_from(now - 9 * MIN).unwrap())
    );
    assert!(
        !db.set_expire_timer(&msg_id("1:aci:nobody"), 60)
            .await
            .unwrap()
    );
    db.close().await;
}

#[tokio::test]
async fn a_timer_notice_reads_back_with_its_timer_and_words() {
    let dir = tempfile::tempdir().unwrap();
    let db = with_chat(&dir).await;
    let chat = chat_id("aci:ana");
    for (mut notice, timer) in [
        (from_ana(10, None), Some(3600)),
        (mine(20, Some(MessageStatus::Sent)), None),
    ] {
        notice.body = None;
        notice.extras.kind = MessageKind::TimerChange;
        notice.extras.expire_timer_s = timer;
        db.save_message(&notice).await.unwrap();
    }
    assert!(db.set_chat_timer(&chat, Some(3600), 2).await.unwrap());
    assert!(
        !db.set_chat_timer(&chat, Some(3600), 2).await.unwrap(),
        "no change"
    );
    assert!(
        !db.set_chat_timer(&chat, None, 1).await.unwrap(),
        "an older version is stale"
    );
    assert_eq!(db.chat_timer(&chat).await.unwrap(), Some((Some(3600), 2)));
    let row = db.chat(&chat).await.unwrap().unwrap();
    assert_eq!(row.expire_timer_s, Some(3600));
    // Notices never count as unread.
    assert_eq!(row.unread_count, 0);
    let page = db.messages(&chat, None, 10).await.unwrap();
    let [theirs, ours] = page.messages.as_slice() else {
        panic!("two notices");
    };
    assert_eq!(theirs.extras.kind, MessageKind::TimerChange);
    assert_eq!(theirs.extras.expire_timer_s, Some(3600));
    assert_eq!(theirs.extras.expires_at_ms, None, "no timer of its own");
    assert!(
        theirs.text.ends_with("set disappearing messages to 1 hour"),
        "{}",
        theirs.text
    );
    assert_eq!(ours.extras.expire_timer_s, None);
    assert_eq!(ours.text, "You turned off disappearing messages");
    assert!(db.set_chat_timer(&chat, None, 3).await.unwrap());
    assert_eq!(db.chat(&chat).await.unwrap().unwrap().expire_timer_s, None);
    db.close().await;
}
