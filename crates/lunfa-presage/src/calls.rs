//! Whether a group call is still running (#32). A group call's row comes from the update
//! the first joiner sent the group, but nobody sends one when it ends: like Signal's apps,
//! Lunfa asks Signal's calling server ("peeks"). It asks about each call it hasn't seen end,
//! every [`EVERY`] while connected, and keeps the answer in the app database
//! ([`AppDb::set_group_call_state`]), which then says "Group call, 12 min".
//!
//! The peek follows RingRTC's `src/rust/src/lite/sfu.rs` (`peek`,
//! `auth_header_from_membership_proof`): `GET <sfu>/v2/conference/participants` with the
//! group's membership token from the group server; 404 means no call runs, and a call
//! with another era (`conferenceId`) is a later call, so ours ended.
//!
//! [`AppDb::set_group_call_state`]: lunfa_core::db::AppDb::set_group_call_state

use std::time::Duration;

use base64::Engine as _;
use lunfa_core::db::{AppDb, GroupCallState, OpenGroupCall};
use lunfa_core::{AccountId, Server, Update};
use tokio::sync::mpsc;

use crate::convert::{self, Target};
use crate::live::Handle;

/// How often open calls are asked about.
const EVERY: Duration = Duration::from_secs(30);
/// Calls asked about per round, oldest first; the rest wait for the next round.
const PER_ROUND: usize = 8;
/// A call whose row is older than this when first asked about ended long ago (a backlog
/// after being offline): it is closed without asking.
const TOO_OLD_TO_ASK_MS: u64 = 24 * 60 * 60 * 1000;
/// A call still said to run after this long is closed with no end time: the server's
/// answers have stopped making sense, and asking forever helps nobody.
const GIVE_UP_AFTER_MS: u64 = 12 * 60 * 60 * 1000;
/// How long one peek may take.
const PEEK_TIMEOUT: Duration = Duration::from_secs(15);

/// Signal's calling server for `server`: `sfuUrl` in Signal-Desktop's
/// `config/default.json` (staging) and `config/production.json`.
pub(crate) fn sfu_url(server: Server) -> &'static str {
    match server {
        Server::Staging => "https://sfu.staging.voip.signal.org",
        Server::Production => "https://sfu.voip.signal.org",
    }
}

/// What the calling server said about a group's call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Peek {
    /// No call runs in the group.
    None,
    /// A call with this era runs.
    Running(String),
}

/// Asks about open group calls beside the receive loop, until the account goes away.
pub(crate) fn watch(live: Handle, account: AccountId, updates: mpsc::Sender<Update>) {
    tokio::task::spawn_local(async move {
        let client = match reqwest::Client::builder()
            .timeout(PEEK_TIMEOUT)
            .user_agent(crate::transfer::USER_AGENT)
            .build()
        {
            Ok(client) => client,
            Err(error) => {
                tracing::warn!(%account, %error, "no HTTP client for the calling server");
                return;
            }
        };
        let mut drained = live.drained.clone();
        loop {
            // Only while connected and caught up: a backlog may still end a call.
            while !*drained.borrow_and_update() {
                if drained.changed().await.is_err() {
                    return;
                }
            }
            if updates.is_closed() {
                return;
            }
            round(&live, &account, &updates, &client).await;
            tokio::select! {
                () = tokio::time::sleep(EVERY) => {}
                gone = drained.changed() => if gone.is_err() { return },
            }
        }
    });
}

/// One round: asks about up to [`PER_ROUND`] open calls.
async fn round(
    live: &Handle,
    account: &AccountId,
    updates: &mpsc::Sender<Update>,
    client: &reqwest::Client,
) {
    let Some(db) = live.app_db.borrow().clone() else {
        return;
    };
    let open = match db.open_group_calls().await {
        Ok(open) => open,
        Err(error) => {
            tracing::warn!(%account, %error, "could not list open group calls");
            return;
        }
    };
    for call in open.into_iter().take(PER_ROUND) {
        let now = now_ms();
        let age = now.saturating_sub(call.started_at_ms);
        let limit = if call.active {
            GIVE_UP_AFTER_MS
        } else {
            TOO_OLD_TO_ASK_MS
        };
        let state = if age > limit {
            Some(GroupCallState::Ended { at_ms: None })
        } else {
            match peek_call(live, client, &call).await {
                Ok(peek) => Some(next_state(&call, &peek, now)),
                // A group we're not in can't be asked about: we'll never know more.
                Err(PeekError::NotMember) => Some(GroupCallState::Ended { at_ms: None }),
                // Offline, or the server failed: ask again next round.
                Err(PeekError::Failed(error)) => {
                    tracing::debug!(%account, %error, "could not peek at a group call");
                    None
                }
            }
        };
        if let Some(state) = state {
            keep(&db, account, updates, &call, state).await;
        }
    }
}

/// What a peek means for `call`: running if the server runs its era; otherwise ended,
/// at `now` if we had seen it running (so we know about when), else at a time unknown.
pub(crate) fn next_state(call: &OpenGroupCall, peek: &Peek, now: u64) -> GroupCallState {
    match peek {
        Peek::Running(era) if *era == call.era => GroupCallState::Active,
        _ if call.active => GroupCallState::Ended { at_ms: Some(now) },
        _ => GroupCallState::Ended { at_ms: None },
    }
}

/// Keeps `state` and pushes the call's row when it changed.
async fn keep(
    db: &AppDb,
    account: &AccountId,
    updates: &mpsc::Sender<Update>,
    call: &OpenGroupCall,
    state: GroupCallState,
) {
    let changed = match db.set_group_call_state(&call.chat, &call.era, state).await {
        Ok(changed) => changed,
        Err(error) => {
            tracing::warn!(%account, %error, "could not keep a group call's state");
            return;
        }
    };
    let Some(id) = changed else {
        return;
    };
    match db.message(&id).await {
        Ok(Some(message)) => {
            let update = Update::MessageUpdated {
                account: account.clone(),
                message,
            };
            if updates.send(update).await.is_err() {
                tracing::debug!(%account, "the core stopped before a call's row was pushed");
            }
        }
        Ok(None) => {}
        Err(error) => tracing::warn!(%account, %error, "could not read a call's row back"),
    }
}

/// Why a peek gave no answer.
#[derive(Debug)]
enum PeekError {
    /// We aren't in the group (we left, or it isn't in presage's store): asking fails
    /// every time.
    NotMember,
    /// Offline, or a server failed: worth asking again.
    Failed(String),
}

impl std::fmt::Display for PeekError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotMember => f.write_str("not a member of the group"),
            Self::Failed(why) => f.write_str(why),
        }
    }
}

/// Asks the calling server about `call`'s group.
async fn peek_call(
    live: &Handle,
    client: &reqwest::Client,
    call: &OpenGroupCall,
) -> Result<Peek, PeekError> {
    let failed = PeekError::Failed;
    let Some(Target::Group(identifier)) = convert::parse_chat(&call.chat) else {
        return Err(PeekError::NotMember);
    };
    let key = crate::send::group_key(live.store(), identifier)
        .await
        .ok_or(PeekError::NotMember)?;
    if live.group_blocked(key).await == Some(lunfa_core::SendBlocked::NotMember) {
        return Err(PeekError::NotMember);
    }
    let token = Box::pin(live.manager.group_call_token(&key))
        .await
        .map_err(|err| failed(format!("no membership token: {err}")))?;
    let auth =
        auth_header(&token).ok_or_else(|| failed("a membership token with no id".to_owned()))?;
    let response = client
        .get(format!("{}/v2/conference/participants", live.sfu))
        .header(reqwest::header::AUTHORIZATION, auth)
        .send()
        .await
        .map_err(|err| failed(format!("the calling server didn't answer: {err}")))?;
    match response.status() {
        reqwest::StatusCode::NOT_FOUND => Ok(Peek::None),
        status if status.is_success() => {
            let body = response
                .bytes()
                .await
                .map_err(|err| failed(format!("the calling server's answer broke off: {err}")))?;
            parse_peek(&body).map_err(failed)
        }
        status => Err(failed(format!("the calling server answered {status}"))),
    }
}

/// The `Authorization` header for a membership token: RingRTC's
/// `auth_header_from_membership_proof`, "Basic" with the token's first part as the user.
pub(crate) fn auth_header(token: &str) -> Option<String> {
    let user = token.split(':').next().filter(|u| !u.is_empty())?;
    let basic = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{token}"));
    Some(format!("Basic {basic}"))
}

/// A peek's answer: the call's era (`conferenceId`), if one runs.
pub(crate) fn parse_peek(body: &[u8]) -> Result<Peek, String> {
    #[derive(serde::Deserialize)]
    struct Answer {
        #[serde(rename = "conferenceId")]
        era: Option<String>,
    }
    let answer: Answer = serde_json::from_slice(body)
        .map_err(|err| format!("a peek answer we can't read: {err}"))?;
    Ok(match answer.era.filter(|era| !era.is_empty()) {
        Some(era) => Peek::Running(era),
        None => Peek::None,
    })
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lunfa_core::{ChatId, MessageId};

    fn call(active: bool) -> OpenGroupCall {
        OpenGroupCall {
            chat: ChatId::try_from("group:00").unwrap(),
            era: "era-1".to_owned(),
            message: MessageId::try_from("m").unwrap(),
            active,
            started_at_ms: 0,
        }
    }

    #[test]
    fn a_peek_says_whether_our_call_still_runs() {
        let running = Peek::Running("era-1".to_owned());
        let later = Peek::Running("era-2".to_owned());
        assert_eq!(
            next_state(&call(false), &running, 9),
            GroupCallState::Active
        );
        assert_eq!(next_state(&call(true), &running, 9), GroupCallState::Active);
        // Seen running, now gone or replaced by a later call: it ended about now.
        for peek in [&Peek::None, &later] {
            assert_eq!(
                next_state(&call(true), peek, 9),
                GroupCallState::Ended { at_ms: Some(9) }
            );
            // Never seen running: it ended, we don't know when.
            assert_eq!(
                next_state(&call(false), peek, 9),
                GroupCallState::Ended { at_ms: None }
            );
        }
    }

    #[test]
    fn a_peek_answer_names_the_running_era() {
        let answer = br#"{"conferenceId":"abc","maxDevices":8,"participants":[{"opaqueUserId":"x","demuxId":16}],"creator":"y"}"#;
        assert_eq!(parse_peek(answer), Ok(Peek::Running("abc".to_owned())));
        assert_eq!(parse_peek(br#"{"participants":[]}"#), Ok(Peek::None));
        assert!(parse_peek(b"<html>").is_err());
    }

    #[test]
    fn the_membership_token_goes_out_as_ringrtc_sends_it() {
        let header = auth_header("aabb:proof").unwrap();
        let encoded = header.strip_prefix("Basic ").unwrap();
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .unwrap();
        assert_eq!(decoded, b"aabb:aabb:proof");
        assert_eq!(auth_header(""), None);
    }

    #[test]
    fn each_server_has_its_calling_server() {
        assert!(sfu_url(Server::Staging).contains("staging"));
        assert!(!sfu_url(Server::Production).contains("staging"));
    }
}
