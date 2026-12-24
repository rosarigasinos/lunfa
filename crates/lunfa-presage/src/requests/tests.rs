use lunfa_core::ChatKind;
use lunfa_core::db::{APP_DB_FILE, DbKey, NewChat};
use presage::libsignal_service::proto::{ContactRecord, StorageRecord, storage_record};
use presage::proto::sync_message::Blocked;
use prost::Message as _;

use super::*;
use crate::convert::tests::{ME, THEM, aci, content};

fn them() -> ChatId {
    Chat::Direct(aci(THEM).into()).id().unwrap()
}

fn sync(sync: SyncMessage) -> ContentBody {
    ContentBody::SynchronizeMessage(sync)
}

#[test]
fn our_answer_reads_back_as_the_same_news() {
    use message_request_response::Type;
    for kind in [Type::Accept, Type::Block, Type::Delete] {
        let sent = response_sync(aci(THEM), kind);
        // As our phone gets it: encoded, then decoded.
        let got = SyncMessage::decode(sent.encode_to_vec().as_slice()).unwrap();
        assert_eq!(
            news(&content(aci(ME), sync(got)), aci(ME)),
            Some(News::Answered(them(), kind))
        );
    }
}

#[test]
fn only_our_own_devices_answer_for_us() {
    let from_them = content(
        aci(THEM),
        sync(response_sync(
            aci(THEM),
            message_request_response::Type::Accept,
        )),
    );
    assert_eq!(news(&from_them, aci(ME)), None);
}

#[test]
fn a_block_list_names_people_by_binary_or_text_once() {
    let blocked = SyncMessage {
        content: Some(sync_message::Content::Blocked(Blocked {
            acis_binary: vec![Uuid::from(aci(THEM)).as_bytes().to_vec(), vec![1, 2, 3]],
            acis: vec![THEM.to_owned(), "not a uuid".to_owned()],
            numbers: vec!["+15550000000".to_owned()],
            group_ids: vec![vec![9; 32]],
        })),
        ..SyncMessage::default()
    };
    assert_eq!(
        news(&content(aci(ME), sync(blocked)), aci(ME)),
        Some(News::BlockList(vec![them()]))
    );
}

#[test]
fn answers_from_other_devices_change_consent_as_signal_does() {
    use message_request_response::Type;
    let none = Consent::default();
    let accepted = Consent {
        accepted: true,
        blocked: false,
    };
    let blocked = Consent {
        accepted: false,
        blocked: true,
    };
    assert_eq!(answered(blocked, Type::Accept), Some((accepted, false)));
    assert_eq!(answered(accepted, Type::Delete), Some((none, true)));
    assert_eq!(
        answered(accepted, Type::Block),
        Some((
            Consent {
                accepted: true,
                blocked: true
            },
            false
        ))
    );
    assert_eq!(
        answered(accepted, Type::BlockAndDelete),
        Some((blocked, true))
    );
    assert_eq!(answered(none, Type::Spam), None);
    assert_eq!(answered(none, Type::Unknown), None);
}

#[test]
fn a_whole_chat_delete_names_the_chat_and_its_newest_messages() {
    let newest = Newest {
        all: vec![
            (ServiceId::from(aci(THEM)), 20),
            (ServiceId::from(aci(ME)), 10),
        ],
        lasting: vec![(ServiceId::from(aci(ME)), 10)],
    };
    let sent = delete_chat_sync(aci(THEM), newest);
    let Some(sync_message::Content::DeleteForMe(delete)) = sent.content else {
        panic!("{sent:?}");
    };
    let [chat] = delete.conversation_deletes.as_slice() else {
        panic!("one chat");
    };
    assert_eq!(chat.is_full_delete, Some(true));
    assert_eq!(
        chat.conversation
            .as_ref()
            .and_then(|c| c.identifier.clone()),
        Some(conversation_identifier::Identifier::ThreadServiceId(
            aci(THEM).service_id_string()
        ))
    );
    let times: Vec<_> = chat
        .most_recent_messages
        .iter()
        .map(|m| m.sent_timestamp)
        .collect();
    assert_eq!(times, [Some(20), Some(10)]);
    let lasting: Vec<_> = chat
        .most_recent_non_expiring_messages
        .iter()
        .map(|m| m.sent_timestamp)
        .collect();
    assert_eq!(lasting, [Some(10)]);
}

#[test]
fn storage_records_say_who_was_accepted_or_blocked() {
    let record = |aci: [u8; 16], whitelisted, blocked| StorageRecord {
        record: Some(storage_record::Record::Contact(ContactRecord {
            aci_binary: aci.to_vec(),
            whitelisted,
            blocked,
            ..ContactRecord::default()
        })),
    };
    let mut in_contacts = record([5; 16], false, false);
    if let Some(storage_record::Record::Contact(c)) = &mut in_contacts.record {
        c.system_nickname = "Tía Rosa".into();
    }
    let found = crate::mutes::consents(&[
        record([2; 16], true, false),
        record([3; 16], false, true),
        record([4; 16], false, false),
        in_contacts,
    ]);
    let chat = |b: [u8; 16]| Chat::Direct(Aci::from_uuid_bytes(b).into()).id().unwrap();
    assert_eq!(
        found,
        [
            (
                chat([2; 16]),
                Consent {
                    accepted: true,
                    blocked: false
                }
            ),
            (
                chat([3; 16]),
                Consent {
                    accepted: false,
                    blocked: true
                }
            ),
            (
                chat([5; 16]),
                Consent {
                    accepted: true,
                    blocked: false
                }
            ),
        ]
    );
}

#[tokio::test]
async fn the_storage_service_only_adds() {
    let dir = tempfile::tempdir().unwrap();
    let db = AppDb::open(&dir.path().join(APP_DB_FILE), &DbKey::from_bytes([9; 32]))
        .await
        .unwrap();
    db.save_chat(&NewChat {
        id: them(),
        kind: ChatKind::Direct,
        title: "Them".into(),
    })
    .await
    .unwrap();
    let accepted = Consent {
        accepted: true,
        blocked: false,
    };
    assert!(raise(&db, &them(), accepted).await.unwrap());
    // A record that says neither, or less, takes nothing away.
    assert!(!raise(&db, &them(), Consent::default()).await.unwrap());
    assert!(!raise(&db, &them(), accepted).await.unwrap());
    assert_eq!(db.consent(&them()).await.unwrap(), accepted);
    let blocked = Consent {
        accepted: false,
        blocked: true,
    };
    assert!(raise(&db, &them(), blocked).await.unwrap());
    assert_eq!(
        db.consent(&them()).await.unwrap(),
        Consent {
            accepted: true,
            blocked: true
        }
    );
    db.close().await;
}

#[test]
fn a_whole_chat_delete_reads_back_as_the_chat_and_its_newest_messages() {
    let newest = Newest {
        all: vec![(ServiceId::from(aci(THEM)), 20)],
        lasting: vec![(ServiceId::from(aci(ME)), 10)],
    };
    let sent = sync(delete_chat_sync(aci(THEM), newest));
    let read = convert::chats_deleted_for_me(&content(aci(ME), sent.clone()), aci(ME));
    let id = |t, who: &str| convert::message_id(t, &aci(who).into()).unwrap();
    assert_eq!(
        read,
        [convert::ChatDeletedForMe {
            chat: them(),
            newest: vec![id(20, THEM), id(10, ME)],
            full: true,
        }]
    );
    // Only our own devices delete for us.
    assert!(convert::chats_deleted_for_me(&content(aci(THEM), sent), aci(ME)).is_empty());
}

#[tokio::test]
async fn a_chat_deleted_on_the_phone_goes_up_to_the_newest_message_it_named() {
    use crate::mirror::{ChatDeletePlan, chat_delete_plan};
    use lunfa_core::db::{NewExtras, NewMessage, RecipientId};

    let dir = tempfile::tempdir().unwrap();
    let db = AppDb::open(&dir.path().join(APP_DB_FILE), &DbKey::from_bytes([9; 32]))
        .await
        .unwrap();
    db.save_chat(&NewChat {
        id: them(),
        kind: ChatKind::Direct,
        title: "Them".into(),
    })
    .await
    .unwrap();
    let id = |t: u64| convert::message_id(t, &aci(THEM).into()).unwrap();
    for t in [10, 20, 30] {
        db.save_message(&NewMessage {
            id: id(t),
            chat: them(),
            author: RecipientId::try_from(them().as_str()).unwrap(),
            from_me: false,
            sent_at_ms: t,
            received_at_ms: t,
            body: Some("hola".into()),
            status: None,
            attachments: Vec::new(),
            extras: NewExtras::default(),
        })
        .await
        .unwrap();
    }
    let delete = |newest: Vec<u64>, full| convert::ChatDeletedForMe {
        chat: them(),
        newest: newest.into_iter().map(id).collect(),
        full,
    };
    // Names nothing we have: nothing goes.
    assert_eq!(
        chat_delete_plan(&db, &delete(vec![99], true))
            .await
            .unwrap(),
        ChatDeletePlan::Nothing
    );
    // The phone saw up to 20; 30 came since: 10 and 20 go, the chat stays.
    assert_eq!(
        chat_delete_plan(&db, &delete(vec![20, 10], true))
            .await
            .unwrap(),
        ChatDeletePlan::Messages(vec![id(10), id(20)])
    );
    // It saw everything: the whole chat goes.
    assert_eq!(
        chat_delete_plan(&db, &delete(vec![30], true))
            .await
            .unwrap(),
        ChatDeletePlan::WholeChat
    );
    // Not a full delete: only the messages.
    assert_eq!(
        chat_delete_plan(&db, &delete(vec![30], false))
            .await
            .unwrap(),
        ChatDeletePlan::Messages(vec![id(10), id(20), id(30)])
    );
    db.close().await;
}
