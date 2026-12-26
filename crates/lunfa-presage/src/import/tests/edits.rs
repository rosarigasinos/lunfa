// Edited messages in Link & Sync history (#32).

use super::*;

/// Ana's message sent at 1000, edited at 2000 and 3000, as Backups.proto keeps it: the
/// item is the newest version, its revisions the older ones, oldest first.
fn edited_by_ana(f: &mut Vec<u8>) {
    let mut item = Item::incoming(10, 2, 3000, standard("a las 21", &[], &[]));
    item.revisions = vec![
        Item::incoming(10, 2, 1000, standard("a las 20", &[], &[])),
        Item::incoming(10, 2, 2000, standard("a las 20:30", &[], &[])),
    ];
    item.write(f);
}

#[tokio::test]
async fn an_edited_message_keeps_its_first_time_and_shows_its_newest_text() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    let ana_sid: ServiceId = Aci::from_uuid_bytes(ANA).into();
    let mut f = Vec::new();
    recipient(&mut f, 1, 5, &[]);
    recipient(&mut f, 2, 2, &contact(ANA, "Ana"));
    chat(&mut f, 10, 2);
    edited_by_ana(&mut f);
    // My reply quotes the message by its first time, as Signal does.
    Item::outgoing(
        10,
        4000,
        4,
        reply("dale", &[], Some(1000), 2, "a las 20", 0),
    )
    .write(&mut f);
    let report = import(&*archive(&f), me(), &db, None).await.unwrap();
    assert_eq!((report.messages_inserted, report.edited), (2, 1));

    let id = convert::message_id(1000, &ana_sid).unwrap();
    let message = db.message(&id).await.unwrap().unwrap();
    assert_eq!(message.text, "a las 21");
    assert_eq!(message.sent_at_ms, 1000);
    assert_eq!(message.extras.edited_at_ms, Some(3000));
    assert!(
        db.message(&convert::message_id(3000, &ana_sid).unwrap())
            .await
            .unwrap()
            .is_none(),
        "no second message for the newest version"
    );
    let me_sid: ServiceId = me().into();
    let reply = db
        .message(&convert::message_id(4000, &me_sid).unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reply.extras.quote.unwrap().message, Some(id));
    db.close().await;
}

#[tokio::test]
async fn a_message_seen_live_before_its_edit_gets_the_edit_from_history() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    let ana_sid: ServiceId = Aci::from_uuid_bytes(ANA).into();
    let mut f = Vec::new();
    recipient(&mut f, 1, 5, &[]);
    recipient(&mut f, 2, 2, &contact(ANA, "Ana"));
    chat(&mut f, 10, 2);
    Item::incoming(10, 2, 1000, standard("a las 20", &[], &[])).write(&mut f);
    import(&*archive(&f), me(), &db, None).await.unwrap();

    let mut f = Vec::new();
    recipient(&mut f, 1, 5, &[]);
    recipient(&mut f, 2, 2, &contact(ANA, "Ana"));
    chat(&mut f, 10, 2);
    edited_by_ana(&mut f);
    let again = import(&*archive(&f), me(), &db, None).await.unwrap();
    assert_eq!((again.messages_merged, again.edited), (1, 1));

    let message = db
        .message(&convert::message_id(1000, &ana_sid).unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(message.text, "a las 21");
    assert_eq!(message.extras.edited_at_ms, Some(3000));
    db.close().await;
}
