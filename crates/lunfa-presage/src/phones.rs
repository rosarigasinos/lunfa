//! Our contacts' phone numbers, to match a Telegram import's chats (#81). They come
//! from presage's store (synced from the phone) and never leave this process: no log,
//! no network.

use lunfa_core::{AccountId, BackendError, ChatId};
use presage::libsignal_service::protocol::{Aci, ServiceId};
use presage::store::ContentsStore as _;

use crate::PresageBackend;
use crate::convert::Chat;

impl PresageBackend {
    /// [`lunfa_core::Backend::contact_phones`].
    pub(crate) async fn phones(
        &self,
        account: &AccountId,
    ) -> Result<Vec<(ChatId, String)>, BackendError> {
        let live = self.linked(account).await?;
        let contacts = live.store().contacts().await.map_err(|err| {
            tracing::warn!(%account, error = %err, "could not read contacts");
            BackendError::new("could not read contacts")
        })?;
        Ok(contacts
            .filter_map(Result::ok)
            .filter_map(|contact| {
                let phone = contact.phone_number?;
                let chat = Chat::Direct(ServiceId::from(Aci::from(contact.uuid))).id()?;
                Some((chat, phone.to_string()))
            })
            .collect())
    }
}
