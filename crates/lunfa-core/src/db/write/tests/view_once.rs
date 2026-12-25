//! View-once media (#38): opened once, then nothing of it is kept or taken back.

use super::*;
use crate::AttachmentId;

fn view_once(mut message: NewMessage) -> NewMessage {
    message.attachments = vec![photo()];
    message.extras.view_once = true;
    message
}

#[tokio::test]
async fn viewed_media_loses_its_attachment_for_good() {
    let dir = tempfile::tempdir().unwrap();
    let db = with_chat(&dir).await;
    let theirs = view_once(from_ana(1000, None));
    db.save_message(&theirs).await.unwrap();
    let id = MessageId::try_from("1000:aci:ana").unwrap();
    assert!(db.is_view_once(&id).await.unwrap());
    let unopened = db.message(&id).await.unwrap().unwrap();
    assert!(unopened.extras.view_once && !unopened.extras.viewed);
    assert_eq!(unopened.attachments.len(), 1, "listed, to say what it is");
    assert!(
        db.attachment(
            &chat_id("aci:ana"),
            &id,
            &AttachmentId::try_from("0").unwrap()
        )
        .await
        .unwrap()
        .is_some()
    );

    assert!(db.mark_viewed(&id).await.unwrap());
    assert!(!db.mark_viewed(&id).await.unwrap(), "only once");
    let viewed = db.message(&id).await.unwrap().unwrap();
    assert!(viewed.extras.view_once && viewed.extras.viewed);
    assert!(viewed.attachments.is_empty());
    assert!(
        db.attachment(
            &chat_id("aci:ana"),
            &id,
            &AttachmentId::try_from("0").unwrap()
        )
        .await
        .unwrap()
        .is_none(),
        "pointer and key gone"
    );

    // Seen again (a backfill, a re-delivery): nothing comes back.
    db.save_message(&theirs).await.unwrap();
    let again = db.message(&id).await.unwrap().unwrap();
    assert!(again.extras.viewed && again.attachments.is_empty());

    // Ours is viewed from the start and keeps nothing.
    let mut ours = view_once(mine(2000, Some(MessageStatus::Sent)));
    ours.extras.viewed = true;
    ours.body = None;
    db.save_message(&ours).await.unwrap();
    let ours = db
        .message(&MessageId::try_from("2000:aci:me").unwrap())
        .await
        .unwrap()
        .unwrap();
    assert!(ours.extras.viewed && ours.attachments.is_empty());
    let row = db.chat(&chat_id("aci:ana")).await.unwrap().unwrap();
    assert_eq!(row.last_message_preview.as_deref(), Some("View-once media"));
    db.close().await;
}

#[tokio::test]
async fn a_view_once_seen_first_as_plain_is_marked_on_merge() {
    let dir = tempfile::tempdir().unwrap();
    let db = with_chat(&dir).await;
    let mut plain = from_ana(1000, None);
    plain.attachments = vec![photo()];
    db.save_message(&plain).await.unwrap();
    let mut viewed = view_once(from_ana(1000, None));
    viewed.extras.viewed = true;
    db.save_message(&viewed).await.unwrap();
    let id = MessageId::try_from("1000:aci:ana").unwrap();
    let merged = db.message(&id).await.unwrap().unwrap();
    assert!(merged.extras.view_once && merged.extras.viewed);
    assert!(merged.attachments.is_empty());
    db.close().await;
}

#[tokio::test]
async fn viewed_media_keeps_none_of_its_text() {
    let dir = tempfile::tempdir().unwrap();
    let db = with_chat(&dir).await;
    let mut theirs = view_once(from_ana(1000, Some("solo para vos")));
    theirs.extras.quote = Some(NewQuote {
        author: Some(who("aci:me")),
        sent_at_ms: 500,
        text: "¿me mandás la foto?".into(),
        has_attachments: false,
    });
    theirs.extras.mentions = vec![NewMention {
        start: 0,
        length: 4,
        recipient: who("aci:me"),
    }];
    db.save_message(&theirs).await.unwrap();
    let id = MessageId::try_from("1000:aci:ana").unwrap();
    let indexed = |db: &AppDb| {
        let pool = db.pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM messages_fts WHERE messages_fts MATCH 'vos'",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    assert_eq!(indexed(&db).await, 1);

    assert!(db.mark_viewed(&id).await.unwrap());
    let viewed = db.message(&id).await.unwrap().unwrap();
    assert_eq!(viewed.text, "");
    assert!(viewed.extras.quote.is_none());
    assert!(viewed.extras.mentions.is_empty());
    assert_eq!(indexed(&db).await, 0, "gone from search too");

    // Seen again (a backfill, a re-delivery): the text doesn't come back.
    db.save_message(&theirs).await.unwrap();
    let again = db.message(&id).await.unwrap().unwrap();
    assert_eq!(again.text, "");
    assert!(again.extras.quote.is_none() && again.extras.mentions.is_empty());
    assert_eq!(indexed(&db).await, 0);

    // Opened on the phone before it arrived: saved without its text.
    let mut early = view_once(from_ana(2000, Some("otra")));
    early.extras.viewed = true;
    db.save_message(&early).await.unwrap();
    let early = db
        .message(&MessageId::try_from("2000:aci:ana").unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(early.text, "");
    db.close().await;
}
