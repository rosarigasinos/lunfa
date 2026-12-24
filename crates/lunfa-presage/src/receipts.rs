//! Read receipts for a few people (#85). With the account's Signal read-receipt
//! setting off, the people on its list (kept in the app database,
//! [`AppDb::receipt_people`]) still get read receipts for what we read in Lunfa, and
//! their read receipts still become ticks: fair both ways, as Signal hides everyone's
//! ticks when ours are off. With the setting on, everyone gets them and the list changes
//! nothing. The phone follows Signal's setting alone.

use lunfa_core::db::AppDb;
use lunfa_core::{AccountId, BackendError, ChatId, ReadReceipts};
use presage::libsignal_service::protocol::{Aci, ServiceId};

use crate::PresageBackend;
use crate::convert::{self, Chat, Target};
use crate::live::Handle;
use crate::mirror::db_failed;

impl PresageBackend {
    /// [`lunfa_core::Backend::read_receipts`].
    pub(crate) async fn receipt_list(
        &self,
        account: &AccountId,
    ) -> Result<ReadReceipts, BackendError> {
        let live = self.linked(account).await?;
        let people = match attached_db(&live) {
            Some(db) => db.receipt_people().await.map_err(db_failed)?,
            None => Vec::new(),
        };
        Ok(ReadReceipts {
            signal: signal_setting(&live),
            people,
        })
    }

    /// [`lunfa_core::Backend::set_read_receipts`].
    pub(crate) async fn set_receipt_person(
        &self,
        account: &AccountId,
        chat: &ChatId,
        on: bool,
    ) -> Result<(), BackendError> {
        let live = self.linked(account).await?;
        match convert::parse_chat(chat) {
            Some(Target::Direct(_)) => {}
            Some(Target::NoteToSelf | Target::Group(_)) => {
                return Err(BackendError::not_allowed(
                    "the read-receipt list holds people, not groups or Note to Self",
                ));
            }
            None => return Err(BackendError::not_found(format!("no chat {chat}"))),
        }
        let db = attached_db(&live)
            .ok_or_else(|| BackendError::new("the account's database is not open yet"))?;
        if db.set_receipt_person(chat, on).await.map_err(db_failed)? {
            tracing::info!(%account, on, "changed the read-receipt list");
        }
        Ok(())
    }
}

/// The account's Signal read-receipt setting, once the phone has said it.
pub(crate) fn signal_setting(live: &Handle) -> Option<bool> {
    (*live.settings_known.borrow()).then(|| live.manager.settings().read_receipts)
}

/// The account's app database, once the core has attached it.
fn attached_db(live: &Handle) -> Option<AppDb> {
    live.app_db.borrow().clone()
}

/// Whether `person` is on the account's read-receipt list. `false` when Lunfa can't
/// tell (no database yet, or it can't be read): no receipt is the safe side.
pub(crate) async fn listed(live: &Handle, person: ServiceId) -> bool {
    let (Some(db), Some(chat)) = (attached_db(live), Chat::Direct(person).id()) else {
        return false;
    };
    match db.is_receipt_person(&chat).await {
        Ok(listed) => listed,
        Err(err) => {
            tracing::warn!(error = %err, "could not read the read-receipt list");
            false
        }
    }
}

/// Which of `senders` get read receipts for what we read ([`takers`]), reading the list
/// only when it matters.
/// Blocked people never get one, whatever the chat they wrote in (a group).
pub(crate) async fn receipt_takers(live: &Handle, senders: &[Aci]) -> Vec<Aci> {
    let setting = signal_setting(live);
    let mut open = Vec::new();
    for sender in senders {
        if !blocked(live, ServiceId::Aci(*sender)).await {
            open.push(*sender);
        }
    }
    let mut on_list = Vec::new();
    if setting == Some(false) {
        for sender in &open {
            if listed(live, ServiceId::Aci(*sender)).await {
                on_list.push(*sender);
            }
        }
    }
    takers(setting, &open, &on_list)
}

/// Whether `person` is blocked. `true` when Lunfa can't read it: no receipt is the
/// safe side. With no database yet, nothing is known blocked.
async fn blocked(live: &Handle, person: ServiceId) -> bool {
    let (Some(db), Some(chat)) = (attached_db(live), Chat::Direct(person).id()) else {
        return false;
    };
    match db.consent(&chat).await {
        Ok(consent) => consent.blocked,
        Err(err) => {
            tracing::warn!(error = %err, "could not tell whether someone is blocked");
            true
        }
    }
}

/// Which of `senders` get read receipts: none until the phone's settings are known
/// (presage's default is "on"), everyone with Signal's setting on, and otherwise those
/// `on_list`.
fn takers(setting: Option<bool>, senders: &[Aci], on_list: &[Aci]) -> Vec<Aci> {
    match setting {
        None => Vec::new(),
        Some(true) => senders.to_vec(),
        Some(false) => senders
            .iter()
            .filter(|s| on_list.contains(s))
            .copied()
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use presage::libsignal_service::prelude::Uuid;

    use super::*;

    fn aci(n: u128) -> Aci {
        Aci::from(Uuid::from_u128(n))
    }

    #[test]
    fn receipts_go_to_everyone_the_list_or_no_one() {
        let senders = [aci(1), aci(2), aci(3)];
        // Settings not heard yet: no one, list or not.
        assert!(takers(None, &senders, &[aci(1)]).is_empty());
        // Signal's setting on: everyone; the list changes nothing.
        assert_eq!(takers(Some(true), &senders, &[]), senders.to_vec());
        // Off: only those on the list.
        assert_eq!(
            takers(Some(false), &senders, &[aci(3), aci(1)]),
            vec![aci(1), aci(3)]
        );
        assert!(takers(Some(false), &senders, &[]).is_empty());
    }
}
