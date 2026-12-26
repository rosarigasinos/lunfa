// Replies to stories in Link & Sync history (#32).

use super::*;

/// A `DirectStoryReplyMessage` with a text reply or an emoji.
fn story_reply(text: Option<&str>, emoji: Option<&str>) -> Vec<u8> {
    let mut m = Vec::new();
    if let Some(text) = text {
        let mut t = Vec::new();
        field(&mut t, 1, text.as_bytes());
        let mut reply = Vec::new();
        field(&mut reply, 1, &t);
        field(&mut m, 1, &reply);
    }
    if let Some(emoji) = emoji {
        field(&mut m, 2, emoji.as_bytes());
    }
    m
}

fn as_story_reply(mut item: Item) -> Item {
    item.kind = 19;
    item
}

#[tokio::test]
async fn story_replies_come_in_quoting_whose_story_it_was() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    let mut f = Vec::new();
    recipient(&mut f, 1, 5, &[]);
    recipient(&mut f, 2, 2, &contact(ANA, "Ana"));
    recipient(&mut f, 3, 3, &group("Asado"));
    chat(&mut f, 10, 2);
    chat(&mut f, 11, 3);
    // Ana answers our story; we react to hers; an empty one; one in a group.
    as_story_reply(Item::incoming(
        10,
        2,
        1000,
        story_reply(Some("¡qué lindo!"), None),
    ))
    .write(&mut f);
    as_story_reply(Item::outgoing(10, 2000, 3, story_reply(None, Some("❤️")))).write(&mut f);
    as_story_reply(Item::incoming(10, 2, 3000, story_reply(None, None))).write(&mut f);
    as_story_reply(Item::incoming(11, 2, 4000, story_reply(Some("hola"), None))).write(&mut f);
    let report = import(&*archive(&f), me(), &db, None).await.unwrap();
    assert_eq!(report.messages_inserted, 2);
    assert_eq!(report.skipped.get("empty"), Some(&1));
    assert_eq!(report.skipped.get("story_reply_not_direct"), Some(&1));

    let ana = Chat::Direct(Aci::from_uuid_bytes(ANA).into()).id().unwrap();
    let page = db.messages(&ana, None, 10).await.unwrap();
    let rows: Vec<_> = page
        .messages
        .iter()
        .map(|m| {
            let quote = m.extras.quote.as_ref().unwrap();
            (
                m.text.as_str(),
                m.extras.kind,
                quote.from_me,
                quote.message.is_none(),
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            ("¡qué lindo!", MessageKind::StoryReply, true, true),
            ("❤️", MessageKind::StoryReply, false, true),
        ]
    );
    assert_eq!(
        page.messages[1]
            .extras
            .quote
            .as_ref()
            .unwrap()
            .sender_name
            .as_deref(),
        Some("Ana")
    );
    db.close().await;
}
