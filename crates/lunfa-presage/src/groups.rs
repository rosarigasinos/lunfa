//! What presage's store doesn't keep about our groups (#255): whether only admins may send.
//! Read fresh from the group server at startup and after a group changes, kept in the app
//! database, and kept as it was when the server can't be reached.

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
    if live.group_blocked(key).await == before {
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
