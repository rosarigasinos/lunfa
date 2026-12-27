use super::*;
use crate::db::{
    APP_DB_FILE, Change, DbKey, NewAttachment, NewChat, NewExtras, NewMention, NewMessage,
    NewQuote, RecipientId,
};

async fn open(dir: &tempfile::TempDir) -> AppDb {
    AppDb::open(&dir.path().join(APP_DB_FILE), &DbKey::from_bytes([9; 32]))
        .await
        .unwrap()
}

fn chat_id(s: &str) -> ChatId {
    ChatId::try_from(s).unwrap()
}

fn msg_id(s: &str) -> MessageId {
    MessageId::try_from(s).unwrap()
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
        id: msg_id(&format!("{sent_at_ms}:{author}")),
        chat: chat_id(chat),
        author: RecipientId::try_from(author).unwrap(),
        from_me: author == "aci:me",
        sent_at_ms,
        received_at_ms: sent_at_ms,
        body: (!body.is_empty()).then(|| body.to_owned()),
        status: (author == "aci:me").then_some(MessageStatus::Sent),
        attachments: Vec::new(),
        extras: NewExtras::default(),
    }
}

fn attachment(content_type: &str, voice_note: bool) -> NewAttachment {
    NewAttachment {
        content_type: content_type.into(),
        size_bytes: 2048,
        width: Some(640),
        height: Some(480),
        blurhash: Some("LEHV6nWB2yk8pyo0adR*.7kCMdnj".into()),
        file_name: None,
        voice_note,
        gif: false,
        state: AttachmentState::NotDownloaded,
        pointer: Some(vec![1, 2, 3]),
    }
}

#[tokio::test]
async fn an_empty_database_has_no_chats() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    assert!(db.chats().await.unwrap().is_empty());
    db.close().await;
}

#[tokio::test]
async fn the_chat_list_is_newest_first_with_previews_and_unread_counts() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    chat(&db, "aci:ana", ChatKind::Direct, "Ana").await;
    chat(&db, "group:asado", ChatKind::Group, "Asado").await;
    chat(&db, "aci:me", ChatKind::NoteToSelf, "Note to Self").await;

    db.save_message(&text("aci:ana", "aci:ana", 10, "hola"))
        .await
        .unwrap();
    db.save_message(&text("aci:ana", "aci:ana", 20, "¿venís\n  el   sábado?"))
        .await
        .unwrap();
    db.save_message(&text("group:asado", "aci:me", 30, "llevo el vino"))
        .await
        .unwrap();
    let mut photo = text("group:asado", "aci:beto", 40, "");
    photo.attachments = vec![attachment("image/jpeg", false)];
    db.save_message(&photo).await.unwrap();
    db.mark_read(&chat_id("aci:ana"), 10).await.unwrap();

    let chats = db.chats().await.unwrap();
    let rows: Vec<_> = chats
        .iter()
        .map(|c| {
            (
                c.id.as_str(),
                c.kind,
                c.last_message_preview.as_deref(),
                c.last_activity_ms,
                c.unread_count,
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            ("group:asado", ChatKind::Group, Some("Photo"), 40, 1),
            (
                "aci:ana",
                ChatKind::Direct,
                Some("¿venís el sábado?"),
                20,
                1
            ),
            ("aci:me", ChatKind::NoteToSelf, None, 0, 0),
        ]
    );
    assert_eq!(chats.first().unwrap().title, "Asado");
    db.close().await;
}

#[tokio::test]
async fn previews_name_voice_notes_and_files_and_cut_long_text() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    chat(&db, "aci:a", ChatKind::Direct, "A").await;
    chat(&db, "aci:b", ChatKind::Direct, "B").await;
    chat(&db, "aci:c", ChatKind::Direct, "C").await;
    let mut voice = text("aci:a", "aci:a", 1, "");
    voice.attachments = vec![attachment("audio/aac", true)];
    db.save_message(&voice).await.unwrap();
    let mut file = text("aci:b", "aci:b", 2, " ");
    file.attachments = vec![attachment("application/pdf", false)];
    db.save_message(&file).await.unwrap();
    db.save_message(&text("aci:c", "aci:c", 3, &"y".repeat(500)))
        .await
        .unwrap();

    let chats = db.chats().await.unwrap();
    let preview_of = |id: &str| {
        chats
            .iter()
            .find(|c| c.id.as_str() == id)
            .and_then(|c| c.last_message_preview.clone())
            .unwrap()
    };
    assert_eq!(preview_of("aci:a"), "Voice message");
    assert_eq!(preview_of("aci:b"), "File");
    let long = preview_of("aci:c");
    assert_eq!(long.chars().count(), PREVIEW_MAX_CHARS);
    assert!(long.ends_with('…'));
    db.close().await;
}

#[tokio::test]
async fn timeline_pages_walk_back_oldest_first() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    chat(&db, "aci:ana", ChatKind::Direct, "Ana").await;
    db.save_recipient(&RecipientId::try_from("aci:ana").unwrap(), "Ana")
        .await
        .unwrap();
    for t in 1..=5 {
        let author = if t % 2 == 0 { "aci:me" } else { "aci:ana" };
        db.save_message(&text("aci:ana", author, t * 10, &format!("m{t}")))
            .await
            .unwrap();
    }
    let ana = chat_id("aci:ana");
    let texts = |page: &MessagePage| -> Vec<String> {
        page.messages.iter().map(|m| m.text.clone()).collect()
    };

    let newest = db.messages(&ana, None, 2).await.unwrap();
    assert_eq!(texts(&newest), ["m4", "m5"]);
    assert!(newest.has_more);
    let first = newest.messages.first().unwrap().id.clone();

    let older = db.messages(&ana, Some(&first), 2).await.unwrap();
    assert_eq!(texts(&older), ["m2", "m3"]);
    assert!(older.has_more);
    let first = older.messages.first().unwrap().id.clone();

    let oldest = db.messages(&ana, Some(&first), 2).await.unwrap();
    assert_eq!(texts(&oldest), ["m1"]);
    assert!(!oldest.has_more);

    // Exactly the rest: no more after it.
    let all = db.messages(&ana, None, 5).await.unwrap();
    assert_eq!(all.messages.len(), 5);
    assert!(!all.has_more);

    // Names for others' messages; status only for ours.
    let m1 = oldest.messages.first().unwrap();
    assert_eq!(
        (m1.from_me, m1.sender_name.as_deref(), m1.status),
        (false, Some("Ana"), None)
    );
    let m2 = older.messages.first().unwrap();
    assert_eq!(
        (m2.from_me, m2.sender_name.as_deref(), m2.status),
        (true, None, Some(MessageStatus::Sent))
    );
    assert_eq!(m2.chat, ana);
    db.close().await;
}

#[tokio::test]
async fn messages_with_the_same_time_keep_their_arrival_order_across_pages() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    chat(&db, "group:g", ChatKind::Group, "G").await;
    for author in ["aci:a", "aci:b", "aci:c"] {
        db.save_message(&text("group:g", author, 100, author))
            .await
            .unwrap();
    }
    let g = chat_id("group:g");
    let newest = db.messages(&g, None, 1).await.unwrap();
    assert_eq!(newest.messages.first().unwrap().text, "aci:c");
    let rest = db
        .messages(&g, Some(&newest.messages.first().unwrap().id), 10)
        .await
        .unwrap();
    let texts: Vec<_> = rest.messages.iter().map(|m| m.text.as_str()).collect();
    assert_eq!(texts, ["aci:a", "aci:b"]);
    db.close().await;
}

#[tokio::test]
async fn attachments_come_back_in_order_on_their_own_message() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    chat(&db, "aci:ana", ChatKind::Direct, "Ana").await;
    let mut album = text("aci:ana", "aci:ana", 10, "fotos");
    album.attachments = vec![
        attachment("image/jpeg", false),
        attachment("image/png", false),
    ];
    db.save_message(&album).await.unwrap();
    db.save_message(&text("aci:ana", "aci:ana", 20, "lindas, no?"))
        .await
        .unwrap();
    db.set_attachment_state(&msg_id("10:aci:ana"), 1, AttachmentState::Ready)
        .await
        .unwrap();

    let page = db.messages(&chat_id("aci:ana"), None, 10).await.unwrap();
    let [first, second] = page.messages.as_slice() else {
        panic!("expected two messages, got {}", page.messages.len());
    };
    assert!(second.attachments.is_empty());
    let got: Vec<_> = first
        .attachments
        .iter()
        .map(|a| (a.id.as_str(), a.content_type.as_str(), a.state))
        .collect();
    assert_eq!(
        got,
        [
            ("0", "image/jpeg", AttachmentState::NotDownloaded),
            ("1", "image/png", AttachmentState::Ready),
        ]
    );
    let a = first.attachments.first().unwrap();
    assert_eq!(
        (a.size_bytes, a.width, a.height, a.voice_note),
        (2048, Some(640), Some(480), false)
    );
    db.close().await;
}

#[tokio::test]
async fn one_attachment_comes_back_with_its_pointer_only_from_its_own_chat() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    chat(&db, "aci:ana", ChatKind::Direct, "Ana").await;
    chat(&db, "aci:beto", ChatKind::Direct, "Beto").await;
    let mut album = text("aci:ana", "aci:ana", 10, "fotos");
    let mut second = attachment("image/png", false);
    second.pointer = None;
    album.attachments = vec![attachment("image/jpeg", false), second];
    db.save_message(&album).await.unwrap();
    let (ana, message) = (chat_id("aci:ana"), msg_id("10:aci:ana"));
    let id = |s: &str| AttachmentId::try_from(s).unwrap();

    let first = db
        .attachment(&ana, &message, &id("0"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.summary.content_type, "image/jpeg");
    assert_eq!(first.pointer.as_deref(), Some(&[1_u8, 2, 3][..]));
    // The key never reaches a log.
    assert!(!format!("{first:?}").contains("[1, 2, 3]"));
    let second = db
        .attachment(&ana, &message, &id("1"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(second.pointer, None);

    for (chat, attachment) in [("aci:ana", "2"), ("aci:ana", "x"), ("aci:beto", "0")] {
        let found = db
            .attachment(&chat_id(chat), &message, &id(attachment))
            .await
            .unwrap();
        assert!(found.is_none(), "{chat} {attachment}");
    }
    db.close().await;
}

#[tokio::test]
async fn a_merge_fills_a_missing_pointer_and_keeps_one_already_there() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    chat(&db, "aci:ana", ChatKind::Direct, "Ana").await;
    let mut without = text("aci:ana", "aci:ana", 10, "fotos");
    let mut a = attachment("image/jpeg", false);
    a.pointer = None;
    let mut b = attachment("image/png", false);
    b.pointer = Some(vec![7]);
    without.attachments = vec![a, b];
    db.save_message(&without).await.unwrap();

    let mut again = without.clone();
    again.attachments[0].pointer = Some(vec![4, 5]);
    again.attachments[1].pointer = Some(vec![8]);
    db.save_message(&again).await.unwrap();

    let (ana, message) = (chat_id("aci:ana"), msg_id("10:aci:ana"));
    let pointer = |n: &'static str| {
        let db = db.clone();
        let (ana, message) = (ana.clone(), message.clone());
        async move {
            db.attachment(&ana, &message, &AttachmentId::try_from(n).unwrap())
                .await
                .unwrap()
                .unwrap()
                .pointer
        }
    };
    assert_eq!(pointer("0").await, Some(vec![4, 5]));
    assert_eq!(pointer("1").await, Some(vec![7]));
    db.close().await;
}

#[tokio::test]
async fn an_unknown_chat_or_anchor_is_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    chat(&db, "aci:ana", ChatKind::Direct, "Ana").await;
    chat(&db, "aci:beto", ChatKind::Direct, "Beto").await;
    db.save_message(&text("aci:beto", "aci:beto", 10, "hola"))
        .await
        .unwrap();

    let err = db
        .messages(&chat_id("aci:nadie"), None, 10)
        .await
        .unwrap_err();
    assert!(matches!(err, DbError::NotFound("chat")), "{err:?}");
    // A message from another chat is not an anchor in this one.
    let err = db
        .messages(&chat_id("aci:ana"), Some(&msg_id("10:aci:beto")), 10)
        .await
        .unwrap_err();
    assert!(matches!(err, DbError::NotFound("message")), "{err:?}");
    // A known chat with no messages is an empty page, not an error.
    let page = db.messages(&chat_id("aci:ana"), None, 10).await.unwrap();
    assert!(page.messages.is_empty() && !page.has_more);
    db.close().await;
}

#[tokio::test]
async fn a_chat_counts_as_accepted_once_we_sent_something_there() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    chat(&db, "aci:ana", ChatKind::Direct, "Ana").await;
    assert!(!db.has_sent_in(&chat_id("aci:ana")).await.unwrap(), "empty");
    db.save_message(&text("aci:ana", "aci:ana", 10, "hola, ¿te conozco?"))
        .await
        .unwrap();
    assert!(
        !db.has_sent_in(&chat_id("aci:ana")).await.unwrap(),
        "only theirs"
    );
    db.save_message(&text("aci:ana", "aci:me", 20, "sí"))
        .await
        .unwrap();
    assert!(db.has_sent_in(&chat_id("aci:ana")).await.unwrap());
    assert!(!db.has_sent_in(&chat_id("aci:nobody")).await.unwrap());
    db.close().await;
}

#[tokio::test]
async fn what_was_written_survives_a_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    chat(&db, "aci:ana", ChatKind::Direct, "Ana").await;
    db.save_message(&text("aci:ana", "aci:ana", 10, "hola"))
        .await
        .unwrap();
    let before = (
        db.chats().await.unwrap(),
        db.messages(&chat_id("aci:ana"), None, 10).await.unwrap(),
    );
    db.close().await;

    let db = open(&dir).await;
    let after = (
        db.chats().await.unwrap(),
        db.messages(&chat_id("aci:ana"), None, 10).await.unwrap(),
    );
    assert_eq!(before, after);
    db.close().await;
}

// ---------------------------------------------------------------- #32: message extras

fn mention(start: u32, who: &str) -> NewMention {
    NewMention {
        start,
        length: 1,
        recipient: RecipientId::try_from(who).unwrap(),
    }
}

fn r(id: &str) -> RecipientId {
    RecipientId::try_from(id).unwrap()
}

async fn group_with_names(db: &AppDb) {
    chat(db, "group:asado", ChatKind::Group, "Asado").await;
    db.set_me(&r("aci:me")).await.unwrap();
    for (id, name) in [("aci:ana", "Ana"), ("aci:beto", "Beto")] {
        db.save_recipient(&r(id), name).await.unwrap();
    }
}

async fn page(db: &AppDb) -> Vec<crate::chat::Message> {
    db.messages(&chat_id("group:asado"), None, 50)
        .await
        .unwrap()
        .messages
}

#[tokio::test]
async fn replies_reactions_mentions_and_kinds_read_back() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    group_with_names(&db).await;
    db.save_message(&text("group:asado", "aci:ana", 10, "¿vamos?"))
        .await
        .unwrap();
    let mut reply = text("group:asado", "aci:beto", 20, "\u{FFFC} y yo");
    reply.extras.quote = Some(NewQuote {
        author: Some(r("aci:ana")),
        sent_at_ms: 10,
        text: "¿vamos?".into(),
        has_attachments: false,
    });
    reply.extras.mentions = vec![mention(0, "aci:me")];
    db.save_message(&reply).await.unwrap();
    let mut sticker = text("group:asado", "aci:me", 30, "😂");
    sticker.extras.kind = MessageKind::Sticker;
    let mut orphan = text("group:asado", "aci:ana", 40, "sí");
    orphan.extras.quote = Some(NewQuote {
        author: Some(r("aci:me")),
        sent_at_ms: 5,
        text: "viejo".into(),
        has_attachments: true,
    });
    db.save_message(&sticker).await.unwrap();
    db.save_message(&orphan).await.unwrap();
    let ana_10 = msg_id("10:aci:ana");
    assert!(
        db.save_reaction(&ana_10, &r("aci:beto"), "👍", 21)
            .await
            .unwrap()
    );
    assert!(
        db.save_reaction(&ana_10, &r("aci:me"), "❤️", 22)
            .await
            .unwrap()
    );
    assert!(
        db.save_reaction(&ana_10, &r("aci:ana"), "😮", 23)
            .await
            .unwrap()
    );
    assert!(
        db.remove_reaction(&ana_10, &r("aci:ana"), 24)
            .await
            .unwrap()
    );

    let messages = page(&db).await;
    let [first, reply, sticker, orphan] = messages.as_slice() else {
        panic!("four messages: {messages:?}");
    };
    let reactions: Vec<_> = first
        .extras
        .reactions
        .iter()
        .map(|x| (x.emoji.as_str(), x.from_me, x.sender_name.as_deref()))
        .collect();
    assert_eq!(
        reactions,
        [("👍", false, Some("Beto")), ("❤️", true, None)],
        "oldest first, removals left out"
    );
    let quote = reply.extras.quote.as_ref().unwrap();
    assert_eq!(quote.message, Some(ana_10));
    assert_eq!(quote.sender_name.as_deref(), Some("Ana"));
    assert!(!quote.from_me);
    let mentions = &reply.extras.mentions;
    assert_eq!(mentions.len(), 1);
    assert!(mentions[0].is_me);
    assert_eq!((mentions[0].start, mentions[0].length), (0, 1));
    assert_eq!(sticker.extras.kind, MessageKind::Sticker);
    let quote = orphan.extras.quote.as_ref().unwrap();
    assert_eq!(quote.message, None, "not on this device");
    assert!(quote.from_me && quote.sender_name.is_none() && quote.has_attachments);
    assert_eq!(first.extras.kind, MessageKind::Text);
    db.close().await;
}

#[tokio::test]
async fn only_the_author_edits_or_deletes_and_newer_edits_win() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    group_with_names(&db).await;
    let mut original = text("group:asado", "aci:ana", 10, "llevo pan");
    original.attachments = vec![attachment("image/jpeg", false)];
    db.save_message(&original).await.unwrap();
    let id = msg_id("10:aci:ana");
    let ana = r("aci:ana");

    let edit = |body: &'static str, at: u64, who: RecipientId| {
        let db = &db;
        let id = id.clone();
        async move {
            db.edit_message(&id, &who, body, &[mention(0, "aci:beto")], at, at)
                .await
                .unwrap()
        }
    };
    assert_eq!(
        edit("\u{FFFC} llevo pan y vino", 30, ana.clone()).await,
        Change::Applied
    );
    assert_eq!(edit("más viejo", 20, ana.clone()).await, Change::Ignored);
    assert_eq!(edit("no es mío", 40, r("aci:beto")).await, Change::Ignored);
    let edited = page(&db).await.remove(0);
    assert_eq!(edited.text, "\u{FFFC} llevo pan y vino");
    assert_eq!(edited.extras.edited_at_ms, Some(30));
    assert_eq!(edited.extras.mentions[0].name, "Beto");

    assert_eq!(
        db.delete_message(&id, &r("aci:beto"), 50, 50)
            .await
            .unwrap(),
        Change::Ignored
    );
    assert_eq!(
        db.delete_message(&id, &ana, 50, 50).await.unwrap(),
        Change::Applied
    );
    assert_eq!(edit("después", 60, ana.clone()).await, Change::Ignored);
    let deleted = page(&db).await.remove(0);
    assert!(deleted.extras.deleted);
    assert!(deleted.text.is_empty() && deleted.attachments.is_empty());
    assert!(deleted.extras.mentions.is_empty());
    db.close().await;
}

#[tokio::test]
async fn changes_that_arrive_first_wait_for_their_message() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    group_with_names(&db).await;
    let (ana, beto) = (r("aci:ana"), r("aci:beto"));
    let first = msg_id("10:aci:ana");
    let second = msg_id("20:aci:ana");

    assert!(!db.save_reaction(&first, &beto, "👍", 12).await.unwrap());
    assert_eq!(
        db.edit_message(&first, &ana, "editado", &[], 15, 15)
            .await
            .unwrap(),
        Change::Pending
    );
    // Someone else's delete waits too, but is dropped when the message shows its author.
    assert_eq!(
        db.delete_message(&first, &beto, 16, 16).await.unwrap(),
        Change::Pending
    );
    assert_eq!(
        db.delete_message(&second, &ana, 25, 25).await.unwrap(),
        Change::Pending
    );

    db.save_message(&text("group:asado", "aci:ana", 10, "original"))
        .await
        .unwrap();
    db.save_message(&text("group:asado", "aci:ana", 20, "se borra"))
        .await
        .unwrap();
    let messages = page(&db).await;
    assert_eq!(messages[0].text, "editado");
    assert_eq!(messages[0].extras.edited_at_ms, Some(15));
    assert!(!messages[0].extras.deleted, "only the author deletes");
    assert_eq!(messages[0].extras.reactions[0].emoji, "👍");
    assert!(messages[1].extras.deleted);
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM pending_changes")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(left, 0, "applied changes are forgotten");
    db.close().await;
}

#[tokio::test]
async fn the_same_message_again_fills_a_missing_quote_but_never_undeletes() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    group_with_names(&db).await;
    db.save_message(&text("group:asado", "aci:ana", 10, "hola"))
        .await
        .unwrap();
    let mut again = text("group:asado", "aci:ana", 10, "hola");
    again.extras.quote = Some(NewQuote {
        author: None,
        sent_at_ms: 1,
        text: "antes".into(),
        has_attachments: false,
    });
    db.save_message(&again).await.unwrap();
    assert_eq!(
        page(&db).await[0].extras.quote.as_ref().unwrap().text,
        "antes"
    );

    db.delete_message(&msg_id("10:aci:ana"), &r("aci:ana"), 20, 20)
        .await
        .unwrap();
    db.save_message(&text("group:asado", "aci:ana", 10, "hola"))
        .await
        .unwrap();
    let after = page(&db).await.remove(0);
    assert!(after.extras.deleted);
    assert!(
        after.text.is_empty(),
        "an import can't bring a deleted text back"
    );
    db.close().await;
}

#[tokio::test]
async fn group_changes_and_calls_do_not_count_as_unread() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    chat(&db, "group:asado", ChatKind::Group, "Asado").await;
    let mut updated = text("group:asado", "aci:ana", 10, "The group was updated");
    updated.extras.kind = MessageKind::GroupUpdate;
    let mut call = text("group:asado", "aci:beto", 20, "Incoming voice call");
    call.extras.kind = MessageKind::Call;
    for message in [&updated, &call, &text("group:asado", "aci:ana", 30, "hola")] {
        db.save_message(message).await.unwrap();
    }
    let chats = db.chats().await.unwrap();
    assert_eq!(chats.first().unwrap().unread_count, 1);
    db.close().await;
}

#[tokio::test]
async fn messages_read_between_two_marks_are_others_newest_first_capped() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    chat(&db, "group:asado", ChatKind::Group, "Asado").await;
    for (author, sent) in [
        ("aci:ana", 10),
        ("aci:me", 20),
        ("aci:beto", 30),
        ("aci:ana", 40),
        ("aci:beto", 50),
    ] {
        db.save_message(&text("group:asado", author, sent, "x"))
            .await
            .unwrap();
    }
    let mut call = text("group:asado", "aci:ana", 45, "");
    call.extras.kind = MessageKind::Call;
    call.body = Some("Incoming voice call".into());
    db.save_message(&call).await.unwrap();
    let ids = |v: Vec<MessageId>| {
        v.iter()
            .map(|id| id.as_str().to_owned())
            .collect::<Vec<_>>()
    };

    let group = chat_id("group:asado");
    assert_eq!(
        ids(db.incoming_between(&group, 10, 40, 100).await.unwrap()),
        ["30:aci:beto", "40:aci:ana"]
    );
    // Capped to the newest.
    assert_eq!(
        ids(db.incoming_between(&group, 0, 50, 2).await.unwrap()),
        ["40:aci:ana", "50:aci:beto"]
    );
    assert!(
        db.incoming_between(&group, 50, 50, 10)
            .await
            .unwrap()
            .is_empty()
    );

    let row = db.chat(&group).await.unwrap().unwrap();
    assert_eq!(row.title, "Asado");
    // The same row the chat list has, read on its own.
    let listed = db
        .chats()
        .await
        .unwrap()
        .into_iter()
        .find(|c| c.id == group);
    assert_eq!(Some(&row), listed.as_ref());
    assert!(db.chat(&chat_id("aci:nadie")).await.unwrap().is_none());
    db.close().await;
}

#[tokio::test]
async fn a_history_edit_counts_only_from_the_author_and_never_waits() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    group_with_names(&db).await;
    db.save_message(&text("group:asado", "aci:ana", 10, "llevo pan"))
        .await
        .unwrap();
    let id = msg_id("10:aci:ana");
    let ana = r("aci:ana");
    let mut batch = db.batch().await.unwrap();
    assert_eq!(
        batch
            .mark_edited(&id, &r("aci:beto"), "no es mío", &[], 30)
            .await
            .unwrap(),
        Change::Ignored
    );
    assert_eq!(
        batch
            .mark_edited(&msg_id("20:aci:ana"), &ana, "todavía no está", &[], 30)
            .await
            .unwrap(),
        Change::Ignored,
        "history has no later copy to wait for"
    );
    assert_eq!(
        batch
            .mark_edited(&id, &ana, "llevo pan y vino", &[], 30)
            .await
            .unwrap(),
        Change::Applied
    );
    assert_eq!(
        batch
            .mark_edited(&id, &ana, "más viejo", &[], 20)
            .await
            .unwrap(),
        Change::Ignored
    );
    batch.commit().await.unwrap();
    let edited = page(&db).await.remove(0);
    assert_eq!(edited.text, "llevo pan y vino");
    assert_eq!(edited.extras.edited_at_ms, Some(30));
    db.close().await;
}

#[tokio::test]
async fn pages_from_a_message_walk_forward_oldest_first() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    chat(&db, "aci:ana", ChatKind::Direct, "Ana").await;
    chat(&db, "aci:beto", ChatKind::Direct, "Beto").await;
    for t in 1..=5 {
        db.save_message(&text("aci:ana", "aci:ana", t * 10, &format!("m{t}")))
            .await
            .unwrap();
    }
    // Same time as m3, arrived later: after it, in arrival order.
    db.save_message(&text("aci:ana", "aci:me", 30, "m3b"))
        .await
        .unwrap();
    db.save_message(&text("aci:beto", "aci:beto", 25, "elsewhere"))
        .await
        .unwrap();
    let ana = chat_id("aci:ana");
    let texts = |page: &NewerPage| -> Vec<String> {
        page.messages.iter().map(|m| m.text.clone()).collect()
    };

    let from = db
        .messages_from(&ana, &msg_id("20:aci:ana"), 3)
        .await
        .unwrap();
    assert_eq!(texts(&from), ["m2", "m3", "m3b"]);
    assert!(from.has_newer);

    let next = from.messages.last().unwrap().id.clone();
    let rest = db.messages_from(&ana, &next, 10).await.unwrap();
    assert_eq!(texts(&rest), ["m3b", "m4", "m5"]);
    assert!(!rest.has_newer);

    // Exactly to the newest: nothing newer.
    let exact = db
        .messages_from(&ana, &msg_id("40:aci:ana"), 2)
        .await
        .unwrap();
    assert_eq!(texts(&exact), ["m4", "m5"]);
    assert!(!exact.has_newer);

    // Older pages still go the other way, and `message` still finds one message.
    let older = db
        .messages(&ana, Some(&msg_id("40:aci:ana")), 2)
        .await
        .unwrap();
    assert_eq!(
        older
            .messages
            .iter()
            .map(|m| m.text.as_str())
            .collect::<Vec<_>>(),
        ["m3", "m3b"]
    );
    let one = db.message(&msg_id("30:aci:me")).await.unwrap().unwrap();
    assert_eq!(one.text, "m3b");

    let err = db
        .messages_from(&chat_id("aci:nadie"), &msg_id("10:aci:ana"), 10)
        .await
        .unwrap_err();
    assert!(matches!(err, DbError::NotFound("chat")), "{err:?}");
    // A message from another chat is not an anchor in this one.
    let err = db
        .messages_from(&ana, &msg_id("25:aci:beto"), 10)
        .await
        .unwrap_err();
    assert!(matches!(err, DbError::NotFound("message")), "{err:?}");
    db.close().await;
}

#[tokio::test]
async fn the_chat_list_and_quotes_name_whom_a_message_mentions() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    group_with_names(&db).await;
    let mut asks = text("group:asado", "aci:ana", 10, "Che \u{FFFC} traé hielo");
    asks.extras.mentions = vec![mention(4, "aci:beto")];
    db.save_message(&asks).await.unwrap();
    let chats = db.chats().await.unwrap();
    let group = chats
        .iter()
        .find(|c| c.id.as_str() == "group:asado")
        .unwrap();
    assert_eq!(
        group.last_message_preview.as_deref(),
        Some("Che @Beto traé hielo")
    );

    // A reply quotes it with the name; one quoting a message we don't have drops the mark.
    let mut reply = text("group:asado", "aci:beto", 20, "dale");
    reply.extras.quote = Some(NewQuote {
        author: Some(r("aci:ana")),
        sent_at_ms: 10,
        text: "Che \u{FFFC} traé hielo".into(),
        has_attachments: false,
    });
    let mut lost = text("group:asado", "aci:beto", 30, "¿qué?");
    lost.extras.quote = Some(NewQuote {
        author: Some(r("aci:ana")),
        sent_at_ms: 1,
        text: "\u{FFFC} vení".into(),
        has_attachments: false,
    });
    db.save_message(&reply).await.unwrap();
    db.save_message(&lost).await.unwrap();
    let quotes: Vec<String> = page(&db)
        .await
        .into_iter()
        .filter_map(|m| m.extras.quote.map(|q| q.text))
        .collect();
    assert_eq!(quotes, ["Che @Beto traé hielo", " vení"]);
    db.close().await;
}
