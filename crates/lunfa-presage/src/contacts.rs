//! Starting a chat with a contact who has none yet: the contacts list, by name, and the
//! empty one-to-one chat made for one. Nothing here touches the network, and no phone
//! number leaves presage's store.

use std::collections::HashSet;

use lunfa_core::db::NewChat;
use lunfa_core::{AccountId, BackendError, ChatId, ChatKind, ChatSummary, Contact};
use presage::libsignal_service::protocol::{Aci, ServiceId};
use presage::store::ContentsStore as _;

use crate::PresageBackend;
use crate::convert::{self, Chat, Target};
use crate::mirror::db_failed;

impl PresageBackend {
    /// [`lunfa_core::Backend::contacts`]: the phone's own contacts that have a name, not
    /// us. presage also saves as a contact anyone who writes to us, under the name they
    /// chose themselves (it could be "Mom"); those have no phone number, so only people
    /// the phone knows by number are listed. A message request or a blocked chat is
    /// never offered either: its own bar answers it.
    pub(crate) async fn contact_list(
        &self,
        account: &AccountId,
    ) -> Result<Vec<Contact>, BackendError> {
        let live = self.linked(account).await?;
        let rows = self.chat_list(account).await?;
        let closed: HashSet<ChatId> = rows
            .iter()
            .filter(|row| row.request || row.blocked)
            .map(|row| row.id.clone())
            .collect();
        let chats: HashSet<ChatId> = rows.into_iter().map(|row| row.id).collect();
        let contacts = live.store().contacts().await.map_err(|err| {
            tracing::warn!(%account, error = %err, "could not read contacts");
            BackendError::new("could not read contacts")
        })?;
        Ok(contacts
            .filter_map(Result::ok)
            .filter(|contact| Aci::from(contact.uuid) != live.me)
            // The number itself is never read: only whether the phone knows one.
            .filter(|contact| contact.phone_number.is_some())
            .filter_map(|contact| {
                let name = convert::display_name(&contact.name)?;
                let recipient = Chat::Direct(ServiceId::from(Aci::from(contact.uuid))).id()?;
                if closed.contains(&recipient) {
                    return None;
                }
                let has_chat = chats.contains(&recipient);
                Some(Contact {
                    recipient,
                    name,
                    has_chat,
                })
            })
            .collect())
    }

    /// [`lunfa_core::Backend::open_direct_chat`].
    pub(crate) async fn open_chat(
        &self,
        account: &AccountId,
        recipient: &ChatId,
    ) -> Result<ChatSummary, BackendError> {
        let live = self.linked(account).await?;
        let Some(Target::Direct(person)) = convert::parse_chat(recipient) else {
            return Err(BackendError::not_allowed(
                "only a person's one-to-one chat is opened by contact",
            ));
        };
        if person == ServiceId::from(live.me) {
            return Err(BackendError::not_allowed(
                "that's this account: use Note to Self",
            ));
        }
        let Some(title) = crate::history::person_name(live.store(), &person).await else {
            return Err(BackendError::not_found(format!("no contact {recipient}")));
        };
        let db = live
            .app_db
            .borrow()
            .clone()
            .ok_or_else(|| BackendError::new("the account's database is not open yet"))?;
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
        let new = db
            .start_chat(
                &NewChat {
                    id: recipient.clone(),
                    kind: ChatKind::Direct,
                    title,
                },
                now_ms,
            )
            .await
            .map_err(db_failed)?;
        let row = db
            .chat(recipient)
            .await
            .map_err(db_failed)?
            .ok_or_else(|| BackendError::new("the new chat could not be read back"))?;
        if new {
            tracing::info!(%account, "started a chat");
        }
        // Pushed either way: accepting may have changed the row (a request no longer).
        crate::requests::push_rows(
            &db,
            account,
            &self.updates_tx,
            std::slice::from_ref(recipient),
        )
        .await;
        Ok(row)
    }
}
