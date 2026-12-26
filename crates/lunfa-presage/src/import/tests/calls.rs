// 1:1 calls in Link & Sync history (#32).

use super::*;

/// A directionless `ChatUpdateMessage` with an `IndividualCall` of `kind` (1 audio,
/// 2 video), `direction` (1 incoming, 2 outgoing) and `state`.
fn call(chat: u64, author: u64, sent: u64, kind: u64, direction: u64, state: u64) -> Item {
    let mut c = Vec::new();
    number(&mut c, 2, kind);
    number(&mut c, 3, direction);
    number(&mut c, 4, state);
    number(&mut c, 5, sent);
    let mut u = Vec::new();
    field(&mut u, 7, &c);
    let mut item = Item::incoming(chat, author, sent, u);
    item.kind = 15;
    item.direction = 10;
    item
}

#[tokio::test]
async fn one_to_one_calls_come_in_as_call_rows_worded_as_live_ones() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    let mut f = Vec::new();
    recipient(&mut f, 1, 5, &[]);
    recipient(&mut f, 2, 2, &contact(ANA, "Ana"));
    recipient(&mut f, 3, 3, &group("Asado"));
    chat(&mut f, 10, 2);
    chat(&mut f, 11, 3);
    call(10, 2, 1000, 1, 1, 1).write(&mut f); // answered on the phone
    call(10, 2, 2000, 2, 1, 3).write(&mut f); // missed video
    call(10, 2, 3000, 1, 1, 2).write(&mut f); // declined
    call(10, 2, 3500, 1, 0, 4).write(&mut f); // unknown direction: incoming; auto-declined
    call(10, 1, 4000, 2, 2, 1).write(&mut f); // ours, video
    call(11, 2, 5000, 1, 1, 1).write(&mut f); // not a 1:1 chat
    let report = import(&*archive(&f), me(), &db, None).await.unwrap();
    assert_eq!(report.messages_inserted, 5);
    assert_eq!(report.skipped.get("call_not_direct"), Some(&1));

    let ana = Chat::Direct(Aci::from_uuid_bytes(ANA).into()).id().unwrap();
    let page = db.messages(&ana, None, 10).await.unwrap();
    let rows: Vec<_> = page
        .messages
        .iter()
        .map(|m| (m.text.as_str(), m.from_me, m.extras.kind))
        .collect();
    assert_eq!(
        rows,
        [
            (convert::INCOMING_VOICE_CALL, false, MessageKind::Call),
            (convert::MISSED_VIDEO_CALL, false, MessageKind::Call),
            (convert::DECLINED_VOICE_CALL, false, MessageKind::Call),
            (convert::MISSED_VOICE_CALL, false, MessageKind::Call),
            (convert::OUTGOING_VIDEO_CALL, true, MessageKind::Call),
        ]
    );
    // Calls never count as unread, as live ones don't.
    let chats = db.chats().await.unwrap();
    assert_eq!(chat_of(&chats, "Ana").unread_count, 0);
    db.close().await;
}

/// A directionless `ChatUpdateMessage` with a `GroupCall` in `state`, started by
/// recipient `starter`.
fn group_call(chat: u64, starter: u64, sent: u64, state: u64) -> Item {
    let mut c = Vec::new();
    number(&mut c, 2, state);
    number(&mut c, 4, starter);
    number(&mut c, 5, sent);
    let mut u = Vec::new();
    field(&mut u, 8, &c);
    let mut item = Item::incoming(chat, starter, sent, u);
    item.kind = 15;
    item.direction = 10;
    item
}

#[tokio::test]
async fn group_calls_come_in_as_call_rows_naming_who_started_them() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    let mut f = Vec::new();
    recipient(&mut f, 1, 5, &[]);
    recipient(&mut f, 2, 2, &contact(ANA, "Ana"));
    recipient(&mut f, 3, 3, &group("Asado"));
    chat(&mut f, 10, 2);
    chat(&mut f, 11, 3);
    group_call(11, 2, 1000, 1).write(&mut f); // Ana started one
    group_call(11, 1, 2000, 2).write(&mut f); // we started one and joined
    group_call(11, 2, 3000, 6).write(&mut f); // Ana rang us; we missed it
    group_call(11, 2, 4000, 5).write(&mut f); // declined
    group_call(10, 2, 5000, 1).write(&mut f); // not a group
    let report = import(&*archive(&f), me(), &db, None).await.unwrap();
    assert_eq!(report.messages_inserted, 4);
    assert_eq!(report.skipped.get("group_call_not_group"), Some(&1));

    let chats = db.chats().await.unwrap();
    let asado = chat_of(&chats, "Asado");
    assert_eq!(asado.unread_count, 0);
    let page = db.messages(&asado.id, None, 10).await.unwrap();
    let rows: Vec<_> = page
        .messages
        .iter()
        .map(|m| (m.text.as_str(), m.from_me, m.extras.kind))
        .collect();
    assert_eq!(
        rows,
        [
            ("Ana started a group call", false, MessageKind::Call),
            (convert::GROUP_CALL_WE_STARTED, true, MessageKind::Call),
            (convert::MISSED_GROUP_CALL, false, MessageKind::Call),
            (convert::DECLINED_GROUP_CALL, false, MessageKind::Call),
        ]
    );
    db.close().await;
}
