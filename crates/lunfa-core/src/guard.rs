//! The send allow-list: the testing guard from `AGENTS.md`.
//!
//! While Lunfa is tested with real Signal accounts, a bug must never message a real
//! contact. So every [`Command::SendText`](crate::Command::SendText) and
//! [`Command::EditText`](crate::Command::EditText) to a backend that
//! talks to a Signal server goes through this list first, in the core, before the
//! backend sees it. The list is **empty by default**: nothing can be sent until someone
//! names a chat. A refused send gets [`ErrorCode::NotAllowed`](crate::ErrorCode::NotAllowed)
//! and never reaches the backend.
//!
//! Backends that talk to no server (the fake and the demo) have nobody to protect, so
//! they are not guarded.
//!
//! The release app sends to anyone ([`SendAllowList::anyone`], Nico 27/12/2026), unless
//! the variable names a list. Debug builds, `lunfa-cli` and agent runs keep the list, so
//! a test can't message real people.
//!
//! Followed from faro's guard (`crates/faro-core/src/guard.rs`, its D62), reduced to the
//! things Lunfa sends so far: text and its edits.

use std::collections::BTreeSet;

use crate::chat::{ChatId, InvalidId};

/// The environment variable `lunfa-cli` and the app read the list from: chat ids
/// separated by commas or whitespace.
pub const SEND_ALLOW_LIST_ENV: &str = "LUNFA_SEND_ALLOW_LIST";

/// The chats Lunfa may send to. Empty by default.
///
/// ```
/// use lunfa_core::{ChatId, SendAllowList};
///
/// let list = SendAllowList::parse("note-to-self")?;
/// assert!(list.allows(&ChatId::try_from("note-to-self")?));
/// assert!(!SendAllowList::default().allows(&ChatId::try_from("note-to-self")?));
/// # Ok::<(), lunfa_core::InvalidId>(())
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SendAllowList {
    chats: BTreeSet<ChatId>,
    /// Every chat is allowed: the release app's everyday sends.
    anyone: bool,
}

impl SendAllowList {
    /// A list of exactly these chats.
    pub fn new(chats: impl IntoIterator<Item = ChatId>) -> Self {
        Self {
            chats: chats.into_iter().collect(),
            anyone: false,
        }
    }

    /// No guard: every chat is allowed. Only for the release app, where a person sends.
    #[must_use]
    pub fn anyone() -> Self {
        Self {
            chats: BTreeSet::new(),
            anyone: true,
        }
    }

    /// Whether this is [`SendAllowList::anyone`].
    #[must_use]
    pub fn allows_anyone(&self) -> bool {
        self.anyone
    }

    /// Reads chat ids separated by commas or whitespace, as in [`SEND_ALLOW_LIST_ENV`].
    /// An empty string gives an empty list.
    ///
    /// # Errors
    ///
    /// [`InvalidId`] if any entry is not a valid chat id. The whole list is refused: a
    /// typo must not silently leave a chat out, or quietly let one in.
    pub fn parse(text: &str) -> Result<Self, InvalidId> {
        let chats = text
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|entry| !entry.is_empty())
            .map(ChatId::try_from)
            .collect::<Result<_, _>>()?;
        Ok(Self {
            chats,
            anyone: false,
        })
    }

    /// Adds one chat.
    pub fn insert(&mut self, chat: ChatId) {
        self.chats.insert(chat);
    }

    /// Whether Lunfa may send to `chat`.
    #[must_use]
    pub fn allows(&self, chat: &ChatId) -> bool {
        self.anyone || self.chats.contains(chat)
    }

    /// Whether nothing at all is allowed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        !self.anyone && self.chats.is_empty()
    }

    /// How many chats it names.
    #[must_use]
    pub fn len(&self) -> usize {
        self.chats.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chat(id: &str) -> ChatId {
        ChatId::try_from(id).unwrap()
    }

    #[test]
    fn empty_by_default() {
        let list = SendAllowList::default();
        assert!(list.is_empty());
        assert!(!list.allows(&chat("note-to-self")));
        let anyone = SendAllowList::anyone();
        assert!(anyone.allows(&chat("note-to-self")) && anyone.allows(&chat("aci:abc")));
        assert!(!anyone.is_empty() && anyone.allows_anyone());
    }

    #[test]
    fn parses_commas_and_whitespace() {
        let list = SendAllowList::parse(" note-to-self, aci:abc\n group:01 ,,").unwrap();
        assert_eq!(list.len(), 3);
        assert!(list.allows(&chat("note-to-self")));
        assert!(list.allows(&chat("aci:abc")));
        assert!(list.allows(&chat("group:01")));
        assert!(!list.allows(&chat("aci:other")));
        assert!(SendAllowList::parse("").unwrap().is_empty());
        assert!(SendAllowList::parse(" , ").unwrap().is_empty());
    }

    #[test]
    fn one_bad_entry_refuses_the_whole_list() {
        assert_eq!(
            SendAllowList::parse("note-to-self,+31612345678"),
            Err(InvalidId)
        );
    }
}
