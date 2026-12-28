//! The account's media root backup key (#45): the 32 bytes every Signal backup of the
//! account carries, which the phone made. Linking doesn't hand it over (presage drops it
//! from the provisioning message), so Lunfa asks the phone with a Keys sync request
//! and keeps what the phone's Keys sync answers in the app database. Never logged.

use std::time::Duration;

use lunfa_core::BackendError;
use lunfa_core::db::AppDb;
use presage::libsignal_service::content::{Content, ContentBody};
use presage::libsignal_service::protocol::{Aci, ServiceId};
use presage::proto::{SyncMessage, sync_message};
use zeroize::Zeroizing;

use crate::live::Handle;

/// How often a backup waiting for the key looks for it.
const POLL: Duration = Duration::from_secs(2);

/// The media root key a Keys sync from one of our own devices carries, if any.
pub(crate) fn from_sync(content: &Content, me: Aci) -> Option<Zeroizing<[u8; 32]>> {
    if content.metadata.sender != ServiceId::Aci(me) {
        return None;
    }
    let ContentBody::SynchronizeMessage(SyncMessage {
        content: Some(sync_message::Content::Keys(keys)),
        ..
    }) = &content.body
    else {
        return None;
    };
    let key = keys.media_root_backup_key.as_deref()?;
    <[u8; 32]>::try_from(key).ok().map(Zeroizing::new)
}

/// Keeps a media root key the phone sent.
pub(crate) async fn save(live: &Handle, key: &[u8; 32]) {
    let Some(db) = live.app_db.borrow().clone() else {
        tracing::info!(
            "got the media key before the app database opened; the next backup asks again"
        );
        return;
    };
    match db.set_media_root_key(key).await {
        Ok(()) => tracing::info!("the phone sent the media key backups need"),
        Err(error) => tracing::warn!(%error, "could not keep the media key"),
    }
}

/// Asks our phone for its keys, media root key included.
pub(crate) async fn request(live: &Handle) -> Result<(), BackendError> {
    let mut manager = live.manager.clone();
    let sync = SyncMessage {
        content: Some(sync_message::Content::Request(sync_message::Request {
            r#type: Some(sync_message::request::Type::Keys.into()),
        })),
        ..SyncMessage::with_padding(&mut rand::rng())
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0);
    let _turn = live.encrypt_turn().await;
    Box::pin(manager.send_message(live.me, sync, now))
        .await
        .map(|_| ())
        .map_err(|err| BackendError::new(format!("could not ask the phone for its keys: {err}")))
}

/// The media root key once `db` has it, waiting up to `wait`.
pub(crate) async fn wait_for(db: &AppDb, wait: Duration) -> Option<Zeroizing<[u8; 32]>> {
    let until = tokio::time::Instant::now() + wait;
    loop {
        match db.media_root_key().await {
            Ok(Some(key)) => return Some(key),
            Ok(None) => {}
            Err(error) => tracing::warn!(%error, "could not read the media key"),
        }
        if tokio::time::Instant::now() >= until {
            return None;
        }
        tokio::time::sleep(POLL).await;
    }
}
