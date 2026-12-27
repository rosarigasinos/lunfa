//! Linking from the app (#213): the link runs beside the other commands, one at a time,
//! and can be cancelled.

#![cfg(test)]

use lunfa_core::{Command, Core, ErrorCode, Event, FakeBackend, RequestId};

fn link(request_id: u64) -> Command {
    Command::LinkDevice {
        request_id: RequestId(request_id),
        device_name: "Lunfa".into(),
        timeout_secs: 900,
        history: false,
        account: None,
    }
}

/// The next event that answers a command (progress and pushes skipped).
fn answer(events: &mut tokio::sync::mpsc::Receiver<Event>) -> Event {
    loop {
        let event = events.blocking_recv().expect("an answer");
        if event.request_id().is_some() {
            return event;
        }
    }
}

fn code(event: &Event) -> ErrorCode {
    match event {
        Event::Error { code, .. } => *code,
        other => panic!("expected an error, got {other:?}"),
    }
}

fn until_ready(events: &mut tokio::sync::mpsc::Receiver<Event>) {
    loop {
        if let Some(Event::StartupState { state, .. }) = events.blocking_recv()
            && state >= lunfa_core::StartupState::Ready
        {
            return;
        }
    }
}

#[test]
fn a_waiting_link_leaves_the_app_usable_and_can_be_cancelled() {
    let (core, mut events) = Core::spawn(FakeBackend::hanging_link).unwrap();
    until_ready(&mut events);
    let sender = core.sender();
    sender.submit_blocking(link(1)).unwrap();
    assert!(matches!(
        events.blocking_recv(),
        Some(Event::LinkUrl {
            for_request: RequestId(1),
            ..
        })
    ));

    // Other commands are answered while the phone hasn't scanned.
    sender
        .submit_blocking(Command::Ping {
            request_id: RequestId(2),
        })
        .unwrap();
    assert!(matches!(answer(&mut events), Event::Pong { .. }));

    // One link at a time.
    sender.submit_blocking(link(3)).unwrap();
    let busy = answer(&mut events);
    assert_eq!(busy.request_id(), Some(RequestId(3)));
    assert_eq!(code(&busy), ErrorCode::Busy);

    // Cancelling the wrong one finds nothing; the right one answers both.
    sender
        .submit_blocking(Command::CancelLink {
            request_id: RequestId(4),
            link: RequestId(3),
        })
        .unwrap();
    assert_eq!(code(&answer(&mut events)), ErrorCode::NotFound);
    sender
        .submit_blocking(Command::CancelLink {
            request_id: RequestId(5),
            link: RequestId(1),
        })
        .unwrap();
    let stopped = answer(&mut events);
    assert_eq!(stopped.request_id(), Some(RequestId(1)));
    assert_eq!(code(&stopped), ErrorCode::Cancelled);
    assert_eq!(
        answer(&mut events),
        Event::LinkCancelled {
            request_id: RequestId(5)
        }
    );

    // Nothing was left behind, and a new link may start.
    sender
        .submit_blocking(Command::ListAccounts {
            request_id: RequestId(6),
        })
        .unwrap();
    let Event::Accounts { accounts, .. } = answer(&mut events) else {
        panic!("expected accounts");
    };
    assert!(accounts.is_empty());
    sender.submit_blocking(link(7)).unwrap();
    assert!(matches!(
        events.blocking_recv(),
        Some(Event::LinkUrl {
            for_request: RequestId(7),
            ..
        })
    ));
    core.shutdown().unwrap();
}

#[test]
fn a_link_with_no_history_links_all_the_same() {
    let (core, mut events) = Core::spawn(FakeBackend::new).unwrap();
    until_ready(&mut events);
    core.sender().submit_blocking(link(1)).unwrap();
    assert!(matches!(answer(&mut events), Event::Linked { .. }));
    core.shutdown().unwrap();
}

#[test]
fn a_cancel_that_comes_after_the_phone_linked_keeps_the_account() {
    let (core, mut events) = Core::spawn(FakeBackend::linked_as_cancelled).unwrap();
    until_ready(&mut events);
    let sender = core.sender();
    sender.submit_blocking(link(1)).unwrap();
    assert!(matches!(
        events.blocking_recv(),
        Some(Event::LinkUrl { .. })
    ));
    sender
        .submit_blocking(Command::CancelLink {
            request_id: RequestId(2),
            link: RequestId(1),
        })
        .unwrap();
    // The link answers linked, and the cancel finds it already finished.
    let linked = answer(&mut events);
    assert!(
        matches!(
            linked,
            Event::Linked {
                request_id: RequestId(1),
                ..
            }
        ),
        "{linked:?}"
    );
    let late = answer(&mut events);
    assert_eq!(late.request_id(), Some(RequestId(2)));
    assert_eq!(code(&late), ErrorCode::NotFound);
    sender
        .submit_blocking(Command::ListAccounts {
            request_id: RequestId(3),
        })
        .unwrap();
    let Event::Accounts { accounts, .. } = answer(&mut events) else {
        panic!("expected accounts");
    };
    assert_eq!(accounts.len(), 1);
    core.shutdown().unwrap();
}

/// One keyring shared by the test and the core.
#[derive(Debug, Clone, Default)]
struct Shared(std::sync::Arc<lunfa_core::secrets::MemorySecretStore>);

impl lunfa_core::secrets::SecretStore for Shared {
    fn prompts_on_access(&self) -> bool {
        false
    }
    async fn unlock(&self) -> Result<(), lunfa_core::secrets::StoreError> {
        self.0.unlock().await
    }
    async fn get(
        &self,
        name: &lunfa_core::secrets::SecretName,
    ) -> Result<Option<zeroize::Zeroizing<Vec<u8>>>, lunfa_core::secrets::StoreError> {
        self.0.get(name).await
    }
    async fn set(
        &self,
        name: &lunfa_core::secrets::SecretName,
        secret: &[u8],
    ) -> Result<(), lunfa_core::secrets::StoreError> {
        self.0.set(name, secret).await
    }
    async fn delete(
        &self,
        name: &lunfa_core::secrets::SecretName,
    ) -> Result<(), lunfa_core::secrets::StoreError> {
        self.0.delete(name).await
    }
}

/// A link that doesn't finish takes away the app database it opened for the new
/// account, with its key and its directory: the slot must not look like an account
/// (#298, live staging test).
#[test]
fn a_link_that_does_not_finish_leaves_nothing_behind() {
    let dir = tempfile::tempdir().unwrap();
    let store = Shared::default();
    let plan = lunfa_core::startup::StartupPlan {
        server: lunfa_core::Server::Staging,
        server_dir: dir.path().to_owned(),
        store: store.clone(),
    };
    let (core, mut events) = Core::spawn_with_startup(
        lunfa_core::SendAllowList::default(),
        Some(plan),
        FakeBackend::hanging_link,
    )
    .unwrap();
    until_ready(&mut events);
    let account = lunfa_core::AccountId::try_from("fake-1").unwrap();
    let slot = dir.path().join("fake-1");
    // The legacy shared name of the same slot, as another data folder would have it.
    let legacy =
        lunfa_core::secrets::SecretName::legacy_app_db(lunfa_core::Server::Staging, &account);
    runtime_set(&store, &legacy);
    let key = || {
        lunfa_core::secrets::SecretName::app_db(
            lunfa_core::Server::Staging,
            &lunfa_core::secrets::KeyringScope::open(dir.path()).unwrap(),
            &account,
        )
    };
    let key_kept = || {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(lunfa_core::secrets::SecretStore::get(&store, &key()))
            .unwrap()
            .is_some()
    };

    // Opened before the link, so the store is encrypted from its first write.
    let sender = core.sender();
    sender.submit_blocking(link(1)).unwrap();
    assert!(matches!(
        events.blocking_recv(),
        Some(Event::LinkUrl { .. })
    ));
    assert!(slot.join(lunfa_core::db::APP_DB_FILE).exists());
    assert!(key_kept());

    sender
        .submit_blocking(Command::CancelLink {
            request_id: RequestId(2),
            link: RequestId(1),
        })
        .unwrap();
    assert_eq!(code(&answer(&mut events)), ErrorCode::Cancelled);
    assert!(matches!(answer(&mut events), Event::LinkCancelled { .. }));
    assert!(
        !slot.exists(),
        "the slot stays: {:?}",
        std::fs::read_dir(&slot).map(|d| d.count())
    );
    assert!(!key_kept());
    // Another data folder's old-style entry for the same slot is never touched.
    assert_eq!(runtime_get(&store, &legacy), Some(vec![9; 32]));

    // A slot holding anything else is not touched.
    sender.submit_blocking(link(3)).unwrap();
    assert!(matches!(
        events.blocking_recv(),
        Some(Event::LinkUrl { .. })
    ));
    std::fs::write(slot.join("presage.sqlite"), b"").unwrap();
    sender
        .submit_blocking(Command::CancelLink {
            request_id: RequestId(4),
            link: RequestId(3),
        })
        .unwrap();
    assert_eq!(code(&answer(&mut events)), ErrorCode::Cancelled);
    assert!(matches!(answer(&mut events), Event::LinkCancelled { .. }));
    assert!(slot.join(lunfa_core::db::APP_DB_FILE).exists());
    assert!(key_kept());
    core.shutdown().unwrap();
}

/// An app database that was there before the link (history kept from an earlier link
/// whose store went) is never removed when the link fails (QA, #298).
#[test]
fn a_failed_link_never_removes_an_app_database_that_was_there_before() {
    let dir = tempfile::tempdir().unwrap();
    let store = Shared::default();
    let account = lunfa_core::AccountId::try_from("fake-1").unwrap();
    let chat = lunfa_core::ChatId::try_from("chat-kept").unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let (db, _) = lunfa_core::startup::open_app_db(
            &store,
            lunfa_core::Server::Staging,
            dir.path(),
            &account,
            None,
            &tokio_util::sync::CancellationToken::new(),
            &mut |_| {},
        )
        .await
        .unwrap();
        db.save_chat(&lunfa_core::db::NewChat {
            id: chat.clone(),
            kind: lunfa_core::ChatKind::Direct,
            title: "Kept".into(),
        })
        .await
        .unwrap();
        db.close().await;
    });
    let plan = lunfa_core::startup::StartupPlan {
        server: lunfa_core::Server::Staging,
        server_dir: dir.path().to_owned(),
        store: store.clone(),
    };
    let (core, mut events) = Core::spawn_with_startup(
        lunfa_core::SendAllowList::default(),
        Some(plan),
        FakeBackend::hanging_link,
    )
    .unwrap();
    until_ready(&mut events);
    let sender = core.sender();
    sender.submit_blocking(link(1)).unwrap();
    assert!(matches!(
        events.blocking_recv(),
        Some(Event::LinkUrl { .. })
    ));
    sender
        .submit_blocking(Command::CancelLink {
            request_id: RequestId(2),
            link: RequestId(1),
        })
        .unwrap();
    assert_eq!(code(&answer(&mut events)), ErrorCode::Cancelled);
    assert!(matches!(answer(&mut events), Event::LinkCancelled { .. }));
    core.shutdown().unwrap();

    // Still there, with its key and what it held.
    runtime.block_on(async {
        let (db, _) = lunfa_core::startup::open_app_db(
            &store,
            lunfa_core::Server::Staging,
            dir.path(),
            &account,
            None,
            &tokio_util::sync::CancellationToken::new(),
            &mut |_| {},
        )
        .await
        .expect("the database and its key are kept");
        assert!(db.chat(&chat).await.unwrap().is_some());
        db.close().await;
    });
}

fn runtime_set(store: &Shared, name: &lunfa_core::secrets::SecretName) {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(lunfa_core::secrets::SecretStore::set(store, name, &[9; 32]))
        .unwrap();
}

fn runtime_get(store: &Shared, name: &lunfa_core::secrets::SecretName) -> Option<Vec<u8>> {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(lunfa_core::secrets::SecretStore::get(store, name))
        .unwrap()
        .map(|secret| secret.to_vec())
}
