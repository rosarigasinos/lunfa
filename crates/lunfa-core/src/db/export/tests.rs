use super::*;
use crate::db::{
    APP_DB_FILE, DbKey, NewChat, NewExtras, NewMention, NewMessage, NewQuote, RecipientId,
};

async fn open(dir: &tempfile::TempDir) -> AppDb {
    AppDb::open(&dir.path().join(APP_DB_FILE), &DbKey::from_bytes([9; 32]))
        .await
        .unwrap()
}

fn chat_id(s: &str) -> ChatId {
    ChatId::try_from(s).unwrap()
}

fn person(s: &str) -> RecipientId {
    RecipientId::try_from(s).unwrap()
}

async fn chat(db: &AppDb, id: &str, kind: ChatKind, title: &str) {
    db.save_chat(&NewChat {
        id: chat_id(id),
        kind,
        title: title.into(),
    })
    .await
    .unwrap();
}

fn text(chat: &str, author: &str, sent_at_ms: u64, body: &str) -> NewMessage {
    NewMessage {
        id: crate::chat::MessageId::try_from(format!("{sent_at_ms}:{author}")).unwrap(),
        chat: chat_id(chat),
        author: person(author),
        from_me: author == "aci:me",
        sent_at_ms,
        received_at_ms: sent_at_ms + 1,
        body: Some(body.to_owned()),
        status: (author == "aci:me").then_some(MessageStatus::Delivered),
        attachments: Vec::new(),
        extras: NewExtras::default(),
    }
}

#[tokio::test]
async fn the_history_comes_out_in_time_order_with_its_extras() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    chat(&db, "aci:ana", ChatKind::Direct, "Ana").await;
    chat(&db, "group:asado", ChatKind::Group, "Asado").await;
    db.save_message(&text("aci:ana", "aci:ana", 30, "hola"))
        .await
        .unwrap();
    db.save_message(&text(
        "group:asado",
        "aci:beto",
        10,
        "¿quién trae el carbón?",
    ))
    .await
    .unwrap();
    let mut reply = text("group:asado", "aci:me", 20, "yo, @Beto");
    reply.extras.quote = Some(NewQuote {
        author: Some(person("aci:beto")),
        sent_at_ms: 10,
        text: "¿quién trae el carbón?".to_owned(),
        has_attachments: false,
    });
    reply.extras.mentions = vec![NewMention {
        start: 4,
        length: 5,
        recipient: person("aci:beto"),
    }];
    db.save_message(&reply).await.unwrap();
    let reply_id = reply.id.clone();
    db.save_reaction(&reply_id, &person("aci:ana"), "👍", 25)
        .await
        .unwrap();
    db.mark_read(&chat_id("group:asado"), 10).await.unwrap();

    let order = db.export_order().await.unwrap();
    let messages = db.export_messages(&order).await.unwrap();
    let rows: Vec<_> = messages
        .iter()
        .map(|m| {
            (
                m.chat.as_str(),
                m.author.as_str(),
                m.sent_at_ms,
                m.from_me,
                m.read,
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            ("group:asado", "aci:beto", 10, false, true),
            ("group:asado", "aci:me", 20, true, false),
            ("aci:ana", "aci:ana", 30, false, false),
        ]
    );
    let reply = messages.get(1).unwrap();
    assert_eq!(reply.status, Some(MessageStatus::Delivered));
    assert_eq!(reply.received_at_ms, 21);
    let quote = reply.quote.as_ref().unwrap();
    assert_eq!((quote.author.as_str(), quote.sent_at_ms), ("aci:beto", 10));
    assert_eq!(
        reply.reactions,
        [ExportReaction {
            author: "aci:ana".to_owned(),
            emoji: "👍".to_owned(),
            sent_at_ms: 25,
        }]
    );
    assert_eq!(
        reply.mentions.first().map(|m| m.recipient.as_str()),
        Some("aci:beto")
    );

    let mut people = db.export_people().await.unwrap();
    people.sort();
    assert_eq!(people, ["aci:ana", "aci:beto", "aci:me"]);

    let chats = db.export_chats().await.unwrap();
    let kinds: Vec<_> = chats
        .iter()
        .map(|c| (c.id.as_str(), c.kind, c.accepted))
        .collect();
    assert_eq!(
        kinds,
        [
            ("aci:ana", ChatKind::Direct, false),
            ("group:asado", ChatKind::Group, true),
        ]
    );
    // A page asked for twice, or for a message gone since, has each message once.
    let again = db
        .export_messages(&[order[0], order[0], 9_999])
        .await
        .unwrap();
    assert_eq!(again.len(), 1);
    db.close().await;
}

#[tokio::test]
async fn the_media_root_key_is_kept_once_known() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    assert!(db.media_root_key().await.unwrap().is_none());
    db.set_media_root_key(&[1; 32]).await.unwrap();
    db.set_media_root_key(&[2; 32]).await.unwrap();
    assert_eq!(*db.media_root_key().await.unwrap().unwrap(), [2; 32]);
    db.close().await;
}
