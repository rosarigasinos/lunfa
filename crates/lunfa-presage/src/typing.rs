//! Typing indicators (#37), both ways.
//!
//! Out: [`lunfa_core::Backend::set_typing`] sends Signal's "started" at most every
//! [`TYPING_REFRESH_MS`] per chat, and "stopped" once, only if "started" went out. A
//! send ends it without a "stopped": receivers end the indicator on a message. In a
//! group it goes to the members, with the group's identifier (#255), only where we may
//! write and only in groups of up to [`TYPING_GROUP_MAX_MEMBERS`].
//!
//! In: the receive loop keeps who is typing where ([`Typists`]) and pushes
//! [`Update::Typing`]: `true` once when someone starts, `false` when they stop, send a
//! message, go quiet for [`TYPING_TIMEOUT_MS`], or the connection drops. So the UI never
//! needs a timer of its own.
//!
//! Both follow the account's Signal setting: with typing indicators off, nothing goes out
//! and nothing is shown, as in Signal.
//!
//! Known gap: presage sends every message as storable (`online_only` is false), so a
//! "started" to someone offline reaches them later. Signal's apps send typing online
//! only. Fixing it needs a presage patch (`SPEC.md`, D2).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use lunfa_core::{
    AccountId, BackendError, BackendErrorKind, ChatId, TYPING_REFRESH_MS, TYPING_TIMEOUT_MS, Update,
};
use presage::libsignal_service::protocol::ServiceId;
use presage::libsignal_service::zkgroup::GroupMasterKeyBytes;
use presage::proto::{TypingMessage, typing_message};
use presage::store::ContentsStore as _;
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::convert::{self, Chat, Target};
use crate::{PresageBackend, now_ms};

/// The most members a group may have for our typing to go to it. Each indicator is one
/// send per member, stored for those offline and pushed as urgent (presage and
/// libsignal-service-rs set neither `online_only` nor `urgent: false`, as Signal's apps
/// do for typing), so a big group would get a burst every few seconds. Lifted once a
/// fork patch sends typing online only.
const TYPING_GROUP_MAX_MEMBERS: usize = 10;

/// Whether the group `key` is small enough for typing ([`TYPING_GROUP_MAX_MEMBERS`]),
/// counting us. A group the store can't read counts as big.
async fn small_group(live: &crate::live::Handle, key: GroupMasterKeyBytes) -> bool {
    match live.store().group(key).await {
        Ok(Some(group)) => group.members.len() <= TYPING_GROUP_MAX_MEMBERS,
        _ => false,
    }
}

/// Where a typing indicator goes.
enum To {
    Person(ServiceId),
    Group(GroupMasterKeyBytes),
}

/// When we last told each chat we were typing, so key presses don't each send one.
pub(crate) type TypingSent = RefCell<HashMap<(AccountId, ChatId), Instant>>;

impl PresageBackend {
    /// Says whether we are typing in `chat` ([`lunfa_core::Backend::set_typing`]).
    /// Failures to send are logged, not answered: the UI calls this on every key press.
    pub(crate) async fn send_typing(
        &self,
        account: &AccountId,
        chat: &ChatId,
        typing: bool,
    ) -> Result<(), BackendError> {
        let live = self.linked(account).await?;
        // A group goes to its members, named by its identifier, as Signal sends it; only
        // one we may write in (not left, not admins-only for us).
        let (to, group_id) = match convert::parse_chat(chat) {
            Some(Target::Group(id)) => match live.text_chat(chat).await {
                Ok(Chat::Group(key)) if !small_group(&live, key).await => return Ok(()),
                Ok(Chat::Group(key)) => (To::Group(key), Some(id.to_vec())),
                Ok(_) => return Ok(()),
                Err(err) if err.kind == BackendErrorKind::NotAllowed => return Ok(()),
                Err(err) => return Err(err),
            },
            _ => {
                let recipient = live.recipient(chat)?;
                if recipient.chat == Chat::NoteToSelf {
                    return Ok(());
                }
                (To::Person(recipient.to), None)
            }
        };
        // Only once the phone's settings are known (presage's default is "on"), and only
        // in chats we have answered: a stranger's message request (or a group a stranger
        // added us to, until we write there) gets no typing.
        if !*live.settings_known.borrow()
            || !live.manager.settings().typing_indicators
            || !self.accepted(account, chat).await
        {
            return Ok(());
        }
        let key = (account.clone(), chat.clone());
        let now = Instant::now();
        let action = {
            let mut sent = self.typing_sent.borrow_mut();
            if typing {
                let refresh = Duration::from_millis(TYPING_REFRESH_MS);
                if sent
                    .get(&key)
                    .is_some_and(|at| now.duration_since(*at) < refresh)
                {
                    return Ok(());
                }
                sent.insert(key, now);
                typing_message::Action::Started
            } else {
                if sent.remove(&key).is_none() {
                    return Ok(());
                }
                typing_message::Action::Stopped
            }
        };
        // Ephemeral: not worth waiting for the queue to drain, as a text does.
        if !*live.drained.borrow() {
            return Ok(());
        }
        let sent_at_ms = now_ms()?;
        let message = TypingMessage {
            timestamp: Some(sent_at_ms),
            action: Some(action.into()),
            group_id,
        };
        let turn = live.encrypt_turn().await;
        let sent = match to {
            To::Person(person) => {
                let mut sender = live.manager.clone();
                Box::pin(sender.send_message(person, message, sent_at_ms))
                    .await
                    .map(|_| ())
                    .map_err(|err| err.to_string())
            }
            To::Group(key) => {
                let mut sender = live.manager.clone();
                Box::pin(sender.send_message_to_group_members(&key, message, sent_at_ms, None))
                    .await
                    .map(|_| ())
                    .map_err(|err| err.to_string())
            }
        };
        drop(turn);
        if let Err(error) = sent {
            tracing::debug!(%account, %error, "could not send a typing indicator");
        }
        Ok(())
    }

    /// We sent a message to `chat`: that ends our typing there.
    pub(crate) fn typing_ended(&self, account: &AccountId, chat: &ChatId) {
        self.typing_sent
            .borrow_mut()
            .remove(&(account.clone(), chat.clone()));
    }
}

/// Who is typing where, for one account's receive loop. Each "started" restarts the
/// person's timeout; a token tells a stale timeout from a fresh one.
#[derive(Clone, Default)]
pub(crate) struct Typists(Rc<RefCell<Now>>);

#[derive(Default)]
struct Now {
    next_token: u64,
    typing: HashMap<(ChatId, String), u64>,
}

impl Typists {
    /// `person` started (or is still) typing in `chat`: pushes `true` the first time,
    /// and `false` after [`TYPING_TIMEOUT_MS`] unless they refresh it.
    pub(crate) fn started(
        &self,
        account: &AccountId,
        updates: &mpsc::Sender<Update>,
        chat: ChatId,
        person: String,
        name: Option<String>,
    ) {
        let key = (chat, person);
        let (token, fresh) = {
            let mut now = self.0.borrow_mut();
            now.next_token = now.next_token.wrapping_add(1);
            let token = now.next_token;
            (token, now.typing.insert(key.clone(), token).is_none())
        };
        if fresh {
            push(account, updates, &key, name, true);
        }
        let this = self.clone();
        let (account, updates) = (account.clone(), updates.clone());
        tokio::task::spawn_local(async move {
            tokio::time::sleep(Duration::from_millis(TYPING_TIMEOUT_MS)).await;
            let expired = {
                let mut now = this.0.borrow_mut();
                let current = now.typing.get(&key) == Some(&token);
                if current {
                    now.typing.remove(&key);
                }
                current
            };
            if expired {
                push(&account, &updates, &key, None, false);
            }
        });
    }

    /// `person` stopped typing in `chat`, or sent a message there: pushes `false` if they
    /// were typing.
    pub(crate) fn stopped(
        &self,
        account: &AccountId,
        updates: &mpsc::Sender<Update>,
        chat: ChatId,
        person: String,
    ) {
        let key = (chat, person);
        let was = self.0.borrow_mut().typing.remove(&key).is_some();
        if was {
            push(account, updates, &key, None, false);
        }
    }

    /// The connection dropped: nobody is known to be typing any more.
    pub(crate) fn all_stopped(&self, account: &AccountId, updates: &mpsc::Sender<Update>) {
        let gone: Vec<_> = self
            .0
            .borrow_mut()
            .typing
            .drain()
            .map(|(key, _)| key)
            .collect();
        for key in gone {
            push(account, updates, &key, None, false);
        }
    }
}

fn push(
    account: &AccountId,
    updates: &mpsc::Sender<Update>,
    (chat, person): &(ChatId, String),
    name: Option<String>,
    typing: bool,
) {
    let update = Update::Typing {
        account: account.clone(),
        chat: chat.clone(),
        person: person.clone(),
        name,
        typing,
    };
    if updates.try_send(update).is_err() {
        tracing::debug!(%account, "dropped a typing update: the update queue is full");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account() -> AccountId {
        AccountId::try_from("acc-1").unwrap()
    }

    fn chat() -> ChatId {
        ChatId::try_from("aci:6f0c4b2e-8d1a-4c3b-9e5f-0a1b2c3d4e5f").unwrap()
    }

    fn drain(rx: &mut mpsc::Receiver<Update>) -> Vec<bool> {
        let mut seen = Vec::new();
        while let Ok(update) = rx.try_recv() {
            let Update::Typing { typing, person, .. } = update else {
                panic!("{update:?}");
            };
            assert_eq!(person, "ana");
            seen.push(typing);
        }
        seen
    }

    /// Runs `test` on a paused clock inside a `LocalSet`, as the receive loop runs.
    fn run(test: impl AsyncFnOnce()) {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()
            .unwrap();
        tokio::task::LocalSet::new().block_on(&rt, test());
    }

    #[test]
    fn a_start_shows_once_and_a_stop_or_a_message_ends_it() {
        run(async || {
            let (tx, mut rx) = mpsc::channel(16);
            let typists = Typists::default();
            let start =
                || typists.started(&account(), &tx, chat(), "ana".into(), Some("Ana".into()));
            start();
            start();
            assert_eq!(drain(&mut rx), [true], "a refresh is not news");
            typists.stopped(&account(), &tx, chat(), "ana".into());
            typists.stopped(&account(), &tx, chat(), "ana".into());
            assert_eq!(drain(&mut rx), [false], "once");
        });
    }

    #[test]
    fn a_start_with_no_refresh_ends_by_itself() {
        run(async || {
            let (tx, mut rx) = mpsc::channel(16);
            let typists = Typists::default();
            typists.started(&account(), &tx, chat(), "ana".into(), None);
            let timeout = Duration::from_millis(TYPING_TIMEOUT_MS);
            tokio::time::sleep(timeout / 2).await;
            // A refresh halfway restarts the clock: the first timeout does nothing.
            typists.started(&account(), &tx, chat(), "ana".into(), None);
            tokio::time::sleep(timeout / 2 + Duration::from_millis(10)).await;
            assert_eq!(drain(&mut rx), [true]);
            tokio::time::sleep(timeout / 2).await;
            assert_eq!(drain(&mut rx), [false]);
        });
    }

    #[test]
    fn a_dropped_connection_ends_everyone_s_typing() {
        run(async || {
            let (tx, mut rx) = mpsc::channel(16);
            let typists = Typists::default();
            typists.started(&account(), &tx, chat(), "ana".into(), None);
            typists.all_stopped(&account(), &tx);
            assert_eq!(drain(&mut rx), [true, false]);
            tokio::time::sleep(Duration::from_millis(TYPING_TIMEOUT_MS * 2)).await;
            assert!(drain(&mut rx).is_empty(), "the timeout finds nothing left");
        });
    }
}
