use lunfa_core::ChatKind;
use lunfa_core::db::{APP_DB_FILE, DbKey, NewChat};
use presage::libsignal_service::proto::{ContactRecord, GroupV2Record};
use presage::proto::sync_message::FetchLatest;

use super::*;
use crate::convert::tests::{ME, THEM, aci, content};

const ANA: [u8; 16] = [2; 16];
const BETO: [u8; 16] = [3; 16];
const GROUP_KEY: [u8; 32] = [7; 32];

fn contact(aci: [u8; 16], until: u64) -> StorageRecord {
    StorageRecord {
        record: Some(storage_record::Record::Contact(ContactRecord {
            aci_binary: aci.to_vec(),
            muted_until_timestamp: until,
            ..ContactRecord::default()
        })),
    }
}

fn group(key: &[u8], until: u64) -> StorageRecord {
    StorageRecord {
        record: Some(storage_record::Record::GroupV2(GroupV2Record {
            master_key: key.to_vec(),
            muted_until_timestamp: until,
            ..GroupV2Record::default()
        })),
    }
}

fn direct(aci: [u8; 16]) -> Chat {
    Chat::Direct(Aci::from_uuid_bytes(aci).into())
}

#[test]
fn records_give_each_chats_mute_and_always_stays_always() {
    let found = mutes(vec![
        contact(ANA, 9_000),
        contact(BETO, 0),
        group(&GROUP_KEY, u64::MAX),
        // No ACI, a short master key: can't be placed.
        StorageRecord {
            record: Some(storage_record::Record::Contact(ContactRecord {
                muted_until_timestamp: 5,
                ..ContactRecord::default()
            })),
        },
        group(&[1; 5], 5),
        StorageRecord { record: None },
    ]);
    assert_eq!(
        found,
        [
            (direct(ANA), Some(9_000)),
            (direct(BETO), None),
            (Chat::Group(GROUP_KEY), Some(MUTED_FOREVER_MS)),
        ]
    );
}

fn fetch_latest(from: Aci, kind: fetch_latest::Type) -> Content {
    content(
        from,
        ContentBody::SynchronizeMessage(SyncMessage {
            content: Some(sync_message::Content::FetchLatest(FetchLatest {
                r#type: Some(kind.into()),
            })),
            ..SyncMessage::default()
        }),
    )
}

#[test]
fn only_our_phone_saying_storage_changed_counts() {
    let me = aci(ME);
    assert!(storage_changed(
        &fetch_latest(me, fetch_latest::Type::StorageManifest),
        me
    ));
    assert!(!storage_changed(
        &fetch_latest(me, fetch_latest::Type::LocalProfile),
        me
    ));
    // A sync message from anyone else is forged.
    assert!(!storage_changed(
        &fetch_latest(aci(THEM), fetch_latest::Type::StorageManifest),
        me
    ));
}

#[tokio::test]
async fn a_changed_mute_is_saved_and_its_chat_pushed_once() {
    let dir = tempfile::tempdir().unwrap();
    let db = AppDb::open(&dir.path().join(APP_DB_FILE), &DbKey::from_bytes([3; 32]))
        .await
        .unwrap();
    let ana = direct(ANA).id().unwrap();
    db.save_chat(&NewChat {
        id: ana.clone(),
        kind: ChatKind::Direct,
        title: "Ana".into(),
    })
    .await
    .unwrap();
    let account = AccountId::try_from("acc-1").unwrap();
    let (tx, mut rx) = mpsc::channel(8);

    let found = vec![(direct(ANA), Some(9_000)), (direct(BETO), Some(5))];
    assert_eq!(
        apply(&db, &account, &tx, found.clone()).await,
        1,
        "Beto has no chat"
    );
    let Some(Update::ChatUpdated { chat, .. }) = rx.try_recv().ok() else {
        panic!("expected Ana's row");
    };
    assert_eq!((chat.id, chat.muted_until_ms), (ana.clone(), Some(9_000)));
    assert!(rx.try_recv().is_err());

    // The same again changes nothing and pushes nothing; unmuting does.
    assert_eq!(apply(&db, &account, &tx, found).await, 0);
    assert!(rx.try_recv().is_err());
    assert_eq!(
        apply(&db, &account, &tx, vec![(direct(ANA), None)]).await,
        1
    );
    assert_eq!(db.muted_until(&ana).await.unwrap(), None);
    db.close().await;
}
