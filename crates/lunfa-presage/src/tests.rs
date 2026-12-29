use std::path::Path;

use lunfa_core::MessageStatus;
use presage::libsignal_service::configuration::SignalServers;
use presage::libsignal_service::protocol::ServiceId;
use presage::store::{ContentsStore as _, StateStore};

use super::*;
use crate::accounts::{signal_servers, slot, store_url};
use crate::convert;
use crate::mark_read::mark_read_in_db;
use crate::marks::Marks;

fn backend(server: Server) -> (tempfile::TempDir, PresageBackend) {
    let root = tempfile::tempdir().unwrap();
    let dir = lunfa_core::storage::open_server_dir(root.path(), server).unwrap();
    (root, PresageBackend::new(server, dir))
}

fn block_on<F: Future>(future: F) -> F::Output {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    tokio::task::LocalSet::new().block_on(&rt, future)
}

/// Links `account` in presage's store from fake registration data, as a link would.
/// Deserialised because some of its fields are crate-private (see transfer.rs).
async fn fake_link(b: &PresageBackend, account: &AccountId) -> SqliteStore {
    use presage::libsignal_service::prelude::phonenumber;
    let path = b.store_path(account);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut store = PresageBackend::open_store(&path).await.unwrap();
    let json = serde_json::json!({
        "signal_servers": "Staging",
        "device_name": "lunfa test",
        "phone_number": phonenumber::parse(None, "+15555550100").unwrap(),
        "uuid": "00000000-0000-4000-8000-000000000001",
        "pni": "00000000-0000-4000-8000-000000000002",
        "password": "not-a-real-password",
        "device_id": 2,
        "registration_id": 1234,
        "profile_key": "AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyA=",
    });
    let data: presage::manager::RegistrationData = serde_json::from_str(&json.to_string()).unwrap();
    store.save_registration_data(&data).await.unwrap();
    store
}

/// Saves `name` as our own profile, as `retrieve_profile` does after a fetch.
async fn save_own_profile(store: &mut SqliteStore, given: &str, family: Option<&str>) {
    use presage::libsignal_service::Profile;
    use presage::libsignal_service::profile_name::ProfileName;
    let data = store.load_registration_data().await.unwrap().unwrap();
    let profile = Profile {
        name: Some(ProfileName {
            given_name: given.to_owned(),
            family_name: family.map(str::to_owned),
        }),
        about: None,
        about_emoji: None,
        avatar: None,
        unrestricted_unidentified_access: false,
    };
    store
        .save_profile(
            data.service_ids.aci().into(),
            data.profile_key(),
            profile,
            // presage's chrono time, built from text: Lunfa has no chrono dependency
            // of its own (unmaintained, RUSTSEC-2026-0543).
            serde_json::from_value(serde_json::json!("2026-12-14T12:00:00Z")).unwrap(),
        )
        .await
        .unwrap();
}

#[test]
fn an_account_is_listed_by_its_own_profile_name_once_it_is_known() {
    let (_root, b) = backend(Server::Staging);
    block_on(async {
        let ana = slot(1).unwrap();
        let mut store = fake_link(&b, &ana).await;
        drop(fake_link(&b, &slot(2).unwrap()).await);

        // Not fetched yet: no name, and never the phone number.
        let accounts = b.accounts().await.unwrap();
        assert_eq!(accounts.len(), 2);
        assert!(accounts.iter().all(|a| a.name.is_none()));

        save_own_profile(&mut store, "Ana", Some("Pérez")).await;
        let accounts = b.accounts().await.unwrap();
        assert_eq!(accounts[0].id, ana);
        assert_eq!(accounts[0].name.as_deref(), Some("Ana Pérez"));
        assert_eq!(accounts[1].name, None);

        // A profile with no name set is no name.
        save_own_profile(&mut store, "  ", None).await;
        assert_eq!(b.accounts().await.unwrap()[0].name, None);
    });
}

#[test]
fn chats_and_messages_come_from_the_app_db_once_it_holds_everything() {
    use lunfa_core::db::{APP_DB_FILE, DbKey, NewChat, NewMessage, RecipientId};
    let (_root, b) = backend(Server::Staging);
    block_on(async {
        let account = slot(1).unwrap();
        let dir = lunfa_core::storage::account_dir(&b.server_dir, &account);
        std::fs::create_dir_all(&dir).unwrap();
        let db = AppDb::open(&dir.join(APP_DB_FILE), &DbKey::from_bytes([6; 32]))
            .await
            .unwrap();
        let chat = ChatId::try_from("note-to-self").unwrap();
        db.save_chat(&NewChat {
            id: chat.clone(),
            kind: lunfa_core::ChatKind::NoteToSelf,
            title: "Note to Self".into(),
        })
        .await
        .unwrap();
        db.save_message(&NewMessage {
            id: MessageId::try_from("5:me").unwrap(),
            chat: chat.clone(),
            author: RecipientId::try_from("aci:me").unwrap(),
            from_me: true,
            sent_at_ms: 5,
            received_at_ms: 5,
            body: Some("yerba".into()),
            status: Some(MessageStatus::Sent),
            attachments: Vec::new(),
            extras: lunfa_core::db::NewExtras::default(),
        })
        .await
        .unwrap();
        b.attach_app_db(&account, db.clone());

        // The first full copy hasn't finished: presage's store answers (no account).
        assert!(Box::pin(b.chats(&account)).await.is_err());
        let err =
            Box::pin(b.messages_from(&account, &chat, &MessageId::try_from("5:me").unwrap(), 10))
                .await
                .unwrap_err();
        assert_eq!(err.kind, lunfa_core::BackendErrorKind::NotFound);

        std::fs::write(dir.join(BACKFILL_MARKER), b"").unwrap();
        let chats = Box::pin(b.chats(&account)).await.unwrap();
        assert_eq!(chats.len(), 1);
        assert_eq!(chats[0].last_message_preview.as_deref(), Some("yerba"));
        let page = Box::pin(b.messages(&account, &chat, None, 10))
            .await
            .unwrap();
        assert_eq!(page.messages[0].text, "yerba");
        let from = MessageId::try_from("5:me").unwrap();
        let newer = Box::pin(b.messages_from(&account, &chat, &from, 10))
            .await
            .unwrap();
        assert_eq!(newer.messages[0].text, "yerba");
        assert!(!newer.has_newer);

        let unknown = ChatId::try_from("aci:nobody").unwrap();
        let err = Box::pin(b.messages(&account, &unknown, None, 10))
            .await
            .unwrap_err();
        assert_eq!(err.kind, lunfa_core::BackendErrorKind::NotFound);

        // Drafts and scroll anchors go to the app database and come back on the rows.
        Box::pin(b.set_draft(&account, &chat, Some("mate")))
            .await
            .unwrap();
        let from = MessageId::try_from("5:me").unwrap();
        Box::pin(b.set_scroll_anchor(&account, &chat, Some((&from, 8))))
            .await
            .unwrap();
        let chats = Box::pin(b.chats(&account)).await.unwrap();
        assert_eq!(chats[0].draft.as_deref(), Some("mate"));
        assert_eq!(chats[0].scroll_anchor, Some((from, 8)));
        let err = Box::pin(b.set_draft(&account, &unknown, Some("x")))
            .await
            .unwrap_err();
        assert_eq!(err.kind, lunfa_core::BackendErrorKind::NotFound);
        let other = AccountId::try_from("nobody").unwrap();
        let err = Box::pin(b.set_draft(&other, &chat, Some("x")))
            .await
            .unwrap_err();
        assert_eq!(err.kind, lunfa_core::BackendErrorKind::NotFound);
        db.close().await;
    });
}

#[test]
fn a_group_only_the_import_knows_is_marked_read_from_the_app_db() {
    use lunfa_core::db::{APP_DB_FILE, DbKey, NewChat, NewMessage, RecipientId};
    let dir = tempfile::tempdir().unwrap();
    block_on(async {
        let db = AppDb::open(&dir.path().join(APP_DB_FILE), &DbKey::from_bytes([6; 32]))
            .await
            .unwrap();
        let marks = Marks::open(&dir.path().join(MARKS_FILE)).await.unwrap();
        // No presage thread or group: only the import saved it.
        let group = ChatId::try_from("group:imported").unwrap();
        db.save_chat(&NewChat {
            id: group.clone(),
            kind: lunfa_core::ChatKind::Group,
            title: "Asado".into(),
        })
        .await
        .unwrap();
        let ana = convert::tests::aci("2f2f2f2f-0000-4000-8000-00000000000a");
        let me = convert::tests::aci("2f2f2f2f-0000-4000-8000-0000000000ee");
        let mut ids = Vec::new();
        for (author, sent) in [(ana, 10), (me, 20), (ana, 30), (ana, 40)] {
            let author = ServiceId::from(author);
            let id = convert::message_id(sent, &author).unwrap();
            db.save_message(&NewMessage {
                id: id.clone(),
                chat: group.clone(),
                author: RecipientId::try_from(
                    format!("aci:{}", author.service_id_string()).as_str(),
                )
                .unwrap(),
                from_me: author == ServiceId::from(me),
                sent_at_ms: sent,
                received_at_ms: sent,
                body: Some("x".into()),
                status: (author == ServiceId::from(me)).then_some(MessageStatus::Sent),
                attachments: Vec::new(),
                extras: lunfa_core::db::NewExtras::default(),
            })
            .await
            .unwrap();
            ids.push(id);
        }
        assert_eq!(db.chat(&group).await.unwrap().unwrap().unread_count, 3);

        let (read, row) = mark_read_in_db(&db, &marks, &group, &ids[2]).await.unwrap();
        assert_eq!(
            read,
            [(ServiceId::from(ana), 10), (ServiceId::from(ana), 30)]
        );
        assert_eq!(row.unwrap().unread_count, 1);
        assert_eq!(marks.get(&group).await.unwrap(), 30);

        // Again, or further back: nothing more is read or reported.
        let (read, _) = mark_read_in_db(&db, &marks, &group, &ids[0]).await.unwrap();
        assert!(read.is_empty());
        assert_eq!(db.chat(&group).await.unwrap().unwrap().unread_count, 1);

        // A message that isn't in this chat is not found, and moves nothing.
        let elsewhere = convert::message_id(40, &ServiceId::from(me)).unwrap();
        let err = mark_read_in_db(&db, &marks, &group, &elsewhere)
            .await
            .unwrap_err();
        assert_eq!(err.kind, lunfa_core::BackendErrorKind::NotFound, "{err}");
        assert_eq!(marks.get(&group).await.unwrap(), 30);
        db.close().await;
    });
}

#[test]
fn account_slots_are_acc_1_to_the_limit_and_nothing_else() {
    assert_eq!(slot(1).unwrap().as_str(), ACCOUNT_SLOT);
    assert_eq!(slot_number(&slot(7).unwrap()), Some(7));
    assert_eq!(
        slot_number(&slot(MAX_ACCOUNTS).unwrap()),
        Some(MAX_ACCOUNTS)
    );
    for other in ["acc-0", "acc-01", "acc-17", "acc-", "fake-1", "acc-x"] {
        let id = AccountId::try_from(other).unwrap();
        assert_eq!(slot_number(&id), None, "{other}");
    }
}

#[test]
fn a_new_link_takes_the_first_slot_with_no_linked_account() {
    let (_root, b) = backend(Server::Staging);
    block_on(async {
        assert_eq!(b.free_slot().await.unwrap().as_str(), "acc-1");
        // Directories and stores that hold no linked account are not accounts.
        for n in [1, 2, 5] {
            let path = b.store_path(&slot(n).unwrap());
            PresageBackend::open_store(&path).await.unwrap();
        }
        assert_eq!(b.slots().unwrap().len(), 3);
        assert!(b.accounts().await.unwrap().is_empty());
        assert_eq!(b.free_slot().await.unwrap().as_str(), "acc-1");
    });
}

#[test]
fn an_account_that_is_not_a_slot_is_not_found() {
    let (_root, b) = backend(Server::Staging);
    block_on(async {
        let err = Box::pin(b.chats(&AccountId::try_from("fake-1").unwrap()))
            .await
            .unwrap_err();
        assert_eq!(err.kind, lunfa_core::BackendErrorKind::NotFound);
        assert!(err.message.contains("no account"), "{}", err.message);
        let err = Box::pin(b.chats(&slot(3).unwrap())).await.unwrap_err();
        assert!(
            err.message.contains("acc-3 is not linked"),
            "{}",
            err.message
        );
    });
}

#[test]
fn says_which_server_it_uses() {
    let (_root, b) = backend(Server::Staging);
    assert_eq!(b.server(), Some(Server::Staging));
    assert_eq!(b.name(), "presage");
}

#[test]
fn a_fresh_data_dir_has_no_accounts_and_creates_no_store() {
    let (_root, b) = backend(Server::Staging);
    assert_eq!(block_on(b.accounts()).unwrap(), Vec::new());
    let path = b.store_path(&slot(1).unwrap());
    assert!(!path.exists(), "listing accounts must not create a store");
}

#[test]
fn closing_a_backend_with_nothing_loaded_is_harmless() {
    let (_root, b) = backend(Server::Staging);
    block_on(async {
        assert_eq!(b.accounts().await.unwrap(), Vec::new());
        b.close().await;
        b.close().await;
    });
}

#[test]
fn an_unregistered_store_opens_and_lists_no_accounts() {
    let (_root, b) = backend(Server::Staging);
    let path = b.store_path(&slot(1).unwrap());
    block_on(async {
        let store = PresageBackend::open_store(&path).await.unwrap();
        presage::store::Store::close(&store).await.unwrap();
        assert!(path.exists());
        assert_eq!(b.accounts().await.unwrap(), Vec::new());
    });
}

#[test]
fn a_stopped_link_leaves_no_store_or_marker_behind() {
    let (_root, b) = backend(Server::Staging);
    let account = slot(1).unwrap();
    let path = b.store_path(&account);
    let marker = b.linking_marker(&account);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"half made").unwrap();
    std::fs::write(&marker, b"").unwrap();
    *b.linking_now.borrow_mut() = Some(crate::accounts::Linking {
        account: account.clone(),
        linked: false,
        relink: false,
        same_account: false,
    });
    assert_eq!(block_on(b.link_abandoned()), None);
    assert!(!path.exists() && !marker.exists());
    assert!(block_on(b.accounts()).unwrap().is_empty());
    // Only once: nothing is running any more.
    assert!(b.linking_now.borrow().is_none());
}

#[test]
fn a_link_stopped_after_the_phone_linked_keeps_the_account() {
    let (_root, b) = backend(Server::Staging);
    let account = slot(1).unwrap();
    let path = b.store_path(&account);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"linked").unwrap();
    *b.linking_now.borrow_mut() = Some(crate::accounts::Linking {
        account: account.clone(),
        linked: true,
        relink: false,
        same_account: false,
    });
    let kept = block_on(b.link_abandoned()).expect("the account is kept");
    assert_eq!(kept.id, account);
    assert!(path.exists(), "a linked account's store must stay");
    assert!(b.linking_now.borrow().is_none());
}

#[test]
fn production_linking_is_refused_before_touching_the_network_or_disk() {
    let (_root, b) = backend(Server::Production);
    let mut urls = Vec::new();
    let err = block_on(b.link_device("Lunfa", true, &mut |url| urls.push(url))).unwrap_err();
    assert_eq!(err.kind, lunfa_core::BackendErrorKind::NotAllowed);
    assert!(
        err.message.contains("linking a real Signal account is off"),
        "{err}"
    );
    assert!(urls.is_empty());
    assert!(!b.store_path(&slot(1).unwrap()).exists());
}

#[test]
fn production_linking_with_history_is_refused_and_reports_nothing() {
    let root = tempfile::tempdir().unwrap();
    let dir = lunfa_core::storage::open_server_dir(root.path(), Server::Production).unwrap();
    let (report_tx, report_rx) = std::sync::mpsc::channel();
    let b = PresageBackend::new(Server::Production, dir).with_history_transfer(report_tx);
    let mut urls = Vec::new();
    let err = block_on(b.link_device("Lunfa", true, &mut |url| urls.push(url))).unwrap_err();
    assert!(
        err.message.contains("linking a real Signal account is off"),
        "{err}"
    );
    assert!(urls.is_empty());
    assert!(b.transfers.borrow().is_empty());
    assert!(report_rx.try_recv().is_err());
}

#[test]
fn with_no_account_nothing_is_received_and_no_store_is_created() {
    let (_root, b) = backend(Server::Staging);
    block_on(async {
        let waited =
            tokio::time::timeout(std::time::Duration::from_millis(50), b.next_update()).await;
        assert!(waited.is_err(), "nothing can arrive without an account");
    });
    assert!(!b.store_path(&slot(1).unwrap()).exists());
}

#[test]
fn sending_without_a_linked_account_is_not_found() {
    let (_root, b) = backend(Server::Staging);
    let chat = ChatId::try_from(convert::NOTE_TO_SELF).unwrap();
    let err = block_on(b.send_text(&slot(1).unwrap(), &chat, "x")).unwrap_err();
    assert_eq!(err.kind, lunfa_core::BackendErrorKind::NotFound, "{err}");
    let other = AccountId::try_from("acc-2").unwrap();
    let err = block_on(b.send_text(&other, &chat, "x")).unwrap_err();
    assert_eq!(err.kind, lunfa_core::BackendErrorKind::NotFound, "{err}");
}

#[test]
fn replies_reactions_deletes_and_edits_without_a_linked_account_are_not_found() {
    let (_root, b) = backend(Server::Staging);
    let account = slot(1).unwrap();
    let chat = ChatId::try_from(convert::NOTE_TO_SELF).unwrap();
    let id = MessageId::try_from("1:x").unwrap();
    let kinds = [
        block_on(b.send_reply(&account, &chat, "x", &id, &[])).map(|_| ()),
        block_on(b.react(&account, &chat, &id, "👍", false)).map(|_| ()),
        block_on(b.delete_message(&account, &chat, &id, true)),
        block_on(b.delete_message(&account, &chat, &id, false)),
        block_on(b.edit_text(&account, &chat, &id, "x")).map(|_| ()),
        block_on(b.send_files(
            &account,
            &chat,
            "",
            vec![lunfa_core::OutgoingFile {
                file_name: "a.png".into(),
                content_type: "image/png".into(),
                data: b"png".to_vec(),
                voice_note: false,
            }],
            None,
            false,
        ))
        .map(|_| ()),
    ];
    for result in kinds {
        let err = result.unwrap_err();
        assert_eq!(err.kind, lunfa_core::BackendErrorKind::NotFound, "{err}");
    }
}

#[test]
fn marking_read_without_a_linked_account_is_not_found_and_writes_nothing() {
    let (_root, b) = backend(Server::Staging);
    let account = slot(1).unwrap();
    let chat = ChatId::try_from(convert::NOTE_TO_SELF).unwrap();
    let up_to = MessageId::try_from("1:x").unwrap();
    let err = block_on(b.mark_read(&account, &chat, &up_to)).unwrap_err();
    assert_eq!(err.kind, lunfa_core::BackendErrorKind::NotFound, "{err}");
    let dir = lunfa_core::storage::account_dir(&b.server_dir, &account);
    assert!(!dir.join(MARKS_FILE).exists());
}

#[test]
fn store_urls() {
    assert_eq!(
        store_url(Path::new("/d/acc-1/presage.sqlite")).unwrap(),
        "sqlite:///d/acc-1/presage.sqlite"
    );
    assert!(store_url(Path::new("/d?x/presage.sqlite")).is_err());
}

#[test]
fn servers_map_one_to_one() {
    assert!(matches!(
        signal_servers(Server::Staging),
        SignalServers::Staging
    ));
    assert!(matches!(
        signal_servers(Server::Production),
        SignalServers::Production
    ));
}

#[test]
fn a_plain_store_is_encrypted_once_its_key_comes_and_listed_without_it() {
    use crate::store_file::{State, state};
    block_on(async {
        let (root, b) = backend(Server::Staging);
        let account = slot(1).unwrap();
        let mut store = fake_link(&b, &account).await;
        save_own_profile(&mut store, "Ana", None).await;
        presage::store::Store::close(&store).await.unwrap();
        let path = b.store_path(&account);
        assert_eq!(state(&path).unwrap(), State::Plain);

        let key = || lunfa_core::db::DbKey::from_bytes([3; 32]).presage_store_key();
        b.attach_store_key(&account, key());
        let file = b.prepare_store(&account).await.unwrap().unwrap();
        assert_eq!(state(&path).unwrap(), State::Encrypted);
        assert!(file.key.is_some());
        let names: Vec<_> = b.accounts().await.unwrap();
        assert_eq!(names[0].name.as_deref(), Some("Ana"));

        // The next start, before the keyring step: listed, linked, but no name yet, and
        // loading it waits for the key.
        let dir = lunfa_core::storage::open_server_dir(root.path(), Server::Staging).unwrap();
        let next = PresageBackend::new(Server::Staging, dir);
        let listed = next.accounts().await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, account);
        assert_eq!(listed[0].name, None);
        assert!(next.is_linked(&account).await.unwrap());
        assert!(next.prepare_store(&account).await.is_err());
        // With it, the stored name is back.
        next.attach_store_key(&account, key());
        assert_eq!(
            next.accounts().await.unwrap()[0].name.as_deref(),
            Some("Ana")
        );
    });
}

#[test]
fn an_account_whose_key_never_came_is_left_behind_not_fatal() {
    use crate::store_file::{State, state};
    block_on(async {
        let (root, b) = backend(Server::Staging);
        let account = slot(1).unwrap();
        let store = fake_link(&b, &account).await;
        presage::store::Store::close(&store).await.unwrap();
        b.attach_store_key(
            &account,
            lunfa_core::db::DbKey::from_bytes([3; 32]).presage_store_key(),
        );
        b.prepare_store(&account).await.unwrap();
        assert_eq!(state(&b.store_path(&account)).unwrap(), State::Encrypted);

        // The next start: this account's app database didn't open, so no key comes.
        // Receiving still starts (for the others), and it waits for its key.
        let dir = lunfa_core::storage::open_server_dir(root.path(), Server::Staging).unwrap();
        let next = PresageBackend::new(Server::Staging, dir);
        next.start_all().await.unwrap();
        assert!(next.live.borrow().is_empty());
        assert!(next.not_started.borrow().contains(&account));
        // Called again (each update does): still fine, and not tried without a key.
        next.start_all().await.unwrap();
        assert!(next.not_started.borrow().contains(&account));
        next.close().await;
    });
}

#[test]
fn diagnose_reports_a_failed_store_encryption_until_it_succeeds() {
    use crate::store_file::{State, state};
    block_on(async {
        let (_root, b) = backend(Server::Staging);
        let account = slot(1).unwrap();
        let store = fake_link(&b, &account).await;
        presage::store::Store::close(&store).await.unwrap();
        let path = b.store_path(&account);
        let line = |b: &PresageBackend| {
            let checks = b.diagnose();
            assert_eq!(checks.len(), 1, "{checks:?}");
            checks.into_iter().next().unwrap()
        };
        assert!(!line(&b).failed());

        // A directory where the encrypted copy goes makes the export fail.
        let mut blocker = path.as_os_str().to_owned();
        blocker.push(".encrypting");
        std::fs::create_dir(&blocker).unwrap();
        let key = || lunfa_core::db::DbKey::from_bytes([3; 32]).presage_store_key();
        b.attach_store_key(&account, key());
        let file = b.prepare_store(&account).await.unwrap().unwrap();
        assert_eq!(state(&path).unwrap(), State::Plain);
        assert!(file.key.is_none());
        let failed = line(&b);
        assert!(failed.failed(), "{failed}");
        assert!(
            failed.to_string().contains("the last try failed"),
            "{failed}"
        );

        // The next try works, and the note goes.
        std::fs::remove_dir(&blocker).unwrap();
        b.prepare_store(&account).await.unwrap().unwrap();
        assert_eq!(state(&path).unwrap(), State::Encrypted);
        assert_eq!(
            line(&b),
            lunfa_core::diagnose::Check::ok("account acc-1 store", "encrypted")
        );
    });
}

/// QA's case for #207: a link cancelled before the phone answered leaves an encrypted,
/// unregistered store. With its `linking` marker it is no account, and its slot is free.
#[test]
fn a_link_that_never_finished_leaves_no_account() {
    let (_root, b) = backend(Server::Staging);
    let acc = slot(1).unwrap();
    let key = lunfa_core::db::DbKey::from_bytes([9; 32]).presage_store_key();
    block_on(async {
        let path = b.store_path(&acc);
        let store = PresageBackend::open_new_store(&path, &key).await.unwrap();
        presage::store::Store::close(&store).await.unwrap();
        // Without the marker, an unkeyed encrypted store reads as an account.
        assert_eq!(b.list_accounts().await.unwrap().len(), 1);
        std::fs::write(path.with_file_name("linking"), b"").unwrap();
        // A fresh backend (the next start): no account, and the slot is free.
        let next = PresageBackend::new(Server::Staging, b.server_dir.clone());
        assert!(next.list_accounts().await.unwrap().is_empty());
        assert_eq!(next.free_slot().await.unwrap(), acc);
    });
}

/// QA's hardening for #207: a marker that outlived a finished link never hides or
/// deletes the account.
#[test]
fn a_stale_linking_marker_never_hides_an_account() {
    let (_root, b) = backend(Server::Staging);
    let acc = slot(1).unwrap();
    block_on(async {
        let store = fake_link(&b, &acc).await;
        presage::store::Store::close(&store).await.unwrap();
        let marker = b.store_path(&acc).with_file_name("linking");
        std::fs::write(&marker, b"").unwrap();
        assert_eq!(
            b.list_accounts().await.unwrap().len(),
            1,
            "still an account"
        );
        assert!(!marker.exists(), "the stale marker is cleared");
        assert_eq!(b.free_slot().await.unwrap(), slot(2).unwrap());
    });
}

#[test]
fn diagnose_names_an_unfinished_link_without_checking_its_store() {
    use lunfa_core::Backend as _;
    let (_root, b) = backend(Server::Staging);
    let (done, half) = (slot(1).unwrap(), slot(2).unwrap());
    block_on(async {
        let store = fake_link(&b, &done).await;
        presage::store::Store::close(&store).await.unwrap();
    });
    // A link stopped after its store was made: marker and store, no account.
    let path = b.store_path(&half);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"half made").unwrap();
    std::fs::write(path.with_file_name("linking"), b"").unwrap();
    assert_eq!(b.unfinished_links(), vec![half.clone()]);
    // A slot with an app database but no store had an account (the keyring may have
    // been switched under it): not an unfinished link, so its key is still checked.
    let kept = slot(3).unwrap();
    let dir = lunfa_core::storage::account_dir(&b.server_dir, &kept);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(lunfa_core::db::APP_DB_FILE), b"data").unwrap();
    assert_eq!(b.unfinished_links(), vec![half.clone()]);
    let lines: Vec<String> = b.diagnose().iter().map(ToString::to_string).collect();
    assert!(
        lines.iter().any(|l| l.contains("account acc-1 store")),
        "{lines:#?}"
    );
    assert!(
        !lines.iter().any(|l| l.contains("account acc-2 store")),
        "{lines:#?}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.contains("account acc-2") && l.contains("never finished")),
        "{lines:#?}"
    );
}

#[test]
fn a_contact_without_a_chat_gets_an_accepted_empty_one() {
    use lunfa_core::db::{APP_DB_FILE, DbKey};
    use presage::libsignal_service::prelude::Uuid;
    use presage::model::contacts::Contact;
    use presage::store::ContentsStore as _;
    let (_root, b) = backend(Server::Staging);
    block_on(async {
        let account = slot(1).unwrap();
        let mut store = fake_link(&b, &account).await;
        use presage::libsignal_service::prelude::phonenumber;
        let valentina = Uuid::from_u128(0x0000_0000_0000_4000_8000_0000_0000_0042);
        let requester = Uuid::from_u128(0x0000_0000_0000_4000_8000_0000_0000_0044);
        let number = || Some(phonenumber::parse(None, "+15555550142").unwrap());
        for (uuid, name, phone) in [
            (valentina, "Valentina", number()),
            // No usable name: left out, never shown as a number.
            (Uuid::from_u128(0x43), "+31 6 1234 5678", number()),
            // Ourselves: left out.
            (
                Uuid::from_u128(0x0000_0000_0000_4000_8000_0000_0000_0001),
                "Me",
                number(),
            ),
            // Saved by presage when they wrote, with a name they chose: not the phone's.
            (Uuid::from_u128(0x45), "Mom", None),
            // Known to the phone, but their chat is a message request.
            (requester, "Rita", number()),
        ] {
            store
                .save_contact(&Contact {
                    uuid,
                    phone_number: phone,
                    name: name.to_owned(),
                    verified: presage::proto::Verified::default(),
                    profile_key: Vec::new(),
                    expire_timer: 0,
                    expire_timer_version: 1,
                    inbox_position: 0,
                    avatar: None,
                })
                .await
                .unwrap();
        }
        presage::store::Store::close(&store).await.unwrap();
        let dir = lunfa_core::storage::account_dir(&b.server_dir, &account);
        let db = AppDb::open(&dir.join(APP_DB_FILE), &DbKey::from_bytes([6; 32]))
            .await
            .unwrap();
        // Rita wrote first and nobody accepted: a message request.
        let rita = ChatId::try_from(format!("aci:{requester}")).unwrap();
        db.save_chat(&lunfa_core::db::NewChat {
            id: rita.clone(),
            kind: lunfa_core::ChatKind::Direct,
            title: "Rita".into(),
        })
        .await
        .unwrap();
        db.save_message(&lunfa_core::db::NewMessage {
            id: MessageId::try_from(format!("7:aci:{requester}")).unwrap(),
            chat: rita.clone(),
            author: lunfa_core::db::RecipientId::try_from(format!("aci:{requester}").as_str())
                .unwrap(),
            from_me: false,
            sent_at_ms: 7,
            received_at_ms: 7,
            body: Some("hola".into()),
            status: None,
            attachments: Vec::new(),
            extras: lunfa_core::db::NewExtras::default(),
        })
        .await
        .unwrap();
        b.attach_app_db(&account, db.clone());
        std::fs::write(dir.join(BACKFILL_MARKER), b"").unwrap();
        assert!(db.chat(&rita).await.unwrap().unwrap().request);

        let contacts = Box::pin(b.contacts(&account)).await.unwrap();
        assert_eq!(contacts.len(), 1, "{contacts:?}");
        assert_eq!(contacts[0].name, "Valentina");
        assert!(!contacts[0].has_chat);
        let recipient = contacts[0].recipient.clone();

        let row = Box::pin(b.open_direct_chat(&account, &recipient))
            .await
            .unwrap();
        assert_eq!(row.id, recipient);
        assert_eq!(row.title, "Valentina");
        assert!(!row.request, "a chat we start is accepted");
        assert!(row.last_activity_ms > 0, "comes first in the list");
        let contacts = Box::pin(b.contacts(&account)).await.unwrap();
        assert!(contacts[0].has_chat);
        // Again: the same row, nothing new.
        let again = Box::pin(b.open_direct_chat(&account, &recipient))
            .await
            .unwrap();
        assert_eq!(again.id, row.id);

        // Opening a request chat by hand doesn't answer it: only its Accept does,
        // which tells the phone.
        let opened = Box::pin(b.open_direct_chat(&account, &rita)).await.unwrap();
        assert!(opened.request, "still a request");
        assert!(!db.consent(&rita).await.unwrap().accepted);

        let stranger = ChatId::try_from("aci:00000000-0000-4000-8000-000000000099").unwrap();
        let err = Box::pin(b.open_direct_chat(&account, &stranger))
            .await
            .unwrap_err();
        assert_eq!(err.kind, lunfa_core::BackendErrorKind::NotFound);
        let group = ChatId::try_from("note-to-self").unwrap();
        let err = Box::pin(b.open_direct_chat(&account, &group))
            .await
            .unwrap_err();
        assert_eq!(err.kind, lunfa_core::BackendErrorKind::NotAllowed);
        b.close().await;
        db.close().await;
    });
}

#[test]
fn a_debug_build_has_no_production_switch_and_never_links_production() {
    let (_root, b) = backend(Server::Production);
    // Test and agent runs are debug builds: they stay on staging whatever is on disk.
    std::fs::write(
        b.server_dir.join(crate::accounts::PRODUCTION_LINK_FILE),
        b"",
    )
    .unwrap();
    assert_eq!(lunfa_core::Backend::production_link(&b), None);
    let err = block_on(lunfa_core::Backend::set_production_link(&b, true)).unwrap_err();
    assert_eq!(err.kind, lunfa_core::BackendErrorKind::NotAllowed);
    let err = block_on(b.link_device("Lunfa", false, &mut |_| panic!("no code"))).unwrap_err();
    assert_eq!(err.message, lunfa_core::PRODUCTION_LINK_OFF);
    let (_root, staging) = backend(Server::Staging);
    assert_eq!(lunfa_core::Backend::production_link(&staging), None);
}

#[test]
fn a_relink_stopped_before_the_phone_linked_removes_only_its_own_store() {
    let (_root, b) = backend(Server::Staging);
    let account = slot(1).unwrap();
    let path = b.store_path(&account);
    let new = path
        .parent()
        .unwrap()
        .join("relink")
        .join(crate::accounts::STORE_FILE);
    std::fs::create_dir_all(new.parent().unwrap()).unwrap();
    std::fs::write(&path, b"the unlinked account").unwrap();
    std::fs::write(&new, b"half made").unwrap();
    *b.linking_now.borrow_mut() = Some(crate::accounts::Linking {
        account: account.clone(),
        linked: false,
        relink: true,
        same_account: false,
    });
    assert_eq!(block_on(b.link_abandoned()), None);
    assert!(!new.exists() && !new.parent().unwrap().exists());
    assert_eq!(
        std::fs::read(&path).unwrap(),
        b"the unlinked account",
        "the account's own store stays as it was"
    );
    assert!(b.linking_now.borrow().is_none());
}

#[test]
fn relinking_stays_off_production_like_linking() {
    let (_root, b) = backend(Server::Production);
    let account = slot(1).unwrap();
    let err = block_on(b.relink_device(&account, "Lunfa", false, &mut |_| {
        panic!("no code to scan on production")
    }))
    .unwrap_err();
    assert_eq!(err.kind, lunfa_core::BackendErrorKind::NotAllowed);
}

#[test]
fn a_relink_stopped_after_the_phone_said_same_account_finishes_the_swap() {
    let (_root, b) = backend(Server::Staging);
    let account = slot(1).unwrap();
    let path = b.store_path(&account);
    let new = path
        .parent()
        .unwrap()
        .join("relink")
        .join(crate::accounts::STORE_FILE);
    std::fs::create_dir_all(new.parent().unwrap()).unwrap();
    std::fs::write(&path, b"the unlinked account").unwrap();
    let mut wal = path.as_os_str().to_owned();
    wal.push("-wal");
    std::fs::write(&wal, b"old wal").unwrap();
    std::fs::write(&new, b"the new link").unwrap();
    *b.linking_now.borrow_mut() = Some(crate::accounts::Linking {
        account: account.clone(),
        linked: false,
        relink: true,
        same_account: true,
    });
    let kept = block_on(b.link_abandoned()).expect("the phone linked it: kept");
    assert_eq!(kept.id, account);
    assert_eq!(std::fs::read(&path).unwrap(), b"the new link");
    assert!(
        !std::path::Path::new(&wal).exists(),
        "the old store's wal goes with it"
    );
    assert!(!new.parent().unwrap().exists());
    assert!(b.linking_now.borrow().is_none());
}

#[test]
fn a_relink_store_left_with_its_wal_is_not_moved() {
    let (_root, b) = backend(Server::Staging);
    let account = slot(1).unwrap();
    let path = b.store_path(&account);
    let new = path
        .parent()
        .unwrap()
        .join("relink")
        .join(crate::accounts::STORE_FILE);
    std::fs::create_dir_all(new.parent().unwrap()).unwrap();
    std::fs::write(&path, b"the unlinked account").unwrap();
    std::fs::write(&new, b"the new link").unwrap();
    let mut wal = new.as_os_str().to_owned();
    wal.push("-wal");
    std::fs::write(&wal, b"its registration").unwrap();
    *b.linking_now.borrow_mut() = Some(crate::accounts::Linking {
        account: account.clone(),
        linked: false,
        relink: true,
        same_account: true,
    });
    assert_eq!(block_on(b.link_abandoned()), None);
    assert_eq!(std::fs::read(&path).unwrap(), b"the unlinked account");
}

#[test]
fn a_changed_safety_number_holds_sends_and_both_sides_see_the_same_number() {
    use lunfa_core::MessageKind;
    use lunfa_core::db::{APP_DB_FILE, DbKey};
    use lunfa_core::safety::Verified;
    use presage::libsignal_service::protocol::{
        Aci, DeviceId, Direction, IdentityKeyPair, IdentityKeyStore as _, ProtocolAddress,
    };
    use presage::store::Store as _;

    use crate::identity::{Trust, number};

    let (_root, b) = backend(Server::Staging);
    block_on(async {
        // Account A (ours, linked) and Bea, a second account whose keys we see.
        let account = slot(1).unwrap();
        let mut store = fake_link(&b, &account).await;
        let dir = lunfa_core::storage::account_dir(&b.server_dir, &account);
        let db = AppDb::open(&dir.join(APP_DB_FILE), &DbKey::from_bytes([3; 32]))
            .await
            .unwrap();
        let me = Aci::from_uuid_bytes([0, 0, 0, 0, 0, 0, 0x40, 0, 0x80, 0, 0, 0, 0, 0, 0, 1]);
        let bea = Aci::from_uuid_bytes([7; 16]);
        store
            .save_contact(&presage::model::contacts::Contact {
                uuid: bea.into(),
                phone_number: None,
                name: "Bea".into(),
                verified: Default::default(),
                profile_key: Vec::new(),
                expire_timer: 0,
                expire_timer_version: 2,
                inbox_position: 0,
                avatar: None,
            })
            .await
            .unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        let trust = Trust {
            account: &account,
            store: &store,
            db: db.clone(),
            me,
            updates: &tx,
        };
        let address = ProtocolAddress::new(
            ServiceId::from(bea).service_id_string(),
            DeviceId::new(1).unwrap(),
        );
        let mut protocol = store.aci_protocol_store();
        let keys: Vec<IdentityKeyPair> = (0..4)
            .map(|_| IdentityKeyPair::generate(&mut rand::rng()))
            .collect();
        let notice = |rx: &mut tokio::sync::mpsc::Receiver<lunfa_core::Update>| {
            let mut found = 0;
            while let Ok(update) = rx.try_recv() {
                if let lunfa_core::Update::MessageAdded { message, .. } = update {
                    assert_eq!(message.extras.kind, MessageKind::SafetyNumberChange);
                    assert_eq!(message.text, "Your safety number with Bea changed");
                    found += 1;
                }
            }
            found
        };

        // No key yet: nothing to hold. The first key is taken silently.
        trust.check([bea]).await.unwrap();
        protocol
            .save_identity(&address, keys[0].identity_key())
            .await
            .unwrap();
        trust.check([bea]).await.unwrap();
        assert_eq!(notice(&mut rx), 0);

        // Bea reinstalls: presage takes her new key as it decrypts her next message.
        assert!(
            protocol
                .is_trusted_identity(&address, keys[1].identity_key(), Direction::Receiving)
                .await
                .unwrap()
        );
        protocol
            .save_identity(&address, keys[1].identity_key())
            .await
            .unwrap();
        let err = trust.check([bea]).await.unwrap_err();
        assert_eq!(err.kind, lunfa_core::BackendErrorKind::UntrustedIdentity);
        assert!(err.message.contains("Bea"), "{}", err.message);
        assert_eq!(notice(&mut rx), 1, "the notice is pushed once");
        let chat = convert::Chat::Direct(bea.into()).id().unwrap();
        let page = db.messages(&chat, None, 10).await.unwrap();
        assert!(
            page.messages
                .iter()
                .any(|m| m.extras.kind == MessageKind::SafetyNumberChange),
            "and kept in her chat"
        );
        assert!(db.accept_identity(&chat).await.unwrap().is_some());
        trust.check([bea]).await.unwrap();

        // Her key changes during a send (libsignal-service fetched it on a 409/410): the
        // store refuses it for sending, so nothing is encrypted to it, and keeps it.
        // The check after the send adds the notice, and the next send is held.
        assert!(
            !protocol
                .is_trusted_identity(&address, keys[2].identity_key(), Direction::Sending)
                .await
                .unwrap(),
            "the send stops before it is encrypted"
        );
        assert_eq!(
            protocol.get_identity(&address).await.unwrap().as_ref(),
            Some(keys[2].identity_key())
        );
        trust.recheck([bea]).await;
        assert_eq!(notice(&mut rx), 1);
        assert!(trust.check([bea]).await.is_err());
        db.accept_identity(&chat).await.unwrap();

        // Verified on the phone: a change holds sends until accepted, however late.
        trust.observe(bea, 1, Some(true)).await.unwrap();
        protocol
            .save_identity(&address, keys[3].identity_key())
            .await
            .unwrap();
        let held = trust.observe(bea, 2, None).await.unwrap();
        assert_eq!(held.verified, Verified::Unverified);
        assert!(held.sending(u64::MAX).is_err());
        assert_eq!(notice(&mut rx), 1);

        // Both sides work out the same 60 digits; a new key changes them.
        let ours = IdentityKeyPair::generate(&mut rand::rng());
        let (mine, qr) = number(me, ours.identity_key(), bea, keys[3].identity_key()).unwrap();
        let (hers, _) = number(bea, keys[3].identity_key(), me, ours.identity_key()).unwrap();
        assert_eq!(mine.len(), 60);
        assert!(mine.bytes().all(|b| b.is_ascii_digit()));
        assert_eq!(mine, hers);
        assert!(!qr.is_empty());
        let (old, _) = number(me, ours.identity_key(), bea, keys[2].identity_key()).unwrap();
        assert_ne!(mine, old);
        drop(protocol);
        db.close().await;
        presage::store::Store::close(&store).await.unwrap();
    });
}

/// Bob, in memory, with his published keys, and a session to him in `alice`'s store.
async fn session_to_bob(
    alice: &presage_store_sqlite::SqliteStore,
    alice_at: &presage::libsignal_service::protocol::ProtocolAddress,
    bob_at: &presage::libsignal_service::protocol::ProtocolAddress,
) -> presage::libsignal_service::protocol::InMemSignalProtocolStore {
    use presage::libsignal_service::protocol::{
        DeviceId, GenericSignedPreKey as _, IdentityKeyPair, InMemSignalProtocolStore, KeyPair,
        KyberPreKeyRecord, KyberPreKeyStore as _, PreKeyBundle, PreKeyRecord, PreKeyStore as _,
        SignedPreKeyRecord, SignedPreKeyStore as _, Timestamp, kem, process_prekey_bundle,
    };
    use presage::store::Store as _;

    let mut rng = rand::rng();
    let identity = IdentityKeyPair::generate(&mut rng);
    let mut bob = InMemSignalProtocolStore::new(identity, 7).unwrap();
    let (pre, signed) = (KeyPair::generate(&mut rng), KeyPair::generate(&mut rng));
    let kyber = kem::KeyPair::generate(kem::KeyType::Kyber1024, &mut rng);
    let sign = |bytes: &[u8]| {
        identity
            .private_key()
            .calculate_signature(bytes, &mut rand::rng())
            .unwrap()
    };
    let (signed_sig, kyber_sig) = (
        sign(&signed.public_key.serialize()),
        sign(&kyber.public_key.serialize()),
    );
    let bundle = PreKeyBundle::new(
        7,
        DeviceId::new(1).unwrap(),
        Some((1.into(), pre.public_key)),
        2.into(),
        signed.public_key,
        signed_sig.to_vec(),
        3.into(),
        kyber.public_key.clone(),
        kyber_sig.to_vec(),
        *identity.identity_key(),
    )
    .unwrap();
    let at = Timestamp::from_epoch_millis(1);
    bob.save_pre_key(1.into(), &PreKeyRecord::new(1.into(), &pre))
        .await
        .unwrap();
    bob.save_signed_pre_key(
        2.into(),
        &SignedPreKeyRecord::new(2.into(), at, &signed, &signed_sig),
    )
    .await
    .unwrap();
    bob.save_kyber_pre_key(
        3.into(),
        &KyberPreKeyRecord::new(3.into(), at, &kyber, &kyber_sig),
    )
    .await
    .unwrap();
    let mut store = alice.aci_protocol_store();
    process_prekey_bundle(
        bob_at,
        alice_at,
        &mut store.clone(),
        &mut store,
        &bundle,
        std::time::SystemTime::now(),
        &mut rng,
    )
    .await
    .unwrap();
    bob
}

/// Bob reads what `from` sent him.
async fn read_from(
    bob: &mut presage::libsignal_service::protocol::InMemSignalProtocolStore,
    from: &presage::libsignal_service::protocol::ProtocolAddress,
    bob_at: &presage::libsignal_service::protocol::ProtocolAddress,
    sent: presage::libsignal_service::protocol::CiphertextMessage,
) -> Result<(), String> {
    presage::libsignal_service::protocol::message_decrypt(
        &sent,
        from,
        bob_at,
        &mut bob.session_store,
        &mut bob.identity_store,
        &mut bob.pre_key_store,
        &bob.signed_pre_key_store,
        &mut bob.kyber_pre_key_store,
        &mut rand::rng(),
    )
    .await
    .map(|_| ())
    .map_err(|err| err.to_string())
}

/// A session store that, after each load, waits at `barrier` for the other sends to load
/// too: what two sends at once do when presage's store awaits between a load and its
/// store, made certain for the test.
struct LoadTogether<S> {
    inner: S,
    barrier: std::rc::Rc<tokio::sync::Barrier>,
    /// Waited for before storing, to choose which of two operations stores last.
    store_after: Option<std::rc::Rc<tokio::sync::Notify>>,
    /// Told once this handle has stored.
    stored: Option<std::rc::Rc<tokio::sync::Notify>>,
    /// Slept after each load: room for anything not kept out by a lock to load too.
    pause: Option<std::time::Duration>,
}

impl<S> LoadTogether<S> {
    fn new(inner: S, barrier: &std::rc::Rc<tokio::sync::Barrier>) -> Self {
        Self {
            inner,
            barrier: std::rc::Rc::clone(barrier),
            store_after: None,
            stored: None,
            pause: None,
        }
    }
}

impl<S: presage::libsignal_service::protocol::SessionStore>
    presage::libsignal_service::protocol::SessionStore for LoadTogether<S>
{
    fn load_session<'life0, 'life1, 'async_trait>(
        &'life0 self,
        address: &'life1 presage::libsignal_service::protocol::ProtocolAddress,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = Result<
                        Option<presage::libsignal_service::protocol::SessionRecord>,
                        presage::libsignal_service::protocol::SignalProtocolError,
                    >,
                > + 'async_trait,
        >,
    >
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let loaded = self.inner.load_session(address).await;
            self.barrier.wait().await;
            if let Some(pause) = self.pause {
                tokio::time::sleep(pause).await;
            }
            loaded
        })
    }

    fn store_session<'life0, 'life1, 'life2, 'async_trait>(
        &'life0 mut self,
        address: &'life1 presage::libsignal_service::protocol::ProtocolAddress,
        record: &'life2 presage::libsignal_service::protocol::SessionRecord,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = Result<(), presage::libsignal_service::protocol::SignalProtocolError>,
                > + 'async_trait,
        >,
    >
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            if let Some(first) = &self.store_after {
                first.notified().await;
            }
            let stored = self.inner.store_session(address, record).await;
            if let Some(stored) = &self.stored {
                stored.notify_one();
            }
            stored
        })
    }
}

/// Two sends at once to the same person, encrypted from the same session in presage's
/// store: each reads the session, awaits the store, and writes it back, so both use the
/// same counter and the second can't be read ("message with old counter": the lost
/// messages of the live run of 28/12). Taking the account's turn around each (the lock
/// [`Handle::encrypt_turn`] takes) keeps them apart, and both are read.
///
/// [`Handle::encrypt_turn`]: crate::live::Handle::encrypt_turn
#[test]
fn sends_at_once_need_the_account_s_turn_or_a_message_is_lost() {
    use presage::libsignal_service::protocol::{
        DeviceId, IdentityKeyPair, ProtocolAddress, message_encrypt,
    };
    use presage::store::{StateStore as _, Store as _};

    let (_root, b) = backend(Server::Staging);
    block_on(async {
        let account = slot(1).unwrap();
        let store = fake_link(&b, &account).await;
        store
            .set_aci_identity_key_pair(IdentityKeyPair::generate(&mut rand::rng()))
            .await
            .unwrap();
        let alice_at = ProtocolAddress::new("alice".to_owned(), DeviceId::new(1).unwrap());

        // Each send has its own handle on the store, as each send task does. In the race,
        // both load before either stores; in turn, the second can't load until the first
        // has stored, so the barrier lets each through alone.
        let barrier = std::rc::Rc::new(tokio::sync::Barrier::new(2));
        let alone = std::rc::Rc::new(tokio::sync::Barrier::new(1));
        let encrypt = |to: &ProtocolAddress, text: &'static [u8], together: bool| {
            let mut sessions = LoadTogether::new(
                store.aci_protocol_store(),
                if together { &barrier } else { &alone },
            );
            let mut identities = store.aci_protocol_store();
            let (alice_at, to) = (alice_at.clone(), to.clone());
            async move {
                message_encrypt(
                    text,
                    &to,
                    &alice_at,
                    &mut sessions,
                    &mut identities,
                    std::time::SystemTime::now(),
                    &mut rand::rng(),
                )
                .await
                .unwrap()
            }
        };
        // At once: the second reuses the first's counter.
        let bob_at = ProtocolAddress::new("bob".to_owned(), DeviceId::new(1).unwrap());
        let mut bob = session_to_bob(&store, &alice_at, &bob_at).await;
        let (first, second) = futures::join!(
            encrypt(&bob_at, b"uno", true),
            encrypt(&bob_at, b"dos", true)
        );
        read_from(&mut bob, &alice_at, &bob_at, first)
            .await
            .unwrap();
        let lost = read_from(&mut bob, &alice_at, &bob_at, second).await;
        assert!(
            lost.as_ref().is_err_and(|err| err.contains("old counter")),
            "two sends at once didn't clash: {lost:?}"
        );

        // In turn, to someone else: both are read.
        let cleo_at = ProtocolAddress::new("cleo".to_owned(), DeviceId::new(1).unwrap());
        let mut cleo = session_to_bob(&store, &alice_at, &cleo_at).await;
        let turn = tokio::sync::Mutex::new(());
        let in_turn = |text| {
            let (turn, send) = (&turn, encrypt(&cleo_at, text, false));
            async move {
                let _turn = turn.lock().await;
                send.await
            }
        };
        let (third, fourth) = futures::join!(in_turn(b"tres"), in_turn(b"cuatro"));
        read_from(&mut cleo, &alice_at, &cleo_at, third)
            .await
            .unwrap();
        read_from(&mut cleo, &alice_at, &cleo_at, fourth)
            .await
            .unwrap();
    });
}

/// A message read while one is sent to the same person, from the same session in
/// presage's store (a delivery receipt arriving while we send the next message, the
/// live run of 28/12 after #328): the decrypt loads the session, the encrypt loads it
/// too and stores its next sending counter, then the decrypt stores what it loaded with
/// the counter as it was. The next message reuses that counter, and the recipient can't
/// read it ("old counter"). The account's send turn ([`Handle::encrypt_turn`]) doesn't
/// help, because receiving never takes it: only one lock held by every encrypt and
/// every decrypt, from loading the session to storing it, keeps both (the fork patch in
/// `/mnt/project-files/handover/session-lock/`).
///
/// [`Handle::encrypt_turn`]: crate::live::Handle::encrypt_turn
#[test]
fn a_message_read_while_one_is_sent_loses_the_next_unless_both_hold_one_lock() {
    use presage::libsignal_service::protocol::{
        CiphertextMessage, DeviceId, IdentityKeyPair, ProtocolAddress, message_decrypt_signal,
        message_encrypt,
    };
    use presage::store::{StateStore as _, Store as _};
    use std::rc::Rc;

    let (_root, b) = backend(Server::Staging);
    block_on(async {
        let account = slot(1).unwrap();
        let store = fake_link(&b, &account).await;
        store
            .set_aci_identity_key_pair(IdentityKeyPair::generate(&mut rand::rng()))
            .await
            .unwrap();
        let alice_at = ProtocolAddress::new("alice".to_owned(), DeviceId::new(1).unwrap());
        let alone = Rc::new(tokio::sync::Barrier::new(1));
        let send = |to: &ProtocolAddress, text: &'static [u8], sessions| {
            let mut sessions: LoadTogether<_> = sessions;
            let mut identities = store.aci_protocol_store();
            let (alice_at, to) = (alice_at.clone(), to.clone());
            async move {
                message_encrypt(
                    text,
                    &to,
                    &alice_at,
                    &mut sessions,
                    &mut identities,
                    std::time::SystemTime::now(),
                    &mut rand::rng(),
                )
                .await
                .unwrap()
            }
        };
        let read = |from: &ProtocolAddress, sent: CiphertextMessage, sessions| {
            let mut sessions: LoadTogether<_> = sessions;
            let mut identities = store.aci_protocol_store();
            let (alice_at, from) = (alice_at.clone(), from.clone());
            async move {
                let CiphertextMessage::SignalMessage(sent) = sent else {
                    panic!("not a message on an open session");
                };
                message_decrypt_signal(
                    &sent,
                    &from,
                    &alice_at,
                    &mut sessions,
                    &mut identities,
                    &mut rand::rng(),
                )
                .await
                .map(|_| ())
                .map_err(|err| err.to_string())
            }
        };
        // A session both ways, and a second message from them on it (their receipt).
        let talk = |to: ProtocolAddress| {
            let (store, alice_at, alone) = (&store, alice_at.clone(), &alone);
            let (send, read) = (&send, &read);
            async move {
                let mut them = session_to_bob(store, &alice_at, &to).await;
                let hello = send(
                    &to,
                    b"hola",
                    LoadTogether::new(store.aci_protocol_store(), alone),
                )
                .await;
                read_from(&mut them, &alice_at, &to, hello).await.unwrap();
                let first = answer(&mut them, &to, &alice_at, b"recibido").await;
                let second = answer(&mut them, &to, &alice_at, b"recibido 2").await;
                read(
                    &to,
                    first,
                    LoadTogether::new(store.aci_protocol_store(), alone),
                )
                .await
                .unwrap();
                (them, second)
            }
        };

        // Unlocked, as presage receives today: the decrypt stores last, over the send.
        let bob_at = ProtocolAddress::new("bob".to_owned(), DeviceId::new(1).unwrap());
        let (mut bob, receipt) = talk(bob_at.clone()).await;
        let together = Rc::new(tokio::sync::Barrier::new(2));
        let sent_first = Rc::new(tokio::sync::Notify::new());
        let mut sending = LoadTogether::new(store.aci_protocol_store(), &together);
        sending.stored = Some(Rc::clone(&sent_first));
        let mut reading = LoadTogether::new(store.aci_protocol_store(), &together);
        reading.store_after = Some(Rc::clone(&sent_first));
        let (uno, receipt_read) = futures::join!(
            send(&bob_at, b"uno", sending),
            read(&bob_at, receipt, reading)
        );
        receipt_read.unwrap();
        let dos = send(
            &bob_at,
            b"dos",
            LoadTogether::new(store.aci_protocol_store(), &alone),
        )
        .await;
        read_from(&mut bob, &alice_at, &bob_at, uno).await.unwrap();
        let lost = read_from(&mut bob, &alice_at, &bob_at, dos).await;
        assert!(
            lost.as_ref().is_err_and(|err| err.contains("old counter")),
            "a read beside a send didn't clash: {lost:?}"
        );

        // The fork's own lock (forks patches 9 and 10), to someone else: every message
        // is read. One lock per account, whichever handle asks for it.
        use presage::libsignal_service::ServiceIdExt as _;
        use presage::libsignal_service::session_store::SessionStoreExt as _;
        let lock = store
            .aci_protocol_store()
            .session_lock()
            .expect("presage's store has the fork's session lock");
        for other in [
            store.pni_protocol_store().session_lock(),
            store.clone().aci_protocol_store().session_lock(),
        ] {
            assert!(
                other.is_some_and(|other| std::sync::Arc::ptr_eq(&lock, &other)),
                "one account's handles hold different session locks"
            );
        }
        let me = presage::libsignal_service::protocol::Aci::from_uuid_bytes([1; 16]);
        let cleo = presage::libsignal_service::protocol::Aci::from_uuid_bytes([3; 16]);
        let cleo_at = cleo.to_protocol_address(DeviceId::new(1).unwrap()).unwrap();
        let (mut cleo_phone, _) = talk(cleo_at.clone()).await;
        let receipt = answer(&mut cleo_phone, &cleo_at, &alice_at, &padded_receipt()).await;
        // We send holding the lock, as the fork's sender does, and pause between loading
        // the session and storing it. libsignal-service's own cipher reads the receipt
        // meanwhile and stores only after the send has: with the lock it loads after the
        // send stored too, and all is well; without it, it loaded before, so it stores the
        // old sending counter and "cuatro" can't be read. No timing decides which.
        let tres_stored = Rc::new(tokio::sync::Notify::new());
        let mut sending = LoadTogether::new(store.aci_protocol_store(), &alone);
        sending.pause = Some(std::time::Duration::from_millis(100));
        sending.stored = Some(Rc::clone(&tres_stored));
        let locked_send = async {
            let _held = lock.lock().await;
            send(&cleo_at, b"tres", sending).await
        };
        let mut cipher = presage::libsignal_service::cipher::ServiceCipher::new(
            StoreAfter {
                inner: store.aci_protocol_store(),
                after: Rc::clone(&tres_stored),
            },
            Vec::new(),
            me.to_protocol_address(DeviceId::new(2).unwrap()).unwrap(),
        );
        let mut rng = rand::rng();
        let read_receipt = cipher.open_envelope(envelope(cleo, me, receipt), &mut rng);
        let (tres, receipt_read) = futures::join!(locked_send, read_receipt);
        assert!(
            matches!(receipt_read, Ok(Some(_))),
            "the receipt wasn't read: {receipt_read:?}"
        );
        let cuatro = send(
            &cleo_at,
            b"cuatro",
            LoadTogether::new(store.aci_protocol_store(), &alone),
        )
        .await;
        read_from(&mut cleo_phone, &alice_at, &cleo_at, tres)
            .await
            .unwrap();
        let fourth = read_from(&mut cleo_phone, &alice_at, &cleo_at, cuatro).await;
        assert!(
            fourth.is_ok(),
            "the fork's cipher read beside a locked send without the lock: {fourth:?}"
        );
    });
}

/// A whole protocol store whose session stores wait for `after`: for a cipher of
/// libsignal-service's own, to make it store last when nothing keeps it out while another
/// operation is between its load and its store. Everything else goes straight to `inner`,
/// the session lock too.
#[derive(Clone)]
struct StoreAfter<S> {
    inner: S,
    after: std::rc::Rc<tokio::sync::Notify>,
}

mod store_after {
    use async_trait::async_trait;
    use presage::libsignal_service::prelude::Uuid;
    use presage::libsignal_service::protocol::DeviceId;
    use presage::libsignal_service::protocol::{
        Direction, IdentityChange, IdentityKey, IdentityKeyPair, IdentityKeyStore, KyberPreKeyId,
        KyberPreKeyRecord, KyberPreKeyStore, PreKeyId, PreKeyRecord, PreKeyStore, ProtocolAddress,
        PublicKey, SenderKeyRecord, SenderKeyStore, ServiceId, SessionRecord, SessionStore,
        SignalProtocolError, SignedPreKeyId, SignedPreKeyRecord, SignedPreKeyStore,
    };
    use presage::libsignal_service::session_store::{SessionLock, SessionStoreExt};

    use super::StoreAfter;

    type Result<T> = std::result::Result<T, SignalProtocolError>;

    #[async_trait(?Send)]
    impl<S: SessionStore> SessionStore for StoreAfter<S> {
        async fn load_session(&self, address: &ProtocolAddress) -> Result<Option<SessionRecord>> {
            self.inner.load_session(address).await
        }
        async fn store_session(
            &mut self,
            address: &ProtocolAddress,
            record: &SessionRecord,
        ) -> Result<()> {
            self.after.notified().await;
            self.inner.store_session(address, record).await
        }
    }

    #[async_trait(?Send)]
    impl<S: SessionStoreExt> SessionStoreExt for StoreAfter<S> {
        fn session_lock(&self) -> Option<SessionLock> {
            self.inner.session_lock()
        }
        async fn get_sub_device_sessions(&self, name: &ServiceId) -> Result<Vec<DeviceId>> {
            self.inner.get_sub_device_sessions(name).await
        }
        async fn delete_session(&self, address: &ProtocolAddress) -> Result<()> {
            self.inner.delete_session(address).await
        }
        async fn delete_all_sessions(&self, address: &ServiceId) -> Result<usize> {
            self.inner.delete_all_sessions(address).await
        }
    }

    #[async_trait(?Send)]
    impl<S: IdentityKeyStore> IdentityKeyStore for StoreAfter<S> {
        async fn get_identity_key_pair(&self) -> Result<IdentityKeyPair> {
            self.inner.get_identity_key_pair().await
        }
        async fn get_local_registration_id(&self) -> Result<u32> {
            self.inner.get_local_registration_id().await
        }
        async fn save_identity(
            &mut self,
            address: &ProtocolAddress,
            identity: &IdentityKey,
        ) -> Result<IdentityChange> {
            self.inner.save_identity(address, identity).await
        }
        async fn is_trusted_identity(
            &self,
            address: &ProtocolAddress,
            identity: &IdentityKey,
            direction: Direction,
        ) -> Result<bool> {
            self.inner
                .is_trusted_identity(address, identity, direction)
                .await
        }
        async fn get_identity(&self, address: &ProtocolAddress) -> Result<Option<IdentityKey>> {
            self.inner.get_identity(address).await
        }
    }

    #[async_trait(?Send)]
    impl<S: PreKeyStore> PreKeyStore for StoreAfter<S> {
        async fn get_pre_key(&self, id: PreKeyId) -> Result<PreKeyRecord> {
            self.inner.get_pre_key(id).await
        }
        async fn save_pre_key(&mut self, id: PreKeyId, record: &PreKeyRecord) -> Result<()> {
            self.inner.save_pre_key(id, record).await
        }
        async fn remove_pre_key(&mut self, id: PreKeyId) -> Result<()> {
            self.inner.remove_pre_key(id).await
        }
    }

    #[async_trait(?Send)]
    impl<S: SignedPreKeyStore> SignedPreKeyStore for StoreAfter<S> {
        async fn get_signed_pre_key(&self, id: SignedPreKeyId) -> Result<SignedPreKeyRecord> {
            self.inner.get_signed_pre_key(id).await
        }
        async fn save_signed_pre_key(
            &mut self,
            id: SignedPreKeyId,
            record: &SignedPreKeyRecord,
        ) -> Result<()> {
            self.inner.save_signed_pre_key(id, record).await
        }
    }

    #[async_trait(?Send)]
    impl<S: KyberPreKeyStore> KyberPreKeyStore for StoreAfter<S> {
        async fn get_kyber_pre_key(&self, id: KyberPreKeyId) -> Result<KyberPreKeyRecord> {
            self.inner.get_kyber_pre_key(id).await
        }
        async fn save_kyber_pre_key(
            &mut self,
            id: KyberPreKeyId,
            record: &KyberPreKeyRecord,
        ) -> Result<()> {
            self.inner.save_kyber_pre_key(id, record).await
        }
        async fn mark_kyber_pre_key_used(
            &mut self,
            id: KyberPreKeyId,
            ec_prekey_id: SignedPreKeyId,
            base_key: &PublicKey,
        ) -> Result<()> {
            self.inner
                .mark_kyber_pre_key_used(id, ec_prekey_id, base_key)
                .await
        }
    }

    impl<S: presage::libsignal_service::protocol::ProtocolStore>
        presage::libsignal_service::protocol::ProtocolStore for StoreAfter<S>
    {
    }

    #[async_trait(?Send)]
    impl<S: SenderKeyStore> SenderKeyStore for StoreAfter<S> {
        async fn store_sender_key(
            &mut self,
            sender: &ProtocolAddress,
            id: Uuid,
            record: &SenderKeyRecord,
        ) -> Result<()> {
            self.inner.store_sender_key(sender, id, record).await
        }
        async fn load_sender_key(
            &mut self,
            sender: &ProtocolAddress,
            id: Uuid,
        ) -> Result<Option<SenderKeyRecord>> {
            self.inner.load_sender_key(sender, id).await
        }
    }
}

/// A delivery receipt as Signal's apps send it: a `Content`, padded (ISO 7816).
fn padded_receipt() -> Vec<u8> {
    use presage::libsignal_service::proto::{Content, ReceiptMessage, content, receipt_message};
    let mut bytes = prost::Message::encode_to_vec(&Content {
        content: Some(content::Content::ReceiptMessage(ReceiptMessage {
            r#type: Some(receipt_message::Type::Delivery.into()),
            timestamp: vec![1],
        })),
        ..Default::default()
    });
    bytes.push(0x80);
    bytes.resize(bytes.len().div_ceil(160) * 160, 0);
    bytes
}

/// `sent` from `from` to `to`, as the server hands it over.
fn envelope(
    from: presage::libsignal_service::protocol::Aci,
    to: presage::libsignal_service::protocol::Aci,
    sent: presage::libsignal_service::protocol::CiphertextMessage,
) -> presage::libsignal_service::proto::Envelope {
    use presage::libsignal_service::proto::{Envelope, envelope};
    Envelope {
        r#type: Some(envelope::Type::DoubleRatchet.into()),
        source_service_id: Some(from.service_id_string()),
        source_device_id: Some(1),
        destination_service_id: Some(to.service_id_string()),
        client_timestamp: Some(1),
        server_timestamp: Some(1),
        content: Some(sent.serialize().to_vec()),
        ..Default::default()
    }
}

/// What `them`, at `from`, sends to `to` on their session.
async fn answer(
    them: &mut presage::libsignal_service::protocol::InMemSignalProtocolStore,
    from: &presage::libsignal_service::protocol::ProtocolAddress,
    to: &presage::libsignal_service::protocol::ProtocolAddress,
    text: &[u8],
) -> presage::libsignal_service::protocol::CiphertextMessage {
    presage::libsignal_service::protocol::message_encrypt(
        text,
        to,
        from,
        &mut them.session_store,
        &mut them.identity_store,
        std::time::SystemTime::now(),
        &mut rand::rng(),
    )
    .await
    .unwrap()
}

/// Our texts are saved before they go to Signal, so a quit or a crash mid-send can't
/// leave our own history without one the recipient got (live run, 28/12: 6 of 20 kills
/// shortly after a send). At the next start each still `sending` is settled: `sent` if
/// presage's store has it (presage saves a message there once Signal took it), `failed`
/// otherwise, to send again at its own time.
#[test]
fn a_text_cut_off_mid_send_is_kept_and_settled_at_the_next_start() {
    use crate::convert::tests::{content_to, data};
    use crate::convert::{Chat, Text};
    use lunfa_core::MessageKind;
    use lunfa_core::db::{APP_DB_FILE, DbKey};
    use presage::libsignal_service::content::ContentBody;
    use presage::libsignal_service::protocol::Aci;
    use presage::store::Thread;

    let (_root, b) = backend(Server::Staging);
    block_on(async {
        let account = slot(1).unwrap();
        let store = fake_link(&b, &account).await;
        let dir = lunfa_core::storage::account_dir(&b.server_dir, &account);
        let db = AppDb::open(&dir.join(APP_DB_FILE), &DbKey::from_bytes([5; 32]))
            .await
            .unwrap();
        let me = Aci::from_uuid_bytes([1; 16]);
        let ana = Aci::from_uuid_bytes([7; 16]);
        let text = |body: &str, sent_at_ms| Text {
            chat: Chat::Direct(ana.into()),
            author: me.into(),
            from_me: true,
            body: body.to_owned(),
            sent_at_ms,
            kind: MessageKind::Text,
            quote: None,
            mentions: Vec::new(),
            attachments: Vec::new(),
            expire_timer_s: None,
            view_once: false,
            group_call: None,
        };
        // Three texts saved as they went out; Signal took the first before the crash. Ana's
        // receipt for it came at the third's millisecond (the mock server tests, 28/12).
        for (body, at) in [("llegó", 1_000), ("no llegó", 2_000), ("tampoco", 3_000)] {
            crate::mirror::sending_files(&db, &store, &text(body, at))
                .await
                .unwrap();
        }
        store
            .save_message(
                &Thread::Contact(ana.into()),
                content_to(me, ana, ContentBody::DataMessage(data("llegó", 1_000))),
            )
            .await
            .unwrap();
        let mut receipt = content_to(
            ana,
            me,
            ContentBody::ReceiptMessage(presage::libsignal_service::proto::ReceiptMessage {
                r#type: Some(
                    presage::libsignal_service::proto::receipt_message::Type::Delivery.into(),
                ),
                timestamp: vec![1_000],
            }),
        );
        receipt.metadata.client_timestamp =
            (std::time::UNIX_EPOCH + std::time::Duration::from_millis(3_000)).into();
        store
            .save_message(&Thread::Contact(ana.into()), receipt)
            .await
            .unwrap();
        let status = |at| {
            let db = &db;
            async move {
                let id = crate::convert::message_id(at, &me.into()).unwrap();
                db.message(&id).await.unwrap().unwrap().status
            }
        };
        assert_eq!(status(1_000).await, Some(MessageStatus::Sending));

        // The next start: the mirror settles, then fails what's left.
        crate::outbox::settle(&db, &store, me).await;
        db.fail_unfinished_sends(crate::started_ms()).await.unwrap();
        assert_eq!(status(1_000).await, Some(MessageStatus::Sent));
        assert_eq!(status(2_000).await, Some(MessageStatus::Failed));
        assert_eq!(status(3_000).await, Some(MessageStatus::Failed));
        db.close().await;
        presage::store::Store::close(&store).await.unwrap();
    });
}

/// A message that couldn't be decrypted leaves a notice in its sender's chat (the live
/// run of 28/12 lost one without a word): kept as its own kind, never unread.
#[test]
fn a_message_that_could_not_be_read_leaves_a_notice_in_its_chat() {
    use lunfa_core::db::{APP_DB_FILE, DbKey, NewChat};
    use lunfa_core::{ChatKind, MessageKind};
    use presage::libsignal_service::protocol::Aci;

    let (_root, b) = backend(Server::Staging);
    block_on(async {
        let account = slot(1).unwrap();
        let store = fake_link(&b, &account).await;
        let dir = lunfa_core::storage::account_dir(&b.server_dir, &account);
        let db = AppDb::open(&dir.join(APP_DB_FILE), &DbKey::from_bytes([5; 32]))
            .await
            .unwrap();
        let me = Aci::from_uuid_bytes([1; 16]);
        let ana = ServiceId::from(Aci::from_uuid_bytes([7; 16]));
        let chat = crate::convert::Chat::Direct(ana).id().unwrap();
        db.save_chat(&NewChat {
            id: chat.clone(),
            kind: ChatKind::Direct,
            title: "Ana".to_owned(),
        })
        .await
        .unwrap();
        let id = crate::convert::message_id(1_000, &ana).unwrap();
        let notice = crate::delivery_issue::notice(id, chat.clone(), "Ana", 1_000);
        assert!(
            crate::mirror::message(&db, &store, me, &notice)
                .await
                .unwrap()
        );

        let page = db.messages(&chat, None, 10).await.unwrap();
        let [shown] = page.messages.as_slice() else {
            panic!("{:?}", page.messages);
        };
        assert_eq!(shown.extras.kind, MessageKind::DeliveryIssue);
        assert_eq!(
            shown.text,
            "A message from Ana couldn't be read. Ask them to send it again."
        );
        let row = db.chat(&chat).await.unwrap().unwrap();
        assert_eq!(row.unread_count, 0, "a notice is never unread");

        // A run of failures gets one notice; a message read in between ends the run.
        assert!(crate::delivery_issue::already_noted(&db, &chat).await);
        let read = lunfa_core::Message {
            id: crate::convert::message_id(2_000, &ana).unwrap(),
            chat: chat.clone(),
            from_me: false,
            sender_name: Some("Ana".to_owned()),
            text: "hola".to_owned(),
            sent_at_ms: 2_000,
            status: None,
            attachments: Vec::new(),
            extras: lunfa_core::MessageExtras::default(),
        };
        assert!(
            crate::mirror::message(&db, &store, me, &read)
                .await
                .unwrap()
        );
        assert!(!crate::delivery_issue::already_noted(&db, &chat).await);
        db.close().await;
    });
}

/// A text is kept as it's asked for, not when its turn to go comes (VM, 28/12: six
/// typed fast on a slow network, the chat opened again, only the first showed; and a
/// kill right after Enter left no copy). Each kept text is in the chat, `sending`, at a
/// time of its own, and its send goes at that time.
#[test]
fn texts_waiting_their_turn_are_kept_as_they_are_asked_for() {
    use lunfa_core::Backend as _;
    use lunfa_core::db::{APP_DB_FILE, DbKey};

    let (_root, b) = backend(Server::Staging);
    block_on(async {
        let account = slot(1).unwrap();
        let store = fake_link(&b, &account).await;
        let dir = lunfa_core::storage::account_dir(&b.server_dir, &account);
        let db = AppDb::open(&dir.join(APP_DB_FILE), &DbKey::from_bytes([5; 32]))
            .await
            .unwrap();
        b.attach_app_db(&account, db.clone());
        let chat = crate::convert::Chat::NoteToSelf.id().unwrap();
        for text in ["uno", "dos", "dos"] {
            b.hold_text(&account, &chat, text, None, &[]).await;
        }

        let page = db.messages(&chat, None, 10).await.unwrap();
        let kept: Vec<_> = page
            .messages
            .iter()
            .map(|m| (m.text.as_str(), m.status, m.sent_at_ms))
            .collect();
        assert_eq!(kept.len(), 3, "{kept:?}");
        assert!(
            kept.iter()
                .all(|(_, s, _)| *s == Some(MessageStatus::Sending))
        );
        assert!(
            kept.windows(2).all(|w| w[0].2 < w[1].2),
            "each its own time: {kept:?}"
        );
        // Their sends take those times, the same words oldest first.
        let at = |text| b.stamp_for(&account, &chat, text, None).unwrap();
        assert_eq!(at("dos"), kept[1].2);
        assert_eq!(at("dos"), kept[2].2);
        assert_eq!(at("uno"), kept[0].2);
        assert!(at("uno") > kept[2].2, "a new text gets a new time");
        db.close().await;
        presage::store::Store::close(&store).await.unwrap();
    });
}

/// Files are kept as they're asked for too, with their caption and what is known of them
/// before they're read: a photo carries no name, a document its name. Refused before
/// they go (a file gone since), they show failed; sent, the files as they really are
/// take the place of what was known.
#[test]
fn files_waiting_their_turn_are_kept_and_fail_visibly() {
    use lunfa_core::Backend as _;
    use lunfa_core::db::{APP_DB_FILE, DbKey};
    use lunfa_core::{HeldFile, MessageKind};

    let (_root, b) = backend(Server::Staging);
    block_on(async {
        let account = slot(1).unwrap();
        let store = fake_link(&b, &account).await;
        let dir = lunfa_core::storage::account_dir(&b.server_dir, &account);
        let db = AppDb::open(&dir.join(APP_DB_FILE), &DbKey::from_bytes([5; 32]))
            .await
            .unwrap();
        b.attach_app_db(&account, db.clone());
        let chat = crate::convert::Chat::NoteToSelf.id().unwrap();
        let file = |name: &str, content_type: &str| HeldFile {
            file_name: name.to_owned(),
            content_type: content_type.to_owned(),
            size_bytes: 1234,
            voice_note: false,
        };
        let files = [
            file("IMG_0001.jpg", "image/jpeg"),
            file("plan.pdf", "application/pdf"),
        ];
        b.hold_files(&account, &chat, "mirá", &files, None).await;
        b.hold_files(&account, &chat, "mirá", &files[1..], None)
            .await;

        let page = db.messages(&chat, None, 10).await.unwrap();
        let [first, second] = page.messages.as_slice() else {
            panic!("two kept: {:?}", page.messages.len());
        };
        assert_eq!(first.text, "mirá");
        assert_eq!(first.status, Some(MessageStatus::Sending));
        let names: Vec<_> = first
            .attachments
            .iter()
            .map(|a| a.file_name.as_deref())
            .collect();
        assert_eq!(names, [None, Some("plan.pdf")], "no name for a photo (#61)");

        // The first can't be read any more: it failed, caption and all.
        b.unhold_files(&account, &chat, "mirá", None).await;
        let shown = db.message(&first.id).await.unwrap().unwrap();
        assert_eq!(shown.status, Some(MessageStatus::Failed));
        assert_eq!(shown.text, "mirá");

        // The second goes at its kept time, its file as it really is.
        let at = b.take_held(&account, &chat, "mirá", None, true).unwrap();
        assert_eq!(at, second.sent_at_ms);
        let me = b.linked(&account).await.unwrap().me;
        let sending = crate::convert::Text {
            chat: crate::convert::Chat::NoteToSelf,
            author: me.into(),
            from_me: true,
            body: "mirá".to_owned(),
            sent_at_ms: at,
            kind: MessageKind::Text,
            quote: None,
            mentions: Vec::new(),
            attachments: vec![crate::convert::RawAttachment {
                content_type: "application/pdf".to_owned(),
                size_bytes: 999,
                width: None,
                height: None,
                blurhash: None,
                file_name: Some("plan.pdf".to_owned()),
                voice_note: false,
                gif: false,
                pointer: Vec::new(),
            }],
            expire_timer_s: None,
            view_once: false,
            group_call: None,
        };
        crate::mirror::sending_files(&db, &store, &sending)
            .await
            .unwrap();
        let shown = db.message(&second.id).await.unwrap().unwrap();
        let sizes: Vec<_> = shown.attachments.iter().map(|a| a.size_bytes).collect();
        assert_eq!(sizes, [999], "one file, as it really is");
        db.close().await;
        presage::store::Store::close(&store).await.unwrap();
    });
}
