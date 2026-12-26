// Who the phone had accepted or blocked, from Link & Sync's contacts (#208).

use super::*;

/// A contact with `Contact.blocked` (tag 5) and `Contact.profileSharing` (tag 10).
fn contact_with(aci: [u8; 16], name: &str, blocked: bool, profile_sharing: bool) -> Vec<u8> {
    let mut c = contact(aci, name);
    number(&mut c, 5, u64::from(blocked));
    number(&mut c, 10, u64::from(profile_sharing));
    c
}

#[tokio::test]
async fn contacts_keep_whether_they_were_accepted_or_blocked() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    let mut f = Vec::new();
    recipient(&mut f, 1, 5, &[]);
    recipient(&mut f, 2, 2, &contact_with(ANA, "", false, true));
    recipient(&mut f, 3, 2, &contact_with(NAMELESS, "", true, false));
    recipient(&mut f, 4, 2, &contact_with([5; 16], "", false, false));
    // In the phone's address book: accepted, as on Android.
    recipient(
        &mut f,
        5,
        2,
        &contact_with([6; 16], "Tía Rosa", false, false),
    );
    for (chat_id, who) in [(10, 2), (11, 3), (12, 4), (13, 5)] {
        chat(&mut f, chat_id, who);
        Item::incoming(chat_id, who, 1000 + chat_id, standard("hola", &[], &[])).write(&mut f);
    }
    import(&*archive(&f), me(), &db, None).await.unwrap();

    let row = |b: [u8; 16]| {
        let id = Chat::Direct(Aci::from_uuid_bytes(b).into()).id().unwrap();
        let db = db.clone();
        async move {
            let row = db.chat(&id).await.unwrap().unwrap();
            (row.request, row.blocked)
        }
    };
    assert_eq!(row(ANA).await, (false, false), "accepted");
    assert_eq!(row(NAMELESS).await, (false, true), "blocked");
    assert_eq!(row([5; 16]).await, (true, false), "a request");
    assert_eq!(row([6; 16]).await, (false, false), "a phone contact");
    db.close().await;
}
