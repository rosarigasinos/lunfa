//! Disappearing messages (#38) end to end: one that expired while Lunfa was closed is
//! gone as soon as the core starts, before anything reads it.

#![cfg(test)]

use std::sync::Arc;
use std::time::Duration;

use lunfa_core::db::{NewChat, NewExtras, NewMessage, RecipientId};
use lunfa_core::secrets::{MemorySecretStore, SecretName, SecretStore, StoreError};
use lunfa_core::startup::{StartupPlan, open_app_db};
use lunfa_core::{
    AccountId, AccountSummary, ChatId, ChatKind, Core, Event, FakeBackend, MessageId,
    SendAllowList, Server, StartupState,
};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

/// One keyring shared by the test and the core.
#[derive(Debug, Clone, Default)]
struct Shared(Arc<MemorySecretStore>);

impl SecretStore for Shared {
    fn prompts_on_access(&self) -> bool {
        false
    }
    async fn unlock(&self) -> Result<(), StoreError> {
        self.0.unlock().await
    }
    async fn get(&self, name: &SecretName) -> Result<Option<Zeroizing<Vec<u8>>>, StoreError> {
        self.0.get(name).await
    }
    async fn set(&self, name: &SecretName, secret: &[u8]) -> Result<(), StoreError> {
        self.0.set(name, secret).await
    }
}

fn account() -> AccountId {
    AccountId::try_from("acc-1").unwrap()
}

fn ours(sent_at_ms: u64, timer_s: u32) -> NewMessage {
    NewMessage {
        id: MessageId::try_from(format!("{sent_at_ms}:aci:me")).unwrap(),
        chat: ChatId::try_from("aci:ana").unwrap(),
        author: RecipientId::try_from("aci:me").unwrap(),
        from_me: true,
        sent_at_ms,
        received_at_ms: sent_at_ms,
        body: Some("se borra".into()),
        status: None,
        attachments: Vec::new(),
        extras: NewExtras {
            expire_timer_s: Some(timer_s),
            ..NewExtras::default()
        },
    }
}

#[test]
fn a_message_that_expired_while_closed_goes_at_startup() {
    let dir = tempfile::tempdir().unwrap();
    let store = Shared::default();
    let now = u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap();
    let expired = ours(now - 10 * 60_000, 60);
    let later = ours(now - 60_000, 86_400);
    // A previous run saved both, then Lunfa closed.
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let (db, _) = open_app_db(
                &store,
                Server::Staging,
                dir.path(),
                &account(),
                None,
                &CancellationToken::new(),
                &mut |_| {},
            )
            .await
            .unwrap();
            db.save_chat(&NewChat {
                id: ChatId::try_from("aci:ana").unwrap(),
                kind: ChatKind::Direct,
                title: "Ana".into(),
            })
            .await
            .unwrap();
            db.save_message(&expired).await.unwrap();
            db.save_message(&later).await.unwrap();
            db.close().await;
        });

    let plan = StartupPlan {
        server: Server::Staging,
        server_dir: dir.path().to_owned(),
        store: store.clone(),
    };
    let (core, mut events) = Core::spawn_with_startup(SendAllowList::default(), Some(plan), || {
        FakeBackend::with_accounts(vec![AccountSummary {
            id: account(),
            name: None,
            problem: None,
        }])
    })
    .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut removed = Vec::new();
    let mut ready = false;
    let mut row = None;
    while std::time::Instant::now() < deadline && (row.is_none() || !ready) {
        let Ok(event) = events.try_recv() else {
            std::thread::sleep(Duration::from_millis(20));
            continue;
        };
        match event {
            Event::MessageRemoved {
                account: a,
                chat,
                message,
            } => {
                assert_eq!(a, account());
                assert_eq!(chat.as_str(), "aci:ana");
                removed.push(message);
            }
            Event::ChatUpdated { chat, .. } => row = Some(chat),
            Event::StartupState {
                state: StartupState::Ready,
                ..
            } => ready = true,
            Event::StartupState {
                failure: Some(failure),
                ..
            } => panic!("{failure:?}"),
            _ => {}
        }
    }
    assert_eq!(removed, vec![expired.id], "only the expired one goes");
    let row = row.expect("the chat row is pushed again");
    assert_eq!(
        row.last_message_preview.as_deref(),
        Some("se borra"),
        "the later one shows"
    );
    core.shutdown().unwrap();
}
