//! Safety numbers on presage: Lunfa's own check on top of presage's identity store.
//!
//! presage trusts every new identity key (`OnNewIdentity::Trust`) and saves it as it
//! decrypts or sends. Lunfa keeps its own record of each contact's key in the app
//! database ([`lunfa_core::safety`], Signal Desktop's rules) and compares the two:
//! after each message received, before each send and after it. A change puts a notice
//! in the person's chat and in the groups we share with them; a send to someone
//! verified whose key changed, or to anyone within seconds of a change, is refused
//! before it leaves.
//!
//! The gap (no fork patch yet): a key that changes *during* a send (the server answers
//! 409/410 and libsignal-service fetches the new key and encrypts at once) is seen only
//! after the message went. The check after the send then adds the notice, and the next
//! send is held.
//!
//! Nothing here logs a key, a service id or a phone number.

use base64::Engine as _;
use lunfa_core::db::AppDb;
use lunfa_core::safety::{self, HeldPerson, IdentityRecord, Observed};
use lunfa_core::{
    AccountId, BackendError, ChatId, Message, MessageExtras, MessageKind, SafetyNumber, Update,
};
use presage::libsignal_service::content::{Content, ContentBody};
use presage::libsignal_service::protocol::{
    Aci, DeviceId, Fingerprint, IdentityKey, IdentityKeyStore, ProtocolAddress, ServiceId,
};
use presage::proto::SyncMessage;
use presage::proto::sync_message;
use presage::proto::verified::State;
use presage::store::{ContentsStore as _, Store as _};

use presage_store_sqlite::SqliteStore;
use tokio::sync::mpsc;

use crate::PresageBackend;
use crate::convert::{self, Chat, Target};
use crate::live::Handle;
use crate::mirror::db_failed;

/// Signal's safety number: version 2 (ACIs), 5200 iterations (Signal Desktop's
/// `ts/util/safetyNumber.ts`).
const FINGERPRINT_VERSION: u32 = 2;
const FINGERPRINT_ITERATIONS: u32 = 5200;

/// presage's identity key for `person` in `store`, as it last saved it.
async fn stored_key(store: &SqliteStore, person: Aci) -> Option<IdentityKey> {
    let address = ProtocolAddress::new(
        ServiceId::from(person).service_id_string(),
        DeviceId::new(1).ok()?,
    );
    match store.aci_protocol_store().get_identity(&address).await {
        Ok(key) => key,
        Err(error) => {
            tracing::warn!(%error, "could not read a contact's identity key");
            None
        }
    }
}

/// What the checks need from one account: presage's store, the app database, and
/// where updates go.
pub(crate) struct Trust<'a> {
    pub(crate) account: &'a AccountId,
    pub(crate) store: &'a SqliteStore,
    pub(crate) db: AppDb,
    pub(crate) me: Aci,
    pub(crate) updates: &'a mpsc::Sender<Update>,
}

impl Trust<'_> {
    /// Compares presage's key for `person` with the app database's record and keeps
    /// it; on a change, the notices go in (at `at_ms`, a time in the timeline). `None`
    /// when there is nothing to compare: ourselves, or no key yet.
    pub(crate) async fn observe(
        &self,
        person: Aci,
        at_ms: u64,
        phone_verified: Option<bool>,
    ) -> Option<IdentityRecord> {
        if person == self.me {
            return None;
        }
        let account = self.account;
        let key = stored_key(self.store, person).await?;
        let chat = Chat::Direct(person.into()).id()?;
        let now = crate::now_ms().ok()?;
        let (record, seen) = match self
            .db
            .observe_identity(&chat, &key.serialize(), now, phone_verified)
            .await
        {
            Ok(seen) => seen,
            Err(error) => {
                tracing::warn!(%account, %error, "could not keep a contact's identity key");
                return None;
            }
        };
        if seen == Observed::Changed {
            tracing::info!(%account, "a contact's safety number changed");
            self.change_notices(person, at_ms).await;
        }
        Some(record)
    }

    /// "Your safety number with Ana changed" in `person`'s chat and every group we
    /// share with them that the app database has, pushed to the core.
    async fn change_notices(&self, person: Aci, at_ms: u64) {
        let account = self.account;
        let who = ServiceId::from(person);
        let name = crate::history::person_name(self.store, &who)
            .await
            .unwrap_or_else(|| "Unknown".to_owned());
        let mut chats = vec![Chat::Direct(who)];
        match self.store.groups().await {
            Ok(groups) => chats.extend(
                groups
                    .filter_map(Result::ok)
                    .filter(|(_, group)| group.members.iter().any(|m| m.aci == person))
                    .map(|(key, _)| Chat::Group(key)),
            ),
            Err(error) => tracing::warn!(%account, %error, "could not read the groups"),
        }
        // Ids are unique across chats and carry the author: one millisecond apart.
        let mut at = at_ms;
        for chat in chats {
            let (Some(chat_id), Some(id)) = (chat.id(), convert::message_id(at, &who)) else {
                continue;
            };
            at = at.saturating_sub(1);
            let message = notice(id, chat_id, &name, at_ms);
            match crate::mirror::message(&self.db, self.store, self.me, &message).await {
                Ok(true) => {
                    let _ = self
                        .updates
                        .send(Update::MessageAdded {
                            account: account.clone(),
                            message,
                        })
                        .await;
                }
                // A group the app database doesn't have yet: no notice there.
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(%account, %error, "could not save a safety number notice");
                }
            }
        }
    }

    /// Which of `people` have a safety number that holds sends now
    /// ([`IdentityRecord::sending`]), by name and direct chat.
    pub(crate) async fn held(&self, people: impl IntoIterator<Item = Aci>) -> Vec<HeldPerson> {
        let Ok(now) = crate::now_ms() else {
            return Vec::new();
        };
        let mut held = Vec::new();
        for person in people {
            if let Some(record) = self.observe(person, now, None).await
                && record.sending(now).is_err()
                && let Some(chat) = Chat::Direct(person.into()).id()
            {
                let name = crate::history::person_name(self.store, &person.into())
                    .await
                    .unwrap_or_else(|| "Unknown".to_owned());
                held.push(HeldPerson { name, chat });
            }
        }
        held
    }

    /// Refuses a send to `people` while the safety number with any of them is held
    /// ([`Trust::held`]), naming them.
    pub(crate) async fn check(
        &self,
        people: impl IntoIterator<Item = Aci>,
    ) -> Result<(), BackendError> {
        let account = self.account;
        let held: Vec<String> = self
            .held(people)
            .await
            .into_iter()
            .map(|p| p.name)
            .collect();
        if held.is_empty() {
            return Ok(());
        }
        tracing::info!(%account, people = held.len(), "held a send: a safety number changed");
        Err(BackendError::untrusted_identity(safety::held_text(&held)))
    }

    /// After a send to `people`: keys presage learned on the way are recorded, and a
    /// change seen only now gets its notice (the gap in this module's docs).
    pub(crate) async fn recheck(&self, people: impl IntoIterator<Item = Aci>) {
        let Ok(now) = crate::now_ms() else { return };
        for person in people {
            self.observe(person, now, None).await;
        }
    }
}

impl Handle {
    /// The checks for this account, once its app database is attached.
    pub(crate) fn trust<'a>(&'a self, account: &'a AccountId) -> Option<Trust<'a>> {
        Some(Trust {
            account,
            store: self.store(),
            db: self.app_db.borrow().clone()?,
            me: self.me,
            updates: &self.updates,
        })
    }

    /// [`Trust::observe`]; `None` too before the app database is attached.
    pub(crate) async fn observe_identity(
        &self,
        account: &AccountId,
        person: Aci,
        at_ms: u64,
        phone_verified: Option<bool>,
    ) -> Option<IdentityRecord> {
        self.trust(account)?
            .observe(person, at_ms, phone_verified)
            .await
    }

    /// [`Trust::check`]. With no app database yet there is no record to hold a send.
    pub(crate) async fn check_trust(
        &self,
        account: &AccountId,
        people: impl IntoIterator<Item = Aci>,
    ) -> Result<(), BackendError> {
        match self.trust(account) {
            Some(trust) => trust.check(people).await,
            None => Ok(()),
        }
    }

    /// [`Trust::recheck`].
    pub(crate) async fn recheck_trust(
        &self,
        account: &AccountId,
        people: impl IntoIterator<Item = Aci>,
    ) {
        if let Some(trust) = self.trust(account) {
            trust.recheck(people).await;
        }
    }
}

/// The notice row.
fn notice(id: lunfa_core::MessageId, chat: ChatId, name: &str, at_ms: u64) -> Message {
    Message {
        id,
        chat,
        from_me: false,
        sender_name: Some(name.to_owned()),
        text: safety::change_text(name),
        sent_at_ms: at_ms,
        status: None,
        attachments: Vec::new(),
        extras: MessageExtras {
            kind: MessageKind::SafetyNumberChange,
            ..MessageExtras::default()
        },
    }
}

/// After a message received: its sender's key, compared (a changed key's notice goes
/// just before the message), or the phone's word that we verified someone.
pub(crate) async fn received(live: &Handle, account: &AccountId, content: &Content) {
    let Some(at) = convert::store_time(content) else {
        return;
    };
    if let Some((person, verified)) = phone_verified(content, live.me) {
        // Only for the key we have: a word about another key is old news.
        let ours = stored_key(live.store(), person)
            .await
            .map(|k| k.serialize().to_vec());
        if ours.as_deref() == verified.identity_key.as_deref() {
            let word = match verified.state() {
                State::Verified => Some(true),
                State::Default => Some(false),
                State::Unverified => None,
            };
            live.observe_identity(account, person, at, word).await;
        }
        return;
    }
    if let ServiceId::Aci(sender) = content.metadata.sender {
        live.observe_identity(account, sender, at.saturating_sub(1), None)
            .await;
    }
}

/// A Verified sync from one of our devices: whom, and what it says.
fn phone_verified(content: &Content, me: Aci) -> Option<(Aci, presage::proto::Verified)> {
    if content.metadata.sender != ServiceId::Aci(me) {
        return None;
    }
    let ContentBody::SynchronizeMessage(SyncMessage {
        content: Some(sync_message::Content::Verified(verified)),
        ..
    }) = &content.body
    else {
        return None;
    };
    Some((verified.parse_destination_aci()?, verified.clone()))
}

impl PresageBackend {
    /// [`lunfa_core::Backend::safety_number`].
    pub(crate) async fn safety_number_of(
        &self,
        account: &AccountId,
        chat: &ChatId,
    ) -> Result<SafetyNumber, BackendError> {
        let live = self.linked(account).await?;
        let person = person_of(chat)?;
        let theirs = stored_key(live.store(), person).await.ok_or_else(|| {
            BackendError::not_found("no safety number yet: nothing was sent or received")
        })?;
        let record = live
            .observe_identity(account, person, crate::now_ms()?, None)
            .await;
        let ours = live
            .store()
            .aci_protocol_store()
            .get_identity_key_pair()
            .await
            .map_err(|err| BackendError::new(format!("could not read our identity key: {err}")))?;
        let (digits, scannable) = number(live.me, ours.identity_key(), person, &theirs)?;
        Ok(SafetyNumber {
            digits,
            scannable,
            verified: record.as_ref().map(|r| r.verified).unwrap_or_default(),
            changed: record.is_some_and(|r| r.changed_at_ms.is_some()),
        })
    }

    /// [`lunfa_core::Backend::accept_safety_number`]. Local: allowed while offline.
    pub(crate) async fn accept_safety_number_of(
        &self,
        account: &AccountId,
        chat: &ChatId,
    ) -> Result<(), BackendError> {
        let live = self.linked(account).await?;
        let person = person_of(chat)?;
        // Take in a change presage saved since, so it is the one accepted.
        live.observe_identity(account, person, crate::now_ms()?, None)
            .await;
        let db = live
            .app_db
            .borrow()
            .clone()
            .ok_or_else(|| BackendError::new("the account's database is not open yet"))?;
        let chat = Chat::Direct(person.into())
            .id()
            .ok_or_else(|| BackendError::new("could not build a chat id (a bug)"))?;
        match db.accept_identity(&chat).await.map_err(db_failed)? {
            Some(_) => {
                tracing::info!(%account, "accepted a safety number change");
                Ok(())
            }
            None => Err(BackendError::not_found(
                "no safety number yet: nothing was sent or received",
            )),
        }
    }
}

impl PresageBackend {
    /// [`lunfa_core::Backend::held_people`].
    pub(crate) async fn held_people_of(
        &self,
        account: &AccountId,
        chat: &ChatId,
    ) -> Result<Vec<HeldPerson>, BackendError> {
        let live = self.linked(account).await?;
        let people: Vec<Aci> = match convert::parse_chat(chat) {
            Some(Target::Direct(ServiceId::Aci(person))) => vec![person],
            Some(Target::Direct(_) | Target::NoteToSelf) => Vec::new(),
            Some(Target::Group(id)) => {
                let key = crate::send::group_key(live.store(), id)
                    .await
                    .ok_or_else(|| BackendError::not_found(format!("no chat {chat}")))?;
                match live.store().group(key).await {
                    Ok(Some(group)) => group.members.iter().map(|m| m.aci).collect(),
                    Ok(None) => Vec::new(),
                    Err(err) => {
                        return Err(BackendError::new(format!(
                            "could not read the group: {err}"
                        )));
                    }
                }
            }
            None => return Err(BackendError::not_found(format!("no chat {chat}"))),
        };
        Ok(match live.trust(account) {
            Some(trust) => trust.held(people).await,
            None => Vec::new(),
        })
    }
}

/// The safety number between `me` and `person` with these keys: its 60 digits and the
/// QR code's bytes (base64). Both sides work out the same digits.
pub(crate) fn number(
    me: Aci,
    ours: &IdentityKey,
    person: Aci,
    theirs: &IdentityKey,
) -> Result<(String, String), BackendError> {
    let fingerprint = Fingerprint::new(
        FINGERPRINT_VERSION,
        FINGERPRINT_ITERATIONS,
        &me.service_id_binary(),
        ours,
        &person.service_id_binary(),
        theirs,
    )
    .map_err(|err| BackendError::new(format!("could not work out the safety number: {err}")))?;
    let digits = fingerprint
        .display_string()
        .map_err(|err| BackendError::new(format!("could not show the safety number: {err}")))?;
    let scannable = fingerprint
        .scannable
        .serialize()
        .map_err(|err| BackendError::new(format!("could not encode the safety number: {err}")))?;
    Ok((
        digits,
        base64::engine::general_purpose::STANDARD.encode(scannable),
    ))
}

/// The person of a direct chat, or why there is none.
fn person_of(chat: &ChatId) -> Result<Aci, BackendError> {
    match convert::parse_chat(chat) {
        Some(Target::Direct(ServiceId::Aci(person))) => Ok(person),
        Some(Target::Direct(_)) => Err(BackendError::not_found(
            "no safety number yet: this contact has no account id",
        )),
        Some(Target::NoteToSelf | Target::Group(_)) => Err(BackendError::not_allowed(
            "safety numbers are with people, not groups or Note to Self",
        )),
        None => Err(BackendError::not_found(format!("no chat {chat}"))),
    }
}
