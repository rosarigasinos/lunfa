//! Knowing the account's privacy settings before acting on them.
//!
//! presage's settings default to read receipts and typing indicators **on**. They are
//! set from the phone by a storage-service sync right after linking, but if that sync
//! failed (it only logs), or the account was linked by an older presage, an account
//! whose owner turned them off would send them anyway. So each account syncs from the
//! storage service once, at its first start in Lunfa, and sends no read receipt and no
//! typing message until a sync has worked. A marker file then records it; after that,
//! presage keeps the settings current on its own when the phone changes them.

use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::sync::watch;

use crate::Registered;

/// In the account's folder once the settings came from the phone.
pub(crate) const SETTINGS_SYNCED_FILE: &str = "settings-synced";

/// The first wait after a failed sync; it doubles up to [`RETRY_MAX`].
const RETRY_FIRST: Duration = Duration::from_secs(30);
/// The longest wait between two tries.
const RETRY_MAX: Duration = Duration::from_secs(10 * 60);

/// Whether `manager`'s settings are known, as a watch that turns `true` once they are.
/// Starts the sync in the background when an earlier run hasn't done it.
pub(crate) fn start(manager: &Registered, account_dir: &Path) -> watch::Receiver<bool> {
    let marker = account_dir.join(SETTINGS_SYNCED_FILE);
    let known = marker.exists();
    let (tx, rx) = watch::channel(known);
    if !known {
        tokio::task::spawn_local(sync(manager.clone(), marker, tx));
    }
    rx
}

async fn sync(manager: Registered, marker: PathBuf, known: watch::Sender<bool>) {
    let mut wait = RETRY_FIRST;
    loop {
        match Box::pin(manager.sync_from_storage_service()).await {
            Ok(()) => {
                tracing::info!("privacy settings read from the phone");
                if let Err(err) = std::fs::write(&marker, b"") {
                    // Next run syncs again: costs one request, harms nothing.
                    tracing::warn!(error = %err, "could not record the settings sync");
                }
                known.send_replace(true);
                return;
            }
            Err(err) => {
                tracing::info!(
                    error = %err,
                    retry_in_s = wait.as_secs(),
                    "could not read the privacy settings yet; no read receipts or typing until then"
                );
            }
        }
        if known.is_closed() {
            return;
        }
        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(RETRY_MAX);
    }
}
