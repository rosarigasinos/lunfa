//! Safety numbers: when a contact's identity key changes, and when we may send to them.
//!
//! The rules are Signal Desktop's (`ts/SignalProtocolStore.preload.ts`: `saveIdentity`,
//! `isTrustedForSending`, `isUntrusted`, after Signal-Android's
//! `SignalBaseIdentityKeyStore`):
//!
//! - The first key seen for someone is taken as it is, silently (`firstUse`).
//! - A different key later replaces it, and the chat says so: "Your safety number with
//!   Ana changed". Someone we had verified becomes unverified; anyone else stays as
//!   they were.
//! - Sending stays allowed except to someone **unverified** (verified, then their key
//!   changed), or within [`APPROVAL_WINDOW_MS`] of a change nobody has accepted yet (the
//!   window keeps a message from leaving in the very moment the key changes, before
//!   the notice could be seen). [`IdentityRecord::accept`] is Desktop's "Send anyway".
//!
//! Keys are compared as bytes; this module never logs them, nor whose they are.

/// After a key change, sends wait this long for someone to accept it: Desktop's
/// `TIMESTAMP_THRESHOLD`.
pub const APPROVAL_WINDOW_MS: u64 = 5_000;

/// Whether we checked someone's safety number with them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verified {
    /// Never checked: their keys are trusted as they come.
    #[default]
    Default,
    /// Checked (on the phone, which tells its linked devices): a new key blocks sends
    /// until accepted.
    Verified,
    /// Was verified, and their key changed since: sends wait until accepted.
    Unverified,
}

impl Verified {
    /// The value kept in the app database.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Verified => "verified",
            Self::Unverified => "unverified",
        }
    }

    /// From [`Verified::as_str`].
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "default" => Some(Self::Default),
            "verified" => Some(Self::Verified),
            "unverified" => Some(Self::Unverified),
            _ => None,
        }
    }
}

/// What we know of one contact's identity key.
#[derive(Clone, PartialEq, Eq)]
pub struct IdentityRecord {
    /// Their identity key, serialized.
    pub key: Vec<u8>,
    /// Whether it was checked.
    pub verified: Verified,
    /// When the key last changed (ms since the epoch); `None` while it is the first
    /// one we saw.
    pub changed_at_ms: Option<u64>,
    /// Someone accepted the last change ([`IdentityRecord::accept`]), or there was
    /// nothing to accept.
    pub approved: bool,
}

impl std::fmt::Debug for IdentityRecord {
    /// Everything but the key.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IdentityRecord")
            .field("verified", &self.verified)
            .field("changed_at_ms", &self.changed_at_ms)
            .field("approved", &self.approved)
            .finish_non_exhaustive()
    }
}

/// What seeing a key did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Observed {
    /// The first key we know for them: kept, nothing to say.
    First,
    /// The key we had.
    Same,
    /// A new key replaced the old one: the chats say so.
    Changed,
}

/// Why a send to someone is held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Untrusted {
    /// We had verified them, and their key changed since.
    Unverified,
    /// Their key changed moments ago and nobody accepted it yet.
    JustChanged,
}

impl IdentityRecord {
    /// `key` seen for someone whose record is `old` (`None`: never seen), at `now_ms`.
    /// `phone_verified` is the phone's word on this key, when it gave one (contact
    /// sync, Link & Sync): `Some(true)` marks it verified, `Some(false)` takes that back.
    #[must_use]
    pub fn observe(
        old: Option<&Self>,
        key: &[u8],
        now_ms: u64,
        phone_verified: Option<bool>,
    ) -> (Self, Observed) {
        let from_phone = |verified: Verified| match phone_verified {
            Some(true) => Verified::Verified,
            Some(false) if verified == Verified::Verified => Verified::Default,
            _ => verified,
        };
        match old {
            None => (
                Self {
                    key: key.to_vec(),
                    verified: from_phone(Verified::Default),
                    changed_at_ms: None,
                    approved: true,
                },
                Observed::First,
            ),
            Some(old) if old.key == key => (
                Self {
                    verified: from_phone(old.verified),
                    ..old.clone()
                },
                Observed::Same,
            ),
            Some(old) => {
                let verified = match old.verified {
                    Verified::Verified | Verified::Unverified => Verified::Unverified,
                    Verified::Default => Verified::Default,
                };
                (
                    Self {
                        key: key.to_vec(),
                        // The phone's word was about the old key, unless it names this one.
                        verified: if phone_verified == Some(true) {
                            Verified::Verified
                        } else {
                            verified
                        },
                        changed_at_ms: Some(now_ms),
                        approved: false,
                    },
                    Observed::Changed,
                )
            }
        }
    }

    /// Whether a message may go to them now, at `now_ms`.
    ///
    /// # Errors
    ///
    /// Why it is held.
    pub fn sending(&self, now_ms: u64) -> Result<(), Untrusted> {
        if self.verified == Verified::Unverified {
            return Err(Untrusted::Unverified);
        }
        let just_changed = self
            .changed_at_ms
            .is_some_and(|at| now_ms.saturating_sub(at) < APPROVAL_WINDOW_MS);
        if just_changed && !self.approved {
            return Err(Untrusted::JustChanged);
        }
        Ok(())
    }

    /// Desktop's "Send anyway": the new key is accepted, and someone unverified goes
    /// back to unchecked (verifying again is done on the phone).
    #[must_use]
    pub fn accept(&self) -> Self {
        Self {
            verified: match self.verified {
                Verified::Unverified => Verified::Default,
                other => other,
            },
            approved: true,
            ..self.clone()
        }
    }
}

/// Someone whose changed safety number holds sends to a chat
/// ([`crate::Command::ListHeldPeople`]).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HeldPerson {
    /// Their name, as the chat shows it.
    pub name: String,
    /// Their direct chat: what [`crate::Command::AcceptSafetyNumber`] takes.
    pub chat: crate::ChatId,
}

/// The timeline's words for a safety number change, with `name` the contact's name.
#[must_use]
pub fn change_text(name: &str) -> String {
    format!("Your safety number with {name} changed")
}

/// The error text for sends held for `names` ([`Untrusted`]).
#[must_use]
pub fn held_text(names: &[String]) -> String {
    let who = match names {
        [] => "someone in this chat".to_owned(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    };
    format!("the safety number with {who} changed: check it, or accept the change to send")
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &[u8] = b"key a";
    const B: &[u8] = b"key b";

    #[test]
    fn the_first_key_is_taken_silently_and_sends_go() {
        let (first, seen) = IdentityRecord::observe(None, A, 1_000, None);
        assert_eq!(seen, Observed::First);
        assert_eq!(first.sending(1_000), Ok(()));
        let (same, seen) = IdentityRecord::observe(Some(&first), A, 2_000, None);
        assert_eq!(seen, Observed::Same);
        assert_eq!(same, first);
    }

    #[test]
    fn a_change_holds_sends_for_a_moment_unless_accepted() {
        let (first, _) = IdentityRecord::observe(None, A, 1_000, None);
        let (changed, seen) = IdentityRecord::observe(Some(&first), B, 10_000, None);
        assert_eq!(seen, Observed::Changed);
        assert_eq!(changed.verified, Verified::Default);
        assert_eq!(changed.sending(10_001), Err(Untrusted::JustChanged));
        assert_eq!(changed.sending(10_000 + APPROVAL_WINDOW_MS), Ok(()));
        assert_eq!(changed.accept().sending(10_001), Ok(()));
    }

    #[test]
    fn a_verified_contact_whose_key_changes_waits_for_an_accept() {
        let (first, _) = IdentityRecord::observe(None, A, 1_000, Some(true));
        assert_eq!(first.verified, Verified::Verified);
        let (changed, _) = IdentityRecord::observe(Some(&first), B, 10_000, None);
        assert_eq!(changed.verified, Verified::Unverified);
        // Not only for a moment: until someone accepts.
        assert_eq!(changed.sending(99_999_999), Err(Untrusted::Unverified));
        let accepted = changed.accept();
        assert_eq!(accepted.verified, Verified::Default);
        assert_eq!(accepted.sending(10_001), Ok(()));
        // Unverified stays unverified through the same key seen again.
        let (again, seen) = IdentityRecord::observe(Some(&changed), B, 20_000, None);
        assert_eq!(seen, Observed::Same);
        assert_eq!(again.verified, Verified::Unverified);
    }

    #[test]
    fn the_phone_marks_and_unmarks_verified() {
        let (first, _) = IdentityRecord::observe(None, A, 1_000, None);
        let (marked, _) = IdentityRecord::observe(Some(&first), A, 2_000, Some(true));
        assert_eq!(marked.verified, Verified::Verified);
        let (unmarked, _) = IdentityRecord::observe(Some(&marked), A, 3_000, Some(false));
        assert_eq!(unmarked.verified, Verified::Default);
    }

    #[test]
    fn the_held_text_names_everyone() {
        assert!(held_text(&["Ana".into()]).contains("with Ana changed"));
        assert!(
            held_text(&["Ana".into(), "Beto".into(), "Caro".into()])
                .contains("with Ana, Beto and Caro changed")
        );
        assert_eq!(change_text("Ana"), "Your safety number with Ana changed");
    }
}
