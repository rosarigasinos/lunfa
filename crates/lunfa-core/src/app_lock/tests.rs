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

/// `id`'s keyring entry in the data folder at `root`.
fn key_name(root: &Path, id: &AccountId) -> SecretName {
    let scope = crate::secrets::KeyringScope::open(root).unwrap();
    SecretName::app_db(Server::Staging, &scope, id)
}

async fn in_keyring(store: &MemorySecretStore, root: &Path, id: &AccountId) -> bool {
    store.get(&key_name(root, id)).await.unwrap().is_some()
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
        assert!(!in_keyring(&store, root.path(), &id).await, "{id}");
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
    // On again: the same passphrase changes nothing, another is refused.
    lock.enable(&pass("correct horse")).await.unwrap();
    assert!(matches!(
        lock.enable(&pass("another one")).await,
        Err(LockError::Passphrase(PassphraseError::WrongPassphrase))
    ));

    lock.disable(&pass("correct horse")).await.unwrap();
    assert!(!lock.enabled());
    for id in ids() {
        assert!(in_keyring(&store, root.path(), &id).await, "{id}");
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
        assert!(in_keyring(&store, root.path(), &id).await);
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

/// A keyring that can't delete the key of `acc-2`.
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

    async fn delete(&self, name: &SecretName) -> Result<(), crate::secrets::StoreError> {
        if name.as_str().contains("acc-2") {
            return Err(crate::secrets::StoreError::Failed("refused".to_owned()));
        }
        self.0.delete(name).await
    }
}

#[tokio::test]
async fn a_keyring_that_keeps_one_key_is_reported_and_every_account_still_opens() {
    let root = tempfile::tempdir().unwrap();
    let store = NoDelete::default();
    let three: Vec<AccountId> = ["acc-1", "acc-2", "acc-3"]
        .into_iter()
        .map(|id| AccountId::try_from(id).unwrap())
        .collect();
    for id in &three {
        let (db, _) = open(&store.0, root.path(), id, None).await.unwrap();
        db.close().await;
    }
    let lock = Accounts {
        store: &store,
        server: Server::Staging,
        server_dir: root.path(),
        ids: three.clone(),
    };
    let Err(LockError::LeftInKeyring(left)) = lock.enable(&pass("correct horse")).await else {
        panic!("expected the acc-2 copy to be reported");
    };
    let left: Vec<_> = left.iter().map(|(id, _)| id.as_str().to_owned()).collect();
    assert_eq!(left, ["acc-2"]);
    // The lock is on all the same: every account has its key file and opens with it;
    // only acc-2's keyring copy is left.
    assert!(lock.enabled());
    assert!(!in_keyring(&store.0, root.path(), &three[0]).await);
    assert!(in_keyring(&store.0, root.path(), &three[1]).await);
    assert!(!in_keyring(&store.0, root.path(), &three[2]).await);
    for id in &three {
        let (db, _) = open(&store.0, root.path(), id, Some(&pass("correct horse")))
            .await
            .unwrap();
        db.close().await;
    }
}

#[tokio::test]
async fn a_change_that_stopped_partway_is_finished_by_the_same_change() {
    let root = tempfile::tempdir().unwrap();
    let store = MemorySecretStore::new();
    two_accounts(&store, root.path()).await;
    let lock = accounts(&store, root.path());
    lock.enable(&pass("correct horse")).await.unwrap();
    // As if a change had stopped after the first account.
    let first = account_dir(root.path(), &ids()[0]);
    let key = read_wrapped_key(&first, pass("correct horse"))
        .await
        .unwrap();
    crate::passphrase::write_wrapped_key(&first, key, pass("battery staple"))
        .await
        .unwrap();

    lock.change(&pass("correct horse"), &pass("battery staple"))
        .await
        .unwrap();
    for id in ids() {
        let (db, _) = open(&store, root.path(), &id, Some(&pass("battery staple")))
            .await
            .unwrap();
        db.close().await;
    }
}

#[tokio::test]
async fn turning_it_on_again_removes_a_left_keyring_copy() {
    let root = tempfile::tempdir().unwrap();
    let store = MemorySecretStore::new();
    two_accounts(&store, root.path()).await;
    let lock = accounts(&store, root.path());
    let name = key_name(root.path(), &ids()[1]);
    let copy = store.get(&name).await.unwrap().unwrap();
    lock.enable(&pass("correct horse")).await.unwrap();
    store.set(&name, &copy).await.unwrap();
    lock.enable(&pass("correct horse")).await.unwrap();
    assert!(!in_keyring(&store, root.path(), &ids()[1]).await);
}

#[tokio::test]
async fn a_key_file_left_by_an_earlier_try_never_replaces_a_key_file() {
    let root = tempfile::tempdir().unwrap();
    let store = MemorySecretStore::new();
    two_accounts(&store, root.path()).await;
    let lock = accounts(&store, root.path());
    lock.enable(&pass("correct horse")).await.unwrap();
    // As if a change to another passphrase had stopped after wrapping the second
    // account aside, before renaming it.
    let second = account_dir(root.path(), &ids()[1]);
    let key = read_wrapped_key(&second, pass("correct horse"))
        .await
        .unwrap();
    write_key_file(&lock.file(&ids()[1], NEXT), key, pass("battery staple"))
        .await
        .unwrap();

    // Turning it on again with the passphrase in use changes no key file.
    lock.enable(&pass("correct horse")).await.unwrap();
    for id in ids() {
        let (db, _) = open(&store, root.path(), &id, Some(&pass("correct horse")))
            .await
            .unwrap();
        db.close().await;
    }
    // Nor does a change that skips that account: the leftover stays aside.
    lock.change(&pass("correct horse"), &pass("tr0ub4dor&3"))
        .await
        .unwrap();
    for id in ids() {
        let (db, _) = open(&store, root.path(), &id, Some(&pass("tr0ub4dor&3")))
            .await
            .unwrap();
        db.close().await;
    }
}

/// Two data folders with the same accounts, one keyring (a test folder beside the real
/// one, #298): turning the lock on or off in one never removes or replaces the other's
/// keys, nor an old-style entry another folder may use.
#[tokio::test]
async fn the_lock_in_one_data_folder_never_touches_another_folders_keys() {
    let real = tempfile::tempdir().unwrap();
    let test = tempfile::tempdir().unwrap();
    let store = MemorySecretStore::new();
    two_accounts(&store, real.path()).await;
    two_accounts(&store, test.path()).await;
    let legacy = SecretName::legacy_app_db(Server::Staging, &ids()[0]);
    store.set(&legacy, &[9; 32]).await.unwrap();
    let mut before = Vec::new();
    for id in ids() {
        before.push(
            store
                .get(&key_name(real.path(), &id))
                .await
                .unwrap()
                .unwrap(),
        );
    }

    let lock = accounts(&store, test.path());
    lock.enable(&pass("correct horse")).await.unwrap();
    for id in ids() {
        assert!(!in_keyring(&store, test.path(), &id).await, "{id}");
    }
    lock.disable(&pass("correct horse")).await.unwrap();
    for id in ids() {
        assert!(in_keyring(&store, test.path(), &id).await, "{id}");
    }

    for (id, key) in ids().iter().zip(&before) {
        let now = store
            .get(&key_name(real.path(), id))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(now.as_slice(), key.as_slice(), "{id}");
        let (db, _) = open(&store, real.path(), id, None).await.unwrap();
        db.close().await;
    }
    assert_eq!(
        store.get(&legacy).await.unwrap().unwrap().as_slice(),
        [9; 32]
    );
}
