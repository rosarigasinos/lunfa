//! Mutes set on the phone after linking (#70): Signal keeps them in the Storage
//! Service (`ContactRecord.mutedUntilTimestamp`, `GroupV2Record.mutedUntilTimestamp`),
//! not in messages. presage reads those records but keeps no mute, so Lunfa reads them
//! itself, with presage's own push service credentials and master key:
//!
//! - once per connection, when the queued messages are drained (changes made while
//!   Lunfa was closed);
//! - whenever our phone says the Storage Service changed (`FetchLatest` with type
//!   `STORAGE_MANIFEST`), as presage itself does.
//!
//! A changed mute goes into the app database and the chat's row is pushed again. The
//! same records say who we accepted or blocked (#208, see `requests.rs`).
//! Lunfa never writes the Storage Service: muting from Lunfa is #54.
//!
//! Logs carry counts only.

use lunfa_core::chat::MUTED_FOREVER_MS;
use lunfa_core::db::{AppDb, Consent};
use lunfa_core::{AccountId, ChatId, Update};
use presage::libsignal_service::StorageService;
use presage::libsignal_service::content::{Content, ContentBody};
use presage::libsignal_service::prelude::{StorageServiceKey, Uuid};
use presage::libsignal_service::proto::{StorageRecord, manifest_record, storage_record};
use presage::libsignal_service::protocol::{Aci, ServiceId};
use presage::proto::SyncMessage;
use presage::proto::sync_message::{self, fetch_latest};
use presage::store::StateStore as _;
use tokio::sync::mpsc;

use crate::Handle;
use crate::convert::Chat;

/// Records read per Storage Service request, as presage reads them.
const READ_CHUNK: usize = 100;

/// Whether `content` is our phone saying the Storage Service changed.
pub(crate) fn storage_changed(content: &Content, me: Aci) -> bool {
    if content.metadata.sender != ServiceId::from(me) {
        return false;
    }
    let ContentBody::SynchronizeMessage(SyncMessage {
        content: Some(sync_message::Content::FetchLatest(latest)),
        ..
    }) = &content.body
    else {
        return false;
    };
    latest.r#type() == fetch_latest::Type::StorageManifest
}

/// Each chat's mute as the records say: until when, or `None` for not muted. Signal's
/// "always" is `i64::MAX`, Lunfa's [`MUTED_FOREVER_MS`]; anything past it is "always"
/// too. Records Lunfa can't place (no ACI, a bad master key) are left out.
pub(crate) fn mutes(records: Vec<StorageRecord>) -> Vec<(Chat, Option<u64>)> {
    records
        .into_iter()
        .filter_map(|record| {
            let (chat, until) = match record.record? {
                storage_record::Record::Contact(contact) => {
                    let aci = Uuid::from_slice(&contact.aci_binary)
                        .ok()
                        .or_else(|| Uuid::parse_str(&contact.aci).ok())?;
                    (
                        Chat::Direct(Aci::from(aci).into()),
                        contact.muted_until_timestamp,
                    )
                }
                storage_record::Record::GroupV2(group) => (
                    Chat::Group(group.master_key.as_slice().try_into().ok()?),
                    group.muted_until_timestamp,
                ),
                _ => return None,
            };
            Some((chat, (until > 0).then(|| until.min(MUTED_FOREVER_MS))))
        })
        .collect()
}

/// Who each contact record says we accepted (`whitelisted`, Signal's profile sharing,
/// or a name from the phone's address book) or blocked (#208). Records that say neither are left out, as are ones with no ACI.
pub(crate) fn consents(records: &[StorageRecord]) -> Vec<(ChatId, Consent)> {
    records
        .iter()
        .filter_map(|record| {
            let Some(storage_record::Record::Contact(contact)) = &record.record else {
                return None;
            };
            // Someone in the phone's address book counts as accepted, as on Android.
            let in_contacts = [
                &contact.system_given_name,
                &contact.system_family_name,
                &contact.system_nickname,
            ]
            .iter()
            .any(|name| !name.trim().is_empty());
            let consent = Consent {
                accepted: contact.whitelisted || in_contacts,
                blocked: contact.blocked,
            };
            if consent == Consent::default() {
                return None;
            }
            let aci = Uuid::from_slice(&contact.aci_binary)
                .ok()
                .or_else(|| Uuid::parse_str(&contact.aci).ok())?;
            Some((Chat::Direct(Aci::from(aci).into()).id()?, consent))
        })
        .collect()
}

/// What [`read`] finds: each chat's mute, and who was accepted or blocked.
type Found = (Vec<(Chat, Option<u64>)>, Vec<(ChatId, Consent)>);

/// Reads every contact's and group's mute, and who was accepted or blocked, from the
/// Storage Service.
async fn read(live: &Handle) -> Result<Found, String> {
    let master_key = live
        .manager
        .store()
        .fetch_master_key()
        .await
        .map_err(|err| format!("could not read the master key: {err}"))?
        .ok_or("this device has no master key yet")?;
    let (push, _) = crate::transfer::connect(&live.manager).map_err(|err| err.to_string())?;
    let storage = StorageService::new(push, StorageServiceKey::from_master_key(&master_key))
        .await
        .map_err(|err| format!("could not open the Storage Service: {err}"))?;
    let manifest = storage
        .manifest()
        .await
        .map_err(|err| format!("could not read the Storage Service manifest: {err}"))?;
    use manifest_record::identifier::Type;
    let ids: Vec<Vec<u8>> = manifest
        .identifiers
        .iter()
        .filter(|id| matches!(id.r#type(), Type::Contact | Type::Groupv2))
        .map(|id| id.raw.clone())
        .collect();
    let mut found = Vec::new();
    let mut consents = Vec::new();
    for chunk in ids.chunks(READ_CHUNK) {
        let records = storage
            .read_items(chunk.to_vec(), Some(&manifest.record_ikm))
            .await
            .map_err(|err| format!("could not read Storage Service records: {err}"))?;
        consents.extend(self::consents(&records));
        found.extend(mutes(records));
    }
    Ok((found, consents))
}

/// Saves the mutes that changed and pushes those chats' rows again. Returns how many
/// changed; stops early, with what changed so far, once nobody listens.
pub(crate) async fn apply(
    db: &AppDb,
    account: &AccountId,
    updates: &mpsc::Sender<Update>,
    found: Vec<(Chat, Option<u64>)>,
) -> usize {
    let mut changed = 0;
    for (chat, until) in found {
        let Some(id): Option<ChatId> = chat.id() else {
            continue;
        };
        match db.set_muted(&id, until).await {
            Ok(true) => changed += 1,
            Ok(false) => continue,
            Err(err) => {
                tracing::warn!(error = %err, "could not save a chat's mute");
                continue;
            }
        }
        match db.chat(&id).await {
            Ok(Some(chat)) => {
                let update = Update::ChatUpdated {
                    account: account.clone(),
                    chat,
                };
                if updates.send(update).await.is_err() {
                    break;
                }
            }
            Ok(None) => {}
            Err(err) => tracing::warn!(error = %err, "could not read a chat back"),
        }
    }
    changed
}

/// Reads the mutes and applies them. Best effort: a failure is logged, and the next
/// connection or storage change tries again.
pub(crate) async fn sync(live: Handle, account: AccountId, updates: mpsc::Sender<Update>) {
    let Some(db) = live.app_db.borrow().clone() else {
        return;
    };
    match read(&live).await {
        Ok((found, consents)) => {
            let read = found.len();
            let changed = apply(&db, &account, &updates, found).await;
            tracing::info!(%account, read, changed, "read chat mutes from the Storage Service");
            let mut raised = Vec::new();
            for (chat, consent) in consents {
                match crate::requests::raise(&db, &chat, consent).await {
                    Ok(true) => raised.push(chat),
                    Ok(false) => {}
                    Err(err) => {
                        tracing::warn!(error = %err, "could not save who was accepted or blocked")
                    }
                }
            }
            tracing::info!(%account, changed = raised.len(), "read accepted and blocked people from the Storage Service");
            crate::requests::push_rows(&db, &account, &updates, &raised).await;
        }
        Err(err) => tracing::warn!(%account, error = %err, "could not read chat mutes"),
    }
}

#[cfg(test)]
mod tests;
