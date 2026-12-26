// Chats' disappearing-message timers in Link & Sync history (#38).

use super::*;

/// A `Chat` with `expirationTimerMs` (tag 5) and `expireTimerVersion` (tag 10).
fn timed_chat(out: &mut Vec<u8>, id: u64, recipient: u64, timer_ms: u64, version: u64) {
    let mut c = Vec::new();
    number(&mut c, 1, id);
    number(&mut c, 2, recipient);
    number(&mut c, 5, timer_ms);
    number(&mut c, 10, version);
    frame(out, 3, &c);
}

#[tokio::test]
async fn a_chats_timer_comes_in_at_its_version() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    let mut f = Vec::new();
    recipient(&mut f, 1, 5, &[]);
    recipient(&mut f, 2, 2, &contact(ANA, "Ana"));
    timed_chat(&mut f, 10, 2, 7 * 24 * 3600 * 1000, 4);
    import(&*archive(&f), me(), &db, None).await.unwrap();

    let ana = Chat::Direct(Aci::from_uuid_bytes(ANA).into()).id().unwrap();
    assert_eq!(
        db.chat_timer(&ana).await.unwrap(),
        Some((Some(7 * 24 * 3600), 4))
    );
    assert_eq!(
        db.chat(&ana).await.unwrap().unwrap().expire_timer_s,
        Some(7 * 24 * 3600)
    );
    // An older change seen later (a live message from before) is stale.
    assert!(!db.set_chat_timer(&ana, None, 3).await.unwrap());

    // Turned off on the phone: comes in off, at its version.
    let mut f = Vec::new();
    recipient(&mut f, 1, 5, &[]);
    recipient(&mut f, 2, 2, &contact(ANA, "Ana"));
    timed_chat(&mut f, 10, 2, 0, 5);
    import(&*archive(&f), me(), &db, None).await.unwrap();
    assert_eq!(db.chat_timer(&ana).await.unwrap(), Some((None, 5)));
    db.close().await;
}

/// Our first sends after linking keep an imported timer at its version: presage's store
/// takes it, even over the made-up version 2 it gives contacts from the Storage Service.
#[tokio::test]
async fn presage_takes_an_imported_timer_before_sending() {
    use presage::store::{ContentsStore as _, Store as _, Thread};
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    let mut store = crate::PresageBackend::open_store(&dir.path().join("presage.sqlite"))
        .await
        .unwrap();
    let person: ServiceId = Aci::from_uuid_bytes(ANA).into();
    let thread = Thread::Contact(person);
    store
        .save_contact(&presage::model::contacts::Contact {
            uuid: presage::libsignal_service::prelude::Uuid::from_bytes(ANA),
            phone_number: None,
            name: "Ana".to_owned(),
            verified: Default::default(),
            profile_key: Vec::new(),
            expire_timer: 0,
            expire_timer_version: 2,
            inbox_position: 0,
            avatar: None,
        })
        .await
        .unwrap();
    let mut f = Vec::new();
    recipient(&mut f, 1, 5, &[]);
    recipient(&mut f, 2, 2, &contact(ANA, "Ana"));
    timed_chat(&mut f, 10, 2, 3600 * 1000, 2);
    import(&*archive(&f), me(), &db, None).await.unwrap();

    assert_eq!(
        crate::timers::reconcile(&store, &db, person).await,
        Some(3600)
    );
    assert_eq!(store.expire_timer(&thread).await.unwrap(), Some((3600, 2)));

    // A newer change in presage's store (a live message) comes back the other way.
    store.update_expire_timer(&thread, 60, 3).await.unwrap();
    assert_eq!(
        crate::timers::reconcile(&store, &db, person).await,
        Some(60)
    );
    let ana = Chat::Direct(person).id().unwrap();
    assert_eq!(db.chat_timer(&ana).await.unwrap(), Some((Some(60), 3)));
    // Turned off there, at the same version as ours: presage's wins.
    store.update_expire_timer(&thread, 0, 4).await.unwrap();
    db.set_chat_timer(&ana, None, 4).await.unwrap();
    assert_eq!(crate::timers::reconcile(&store, &db, person).await, None);
    store.close().await.unwrap();
    db.close().await;
}
