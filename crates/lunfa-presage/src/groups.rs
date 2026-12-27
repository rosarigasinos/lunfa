//! What presage's store doesn't keep about our groups (#255): whether only admins may send.
//! Read fresh from the group server at startup and after a group changes, kept in the app
//! database, and kept as it was when the server can't be reached.
//!
//! A group's disappearing timer (#38) is copied from presage's stored group into its chat
//! row at the same times: for a group, presage's store is what sends use, so it is the
//! truth, whoever changed it.

use lunfa_core::{AccountId, Update};
use presage::libsignal_service::prelude::ServiceError;
use presage::libsignal_service::zkgroup::GroupMasterKeyBytes;
use presage::store::ContentsStore as _;
use tokio::sync::mpsc;

use crate::convert::Chat;
use crate::live::Handle;

/// Reads every stored group's state beside the receive loop: one request per group.
pub(crate) fn refresh_all(live: &Handle, account: &AccountId, updates: &mpsc::Sender<Update>) {
    let (live, account, updates) = (live.clone(), account.clone(), updates.clone());
    tokio::task::spawn_local(async move {
        let keys: Vec<GroupMasterKeyBytes> = match live.store().groups().await {
            Ok(groups) => groups.filter_map(Result::ok).map(|(key, _)| key).collect(),
            Err(error) => {
                tracing::warn!(%account, %error, "could not list the groups");
                return;
            }
        };
        for key in keys {
            refresh(&live, &account, &updates, key).await;
        }
    });
}

/// Reads one group's state beside the receive loop, after a change to it.
pub(crate) fn refresh_one(
    live: &Handle,
    account: &AccountId,
    updates: &mpsc::Sender<Update>,
    key: GroupMasterKeyBytes,
) {
    let (live, account, updates) = (live.clone(), account.clone(), updates.clone());
    tokio::task::spawn_local(async move { refresh(&live, &account, &updates, key).await });
}

/// Keeps whether only admins may send in `key`, and pushes its row when that changes
/// whether we may write there.
async fn refresh(
    live: &Handle,
    account: &AccountId,
    updates: &mpsc::Sender<Update>,
    key: GroupMasterKeyBytes,
) {
    let Some(db) = live.app_db.borrow().clone() else {
        return;
    };
    let Some(chat) = Chat::Group(key).id() else {
        return;
    };
    // Groups marked left are asked too: the server also answers 403 for a passing auth
    // failure, and a group it serves again heals here.
    let before = live.group_blocked(key).await;
    match Box::pin(live.manager.fetch_group(&key)).await {
        Ok(group) => {
            if let Err(err) = db
                .set_announcements_only(&chat, group.announcements_only)
                .await
            {
                tracing::warn!(%account, error = %err, "could not keep whether only admins send");
                return;
            }
            // Its current state, which also clears a left mark.
            if let Err(error) = live.store().clone().save_group(key, group).await {
                tracing::warn!(%account, %error, "could not save a group");
            }
        }
        // The server refuses a group we're no longer in: presage forgets it as left.
        Err(presage::Error::ServiceError(ServiceError::Unauthorized)) => {
            if let Err(error) = live.store().clone().mark_group_left(key).await {
                tracing::warn!(%account, %error, "could not mark a group as left");
            }
        }
        // Offline or the server failed: keep what we knew.
        Err(error) => {
            tracing::debug!(%account, %error, "could not read a group from the server");
            return;
        }
    }
    let timer_changed = timer_to_row(live, key).await;
    if live.group_blocked(key).await == before && !timer_changed {
        return;
    }
    match live.row(&Chat::Group(key)).await {
        Ok(Some(row)) => {
            if updates
                .send(Update::ChatUpdated {
                    account: account.clone(),
                    chat: row,
                })
                .await
                .is_err()
            {
                tracing::debug!(%account, "the core stopped before a group's row was pushed");
            }
        }
        Ok(None) => {}
        Err(err) => tracing::warn!(%account, error = %err, "could not read a group's row"),
    }
}

/// Copies the group's disappearing timer from presage's store into its chat row; `true`
/// when the row's timer changed. The row's timer version is left as it is: for a group
/// it orders nothing (the group's revisions do, in presage's store).
pub(crate) async fn timer_to_row(live: &Handle, key: GroupMasterKeyBytes) -> bool {
    let Some(db) = live.app_db.borrow().clone() else {
        return false;
    };
    copy_timer(live.store(), &db, key).await
}

/// [`timer_to_row`] from `store` into `db`.
async fn copy_timer(
    store: &presage_store_sqlite::SqliteStore,
    db: &lunfa_core::db::AppDb,
    key: GroupMasterKeyBytes,
) -> bool {
    let Some(chat) = Chat::Group(key).id() else {
        return false;
    };
    let group = match store.group(key).await {
        Ok(Some(group)) => group,
        Ok(None) => return false,
        Err(error) => {
            tracing::warn!(%error, "could not read a group's timer");
            return false;
        }
    };
    let timer = group
        .disappearing_messages_timer
        .map(|t| t.duration)
        .filter(|d| *d > 0);
    let version = match db.chat_timer(&chat).await {
        Ok(Some((_, version))) => version,
        Ok(None) => return false,
        Err(err) => {
            tracing::warn!(error = %err, "could not read a group's timer row");
            return false;
        }
    };
    db.set_chat_timer(&chat, timer, version)
        .await
        .unwrap_or_else(|err| {
            tracing::warn!(error = %err, "could not save a group's timer");
            false
        })
}

impl crate::PresageBackend {
    /// A group's members but us, by name ([`lunfa_core::Backend::group_members`]), from
    /// presage's store.
    pub(crate) async fn list_group_members(
        &self,
        account: &AccountId,
        chat: &lunfa_core::ChatId,
    ) -> Result<Vec<lunfa_core::GroupMember>, lunfa_core::BackendError> {
        use lunfa_core::BackendError;
        let live = self.linked(account).await?;
        let Some(crate::convert::Target::Group(id)) = crate::convert::parse_chat(chat) else {
            return Err(BackendError::not_allowed("only groups have members"));
        };
        let no_group = || BackendError::not_found(format!("no group {chat}"));
        let key = crate::send::group_key(live.store(), id)
            .await
            .ok_or_else(no_group)?;
        let group = live
            .store()
            .group(key)
            .await
            .map_err(|err| BackendError::new(format!("could not read presage's store: {err}")))?
            .ok_or_else(no_group)?;
        let mut members = Vec::with_capacity(group.members.len());
        for member in group.members.iter().filter(|m| m.aci != live.me) {
            let person = member.aci.into();
            let Some(recipient) = Chat::Direct(person).id() else {
                continue;
            };
            let name = crate::history::person_name(live.store(), &person)
                .await
                .unwrap_or_else(|| "Unknown".to_owned());
            members.push(lunfa_core::GroupMember { recipient, name });
        }
        members.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(members)
    }
}

#[cfg(test)]
mod tests {
    use lunfa_core::ChatKind;
    use lunfa_core::db::{APP_DB_FILE, AppDb, DbKey, NewChat};
    use presage::libsignal_service::groups_v2::Timer;
    use presage::model::groups::Group;
    use presage::store::Store as _;

    use super::*;

    fn group(timer: Option<u32>) -> Group {
        Group {
            title: "Asado".to_owned(),
            avatar: String::new(),
            disappearing_messages_timer: timer.map(|duration| Timer { duration }),
            access_control: None,
            revision: 3,
            members: Vec::new(),
            pending_members: Vec::new(),
            requesting_members: Vec::new(),
            invite_link_password: Vec::new(),
            description: None,
        }
    }

    #[tokio::test]
    async fn the_groups_timer_reaches_its_row_whoever_set_it_and_whatever_the_version() {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::PresageBackend::open_store(&dir.path().join("presage.sqlite"))
            .await
            .unwrap();
        let db = AppDb::open(&dir.path().join(APP_DB_FILE), &DbKey::from_bytes([5; 32]))
            .await
            .unwrap();
        let key = [7; 32];
        let chat = Chat::Group(key).id().unwrap();
        db.save_chat(&NewChat {
            id: chat.clone(),
            kind: ChatKind::Group,
            title: "Asado".to_owned(),
        })
        .await
        .unwrap();
        // Link & Sync gave the row a high version of its own numbering.
        db.set_chat_timer(&chat, Some(60), 9).await.unwrap();

        // We set an hour; then a member turns it off; then a day from the phone.
        for (timer, want) in [
            (Some(3600), Some(3600)),
            (None, None),
            (Some(86_400), Some(86_400)),
        ] {
            store.save_group(key, group(timer)).await.unwrap();
            assert!(
                copy_timer(&store, &db, key).await,
                "{timer:?} changes the row"
            );
            assert_eq!(db.chat_timer(&chat).await.unwrap(), Some((want, 9)));
        }
        // The same again changes nothing.
        assert!(!copy_timer(&store, &db, key).await);
        // A group presage doesn't know leaves the row alone.
        assert!(!copy_timer(&store, &db, [8; 32]).await);
        db.close().await;
        store.close().await.unwrap();
    }
}
