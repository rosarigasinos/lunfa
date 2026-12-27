//! Safety numbers. A person's number changing shows as a line in the timeline; a send the
//! core held because of it (`untrusted_identity`) opens a dialog that says so, with
//! "Send anyway" (Signal's words), which accepts the new number and sends the same
//! message again; and the shield in a direct chat's header shows the number itself, to
//! compare aloud or scan with the phone.

use std::collections::HashMap;

use lunfa_core::{AccountId, ChatId, ChatKind, Command, ErrorCode, RequestId};

use super::{Pending, UiHub};

/// Safety-number state the hub keeps.
#[derive(Debug, Default)]
pub(crate) struct Safety {
    /// The sends on their way, kept so a held one can go again as it was.
    sends: HashMap<RequestId, Command>,
    /// The send the core held, waiting for "Send anyway" or Cancel.
    held: Option<Held>,
    /// The safety number shown, or being asked for.
    shown: Option<(AccountId, ChatId)>,
}

/// A send held because someone's safety number changed.
#[derive(Debug)]
struct Held {
    command: Command,
    pending: Pending,
    /// Where it was sent.
    account: AccountId,
    chat: ChatId,
    /// The people to accept, by their direct chats, once list_held_people answers.
    people: Vec<ChatId>,
    /// The list_held_people request, while it is out.
    asking: Option<RequestId>,
    /// accept_safety_number answers still to come.
    accepting: Vec<RequestId>,
}

/// A send to remember until it is answered.
pub(super) fn sent(hub: &mut UiHub, command: &Command) {
    if matches!(
        command,
        Command::SendText { .. } | Command::SendFiles { .. }
    ) {
        hub.safety
            .sends
            .insert(command.request_id(), command.clone());
    }
}

/// Any answer to a request: a remembered send is done with.
pub(super) fn answered(hub: &mut UiHub, request_id: RequestId) {
    hub.safety.sends.remove(&request_id);
}

/// "Send anyway": accept the new numbers, then send again.
pub(super) fn send_anyway(hub: &mut UiHub) {
    let Some(held) = hub.safety.held.as_mut() else {
        return;
    };
    if held.people.is_empty() || !held.accepting.is_empty() {
        return;
    }
    let account = held.account.clone();
    let people = held.people.clone();
    let mut asked = Vec::new();
    for chat in people {
        let request_id = hub.request_id();
        hub.pending.insert(request_id, Pending::AcceptSafetyNumber);
        asked.push(request_id);
        hub.submit(Command::AcceptSafetyNumber {
            request_id,
            account: account.clone(),
            chat,
        });
    }
    if let Some(held) = hub.safety.held.as_mut() {
        held.accepting = asked;
    }
    hub.sync_safety();
}

/// Cancel on the dialog: the message stays, failed, as any failed send.
pub(super) fn cancel_held(hub: &mut UiHub) {
    if let Some(held) = hub.safety.held.take() {
        hub.held_send_dropped(held.pending);
    }
    hub.sync_safety();
}

/// The shield: asks the core for the open direct chat's safety number.
pub(super) fn show(hub: &mut UiHub) {
    let (Some(account), Some(chat)) = (hub.account.clone(), hub.timeline.chat().cloned()) else {
        return;
    };
    if hub
        .chats
        .get(&chat)
        .is_some_and(|c| c.kind != ChatKind::Direct)
    {
        return;
    }
    hub.safety.shown = Some((account.clone(), chat.clone()));
    let request_id = hub.request_id();
    hub.pending.insert(request_id, Pending::SafetyNumber);
    hub.submit(Command::GetSafetyNumber {
        request_id,
        account,
        chat,
    });
    hub.set_safety_number("loading", String::new());
}

pub(super) fn close(hub: &mut UiHub) {
    hub.safety.shown = None;
    hub.safety_digits.clear();
    hub.safety_qr.clear();
    hub.safety_verified.clear();
    hub.safety_changed_flag = false;
    hub.set_safety_number("", String::new());
}

/// The 60 digits as Signal shows them: 12 groups of 5, in three rows of four.
pub(crate) fn grouped(digits: &str) -> String {
    let groups: Vec<String> = digits
        .chars()
        .collect::<Vec<_>>()
        .chunks(5)
        .map(|c| c.iter().collect())
        .collect();
    groups
        .chunks(4)
        .map(|row| row.join(" "))
        .collect::<Vec<_>>()
        .join("\n")
}

/// "Ana", "Ana and Bruno", "Ana, Bruno and Carla".
pub(crate) fn names_text(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// Standard base64 (with or without padding) to bytes; `None` if it isn't.
fn base64_decode(text: &str) -> Option<Vec<u8>> {
    fn value(c: u8) -> Option<u32> {
        match c {
            b'A'..=b'Z' => Some(u32::from(c - b'A')),
            b'a'..=b'z' => Some(u32::from(c - b'a') + 26),
            b'0'..=b'9' => Some(u32::from(c - b'0') + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let text = text.trim().trim_end_matches('=');
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut acc, mut bits) = (0_u32, 0_u32);
    for c in text.bytes() {
        acc = (acc << 6) | value(c)?;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(u8::try_from((acc >> bits) & 0xff).ok()?);
        }
    }
    Some(out)
}

impl UiHub {
    /// A send answered `untrusted_identity`: hold it and ask. `Err` gives the pending
    /// back when it wasn't one to hold (only text and files are), for the usual error.
    pub(super) fn send_held(
        &mut self,
        request_id: RequestId,
        pending: Pending,
        _message: &str,
    ) -> Result<(), Pending> {
        let Some(command) = self.safety.sends.remove(&request_id) else {
            return Err(pending);
        };
        let (account, chat) = match &command {
            Command::SendText { account, chat, .. } | Command::SendFiles { account, chat, .. } => {
                (account.clone(), chat.clone())
            }
            _ => return Err(pending),
        };
        // A newer hold replaces an older one: that one stays failed.
        if let Some(old) = self.safety.held.take() {
            self.held_send_dropped(old.pending);
        }
        // Who holds it: the core names them with their direct chats.
        let asking = self.request_id();
        self.pending.insert(asking, Pending::HeldPeople);
        self.submit(Command::ListHeldPeople {
            request_id: asking,
            account: account.clone(),
            chat: chat.clone(),
        });
        self.safety.held = Some(Held {
            command,
            pending,
            account,
            chat,
            people: Vec::new(),
            asking: Some(asking),
            accepting: Vec::new(),
        });
        self.safety_held_names.clear();
        self.sync_safety();
        Ok(())
    }

    /// list_held_people answered: the dialog names them, and Send anyway can go. Nobody
    /// held (accepted meanwhile, on the phone say): the send goes again at once.
    pub(super) fn held_people(
        &mut self,
        request_id: RequestId,
        account: &AccountId,
        chat: &ChatId,
        people: Vec<lunfa_core::safety::HeldPerson>,
    ) {
        let Some(held) = self.safety.held.as_mut() else {
            return;
        };
        if held.asking != Some(request_id) || &held.account != account || &held.chat != chat {
            return;
        }
        held.asking = None;
        if people.is_empty() {
            self.resend_held();
            return;
        }
        held.people = people.iter().map(|p| p.chat.clone()).collect();
        let names: Vec<&str> = people.iter().map(|p| p.name.as_str()).collect();
        self.safety_held_names = names_text(&names);
        self.sync_safety();
    }

    /// list_held_people failed: the held send stays failed.
    pub(super) fn held_people_failed(&mut self) {
        if let Some(held) = self.safety.held.take() {
            self.held_send_dropped(held.pending);
        }
        self.sync_safety();
    }

    /// accept_safety_number answered: once all have, the held send goes again.
    pub(super) fn safety_number_accepted(&mut self, request_id: RequestId) {
        let Some(held) = self.safety.held.as_mut() else {
            return;
        };
        held.accepting.retain(|id| *id != request_id);
        if !held.accepting.is_empty() {
            return;
        }
        self.resend_held();
    }

    /// The held send goes again, as it was.
    fn resend_held(&mut self) {
        let Some(Held {
            mut command,
            pending,
            ..
        }) = self.safety.held.take()
        else {
            return;
        };
        let request_id = self.request_id();
        match &mut command {
            Command::SendText { request_id: id, .. }
            | Command::SendFiles { request_id: id, .. } => {
                *id = request_id;
            }
            _ => return,
        }
        self.pending.insert(request_id, pending);
        self.submit(command);
        self.sync_safety();
    }

    /// accept_safety_number failed: the held send stays failed, and the bar says why.
    pub(super) fn safety_accept_failed(&mut self) {
        if let Some(held) = self.safety.held.take() {
            self.held_send_dropped(held.pending);
        }
        self.sync_safety();
    }

    /// A held send that won't go: its row shows failed, as any failed send, and a voice
    /// note's file goes.
    fn held_send_dropped(&mut self, pending: Pending) {
        match pending {
            Pending::Send { local } => {
                let ops = self.timeline.fail(&*self.clock, &local);
                self.sink.messages(ops);
            }
            _ => {}
        }
    }

    /// get_safety_number answered.
    pub(super) fn safety_number_shown(
        &mut self,
        account: &AccountId,
        chat: &ChatId,
        digits: &str,
        scannable: &str,
        verified: lunfa_core::safety::Verified,
        changed: bool,
    ) {
        if self.safety.shown.as_ref() != Some(&(account.clone(), chat.clone())) {
            return;
        }
        self.safety_digits = grouped(digits);
        self.safety_qr = base64_decode(scannable)
            .and_then(|b| crate::linking::qr_bytes_data_url(&b))
            .unwrap_or_default();
        self.safety_verified = match verified {
            lunfa_core::safety::Verified::Default => "default",
            lunfa_core::safety::Verified::Verified => "verified",
            lunfa_core::safety::Verified::Unverified => "unverified",
        }
        .to_owned();
        self.safety_changed_flag = changed;
        self.set_safety_number("shown", String::new());
    }

    /// get_safety_number failed.
    pub(super) fn safety_number_failed(&mut self, code: ErrorCode, message: &str) {
        if self.safety.shown.is_none() {
            return;
        }
        let problem = match code {
            ErrorCode::NotFound => String::from(
                "There's no safety number yet: it comes with the first message either of you sends.",
            ),
            ErrorCode::NotAllowed => {
                String::from("Only a chat with one person has a safety number.")
            }
            _ => format!("Couldn't get the safety number: {message}"),
        };
        self.set_safety_number("failed", problem);
    }

    fn set_safety_number(&mut self, state: &str, problem: String) {
        state.clone_into(&mut self.safety_state);
        self.safety_problem = problem;
        self.safety_changed();
    }

    /// Copies the held send into the properties QML reads.
    fn sync_safety(&mut self) {
        let (held, can_accept, accepting) = match &self.safety.held {
            Some(h) => (
                true,
                !h.people.is_empty() && h.accepting.is_empty(),
                !h.accepting.is_empty(),
            ),
            None => (false, false, false),
        };
        if !held {
            self.safety_held_names.clear();
        }
        self.safety_held = held;
        self.safety_held_accept = can_accept;
        self.safety_accepting = accepting;
        self.safety_changed();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digits_show_in_twelve_groups_of_five() {
        let digits: String = (0..60).map(|i| char::from(b'0' + (i % 10))).collect();
        let shown = grouped(&digits);
        assert_eq!(shown.lines().count(), 3);
        assert_eq!(shown.lines().next().unwrap(), "01234 56789 01234 56789");
        assert_eq!(shown.split_whitespace().count(), 12);
    }

    #[test]
    fn names_read_as_a_sentence() {
        assert_eq!(names_text(&["Ana"]), "Ana");
        assert_eq!(names_text(&["Ana", "Bruno"]), "Ana and Bruno");
        assert_eq!(
            names_text(&["Ana", "Bruno", "Carla"]),
            "Ana, Bruno and Carla"
        );
    }

    #[test]
    fn base64_reads_with_and_without_padding() {
        assert_eq!(base64_decode("aGk=").unwrap(), b"hi");
        assert_eq!(base64_decode("aGk").unwrap(), b"hi");
        assert_eq!(base64_decode("AAEC/w==").unwrap(), [0, 1, 2, 255]);
        assert!(base64_decode("not base64!").is_none());
    }
}
