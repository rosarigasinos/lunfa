use tokio_util::sync::CancellationToken;

use super::*;
use crate::db::APP_DB_FILE;
use crate::secrets::MemorySecretStore;
use crate::startup::{OpenError, open_app_db};

fn pass(text: &str) -> Passphrase {
    Passphrase::new(text.to_owned())
}

fn ids() -> Vec<AccountId> {
    vec![
        AccountId::try_from("acc-1").unwrap(),
        AccountId::try_from("acc-2").unwrap(),
    ]
}

/// Two accounts whose databases were made with keys in `store`.
async fn two_accounts(store: &MemorySecretStore, dir: &Path) {
    for id in ids() {
        let (db, _) = open(store, dir, &id, None).await.unwrap();
        db.close().await;
    }
}

async fn open(
    store: &MemorySecretStore,
    dir: &Path,
    id: &AccountId,
    passphrase: Option<&Passphrase>,
) -> Result<(crate::db::AppDb, crate::db::DbKey), OpenError> {
    open_app_db(
        store,
        Server::Staging,
        dir,
        id,
        passphrase,
        &CancellationToken::new(),
        &mut |_| {},
    )
    .await
}

fn accounts<'a>(store: &'a MemorySecretStore, dir: &'a Path) -> Accounts<'a, MemorySecretStore> {
    Accounts {
        store,
        server: Server::Staging,
        server_dir: dir,
        ids: ids(),
    }
}

async fn in_keyring(store: &MemorySecretStore, id: &AccountId) -> bool {
    store
        .get(&SecretName::app_db(Server::Staging, id))
        .await
        .unwrap()
        .is_some()
}

#[tokio::test]
async fn turning_it_on_moves_every_key_out_of_the_keyring_and_off_puts_them_back() {
    let root = tempfile::tempdir().unwrap();
    let store = MemorySecretStore::new();
    two_accounts(&store, root.path()).await;
    let lock = accounts(&store, root.path());
    assert!(!lock.enabled());

    lock.enable(&pass("correct horse")).await.unwrap();
    assert!(lock.enabled());
    for id in ids() {
        assert!(!in_keyring(&store, &id).await, "{id}");
        assert!(!lock.file(&id, NEXT).exists());
        // The next start needs the passphrase, and it opens the same database.
        assert!(matches!(
            open(&store, root.path(), &id, None).await,
            Err(OpenError::NeedsPassphrase)
        ));
        let (db, _) = open(&store, root.path(), &id, Some(&pass("correct horse")))
            .await
            .unwrap();
        db.close().await;
    }
    lock.check(&pass("correct horse")).await.unwrap();
    assert!(matches!(
        lock.check(&pass("wrong horse")).await,
        Err(LockError::Passphrase(PassphraseError::WrongPassphrase))
    ));
    assert!(matches!(
        lock.enable(&pass("another one")).await,
        Err(LockError::NotAllowed(_))
    ));

    lock.disable(&pass("correct horse")).await.unwrap();
    assert!(!lock.enabled());
    for id in ids() {
        assert!(in_keyring(&store, &id).await, "{id}");
        assert!(!lock.file(&id, WRAPPED_KEY_FILE).exists());
        let (db, _) = open(&store, root.path(), &id, None).await.unwrap();
        db.close().await;
    }
}

#[tokio::test]
async fn a_short_passphrase_changes_nothing() {
    let root = tempfile::tempdir().unwrap();
    let store = MemorySecretStore::new();
    two_accounts(&store, root.path()).await;
    let lock = accounts(&store, root.path());
    assert!(matches!(
        lock.enable(&pass("short")).await,
        Err(LockError::Passphrase(PassphraseError::BadPassphrase))
    ));
    assert!(!lock.enabled());
    for id in ids() {
        assert!(in_keyring(&store, &id).await);
        assert!(!lock.file(&id, NEXT).exists());
    }
}

#[tokio::test]
async fn changing_needs_the_old_passphrase_and_rewraps_every_key() {
    let root = tempfile::tempdir().unwrap();
    let store = MemorySecretStore::new();
    two_accounts(&store, root.path()).await;
    let lock = accounts(&store, root.path());
    lock.enable(&pass("correct horse")).await.unwrap();

    assert!(matches!(
        lock.change(&pass("wrong horse"), &pass("battery staple"))
            .await,
        Err(LockError::Passphrase(PassphraseError::WrongPassphrase))
    ));
    lock.check(&pass("correct horse")).await.unwrap();

    lock.change(&pass("correct horse"), &pass("battery staple"))
        .await
        .unwrap();
    for id in ids() {
        assert!(!lock.file(&id, NEXT).exists());
        let (db, _) = open(&store, root.path(), &id, Some(&pass("battery staple")))
            .await
            .unwrap();
        db.close().await;
        assert!(root.path().join(id.as_str()).join(APP_DB_FILE).exists());
    }
    assert!(matches!(
        lock.disable(&pass("correct horse")).await,
        Err(LockError::Passphrase(PassphraseError::WrongPassphrase))
    ));
}

/// A keyring that can't delete: turning the lock on says the key is still there.
#[derive(Debug, Default)]
struct NoDelete(MemorySecretStore);

impl SecretStore for NoDelete {
    fn prompts_on_access(&self) -> bool {
        false
    }

    async fn unlock(&self) -> Result<(), crate::secrets::StoreError> {
        Ok(())
    }

    async fn get(
        &self,
        name: &SecretName,
    ) -> Result<Option<zeroize::Zeroizing<Vec<u8>>>, crate::secrets::StoreError> {
        self.0.get(name).await
    }

    async fn set(
        &self,
        name: &SecretName,
        secret: &[u8],
    ) -> Result<(), crate::secrets::StoreError> {
        self.0.set(name, secret).await
    }
}

#[tokio::test]
async fn a_keyring_that_keeps_the_key_is_reported() {
    let root = tempfile::tempdir().unwrap();
    let store = NoDelete::default();
    two_accounts(&store.0, root.path()).await;
    let lock = Accounts {
        store: &store,
        server: Server::Staging,
        server_dir: root.path(),
        ids: ids(),
    };
    assert!(matches!(
        lock.enable(&pass("correct horse")).await,
        Err(LockError::LeftInKeyring(..))
    ));
    // The lock is on all the same: the key files are in place.
    assert!(lock.enabled());
}
