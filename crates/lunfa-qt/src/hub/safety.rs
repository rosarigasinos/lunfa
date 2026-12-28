//! Safety numbers. A person's number changing shows as a line in the timeline; a send the
//! core held because of it (`untrusted_identity`) opens a dialog that says so, with
//! "Send anyway" (Signal's words), which accepts the new number and sends the same
//! messages again, in order; and the shield in a direct chat's header shows the number
//! itself, to compare aloud or scan with the phone.

use std::collections::{HashMap, VecDeque};

use base64::Engine as _;
use lunfa_core::{AccountId, ChatId, ChatKind, Command, ErrorCode, RequestId};

use super::{Pending, UiHub};

/// Safety-number state the hub keeps.
#[derive(Debug, Default)]
pub(crate) struct Safety {
    /// The sends on their way, kept so a held one can go again as it was.
    pub(super) sends: HashMap<RequestId, Command>,
    /// Sends the core held, one entry per chat, oldest first: the dialog asks about the
    /// first.
    pub(super) held: VecDeque<Held>,
    /// The safety number shown, or being asked for.
    pub(super) shown: Option<(AccountId, ChatId)>,
}

/// The sends to one chat held because someone's safety number changed.
#[derive(Debug)]
pub(super) struct Held {
    pub(super) account: AccountId,
    pub(super) chat: ChatId,
    /// The sends, in the order they were made, with what the hub waits for on each.
    pub(super) sends: Vec<(Command, Pending)>,
    /// The people to accept, by their direct chats, once list_held_people answers. Empty
    /// after it answered: nobody holds it any more, and Send anyway just sends again.
    pub(super) people: Vec<ChatId>,
    /// Who, for the dialog: their names, or the chat's when the core named nobody.
    pub(super) names: String,
    /// The list_held_people request, while it is out.
    pub(super) asking: Option<RequestId>,
    /// accept_safety_number answers still to come.
    pub(super) accepting: Vec<RequestId>,
    /// Send anyway was pressed.
    pub(super) accepted: bool,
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

/// "Send anyway" on the dialog: accept the new numbers, then send them all again.
pub(super) fn send_anyway(hub: &mut UiHub) {
    let Some(held) = hub.safety.held.front_mut() else {
        return;
    };
    if held.asking.is_some() || held.accepted {
        return;
    }
    held.accepted = true;
    let (account, people) = (held.account.clone(), held.people.clone());
    if people.is_empty() {
        hub.resend_held();
        return;
    }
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
    if let Some(held) = hub.safety.held.front_mut() {
        held.accepting = asked;
    }
    hub.sync_safety();
}

/// Cancel on the dialog: those messages stay, failed, as any failed send.
pub(super) fn cancel_held(hub: &mut UiHub) {
    if let Some(held) = hub.safety.held.pop_front() {
        hub.held_sends_dropped(held);
    }
    hub.ask_next_held();
    hub.sync_safety();
}

/// The window locked or another account shows: every held send stays failed, and the
/// view closes.
pub(super) fn drop_all(hub: &mut UiHub) {
    while let Some(held) = hub.safety.held.pop_front() {
        hub.held_sends_dropped(held);
    }
    hub.sync_safety();
    close(hub);
}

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
    let text = text.trim();
    base64::engine::general_purpose::STANDARD
        .decode(text)
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(text))
        .ok()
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
        // A text the core kept failed takes its echo's place (hub/resend.rs).
        let mut pending = pending;
        if let Pending::Send { local, stored } = &mut pending {
            *stored = self.send_held_kept(local);
        }
        let (account, chat) = match &command {
            Command::SendText { account, chat, .. } | Command::SendFiles { account, chat, .. } => {
                (account.clone(), chat.clone())
            }
            _ => return Err(pending),
        };
        // Another send to a chat already held joins it: they go, or fail, together.
        if let Some(held) = self
            .safety
            .held
            .iter_mut()
            .find(|h| h.account == account && h.chat == chat)
        {
            held.sends.push((command, pending));
            return Ok(());
        }
        self.safety.held.push_back(Held {
            account,
            chat,
            sends: vec![(command, pending)],
            people: Vec::new(),
            names: String::new(),
            asking: None,
            accepting: Vec::new(),
            accepted: false,
        });
        if self.safety.held.len() == 1 {
            self.ask_next_held();
        }
        self.sync_safety();
        Ok(())
    }

    /// The dialog's next held chat: ask the core who holds it.
    fn ask_next_held(&mut self) {
        let Some(held) = self.safety.held.front() else {
            return;
        };
        if held.asking.is_some() || !held.names.is_empty() {
            return;
        }
        let (account, chat) = (held.account.clone(), held.chat.clone());
        let asking = self.request_id();
        self.pending.insert(asking, Pending::HeldPeople);
        self.submit(Command::ListHeldPeople {
            request_id: asking,
            account,
            chat,
        });
        if let Some(held) = self.safety.held.front_mut() {
            held.asking = Some(asking);
        }
    }

    /// list_held_people answered: the dialog names them. Nobody named (the change was
    /// accepted elsewhere, or its hold ran out) still asks, with the chat's name: the
    /// send was refused, so it only goes again on Send anyway.
    pub(super) fn held_people(
        &mut self,
        request_id: RequestId,
        account: &AccountId,
        chat: &ChatId,
        people: Vec<lunfa_core::safety::HeldPerson>,
    ) {
        let title = self
            .chats
            .get(chat)
            .map(|c| c.title.clone())
            .unwrap_or_default();
        let Some(held) = self.safety.held.front_mut() else {
            return;
        };
        if held.asking != Some(request_id) || &held.account != account || &held.chat != chat {
            return;
        }
        held.asking = None;
        held.people = people.iter().map(|p| p.chat.clone()).collect();
        let names: Vec<&str> = people.iter().map(|p| p.name.as_str()).collect();
        held.names = if names.is_empty() {
            title
        } else {
            names_text(&names)
        };
        if held.names.is_empty() {
            held.names = String::from("someone in this chat");
        }
        self.sync_safety();
    }

    /// list_held_people failed: that chat's held sends stay failed.
    pub(super) fn held_people_failed(&mut self) {
        if let Some(held) = self.safety.held.pop_front() {
            self.held_sends_dropped(held);
        }
        self.ask_next_held();
        self.sync_safety();
    }

    /// accept_safety_number answered: once all have, the held sends go again.
    pub(super) fn safety_number_accepted(&mut self, request_id: RequestId) {
        let Some(held) = self.safety.held.front_mut() else {
            return;
        };
        if !held.accepting.contains(&request_id) {
            return;
        }
        held.accepting.retain(|id| *id != request_id);
        if held.accepting.is_empty() {
            self.resend_held();
        }
    }

    /// The dialog's held sends go again, as they were and in order.
    fn resend_held(&mut self) {
        let Some(held) = self.safety.held.pop_front() else {
            return;
        };
        for (mut command, pending) in held.sends {
            // A text the core kept failed goes again as itself, at its own time
            // (hub/resend.rs): sent anew it would show twice.
            if let (
                Pending::Send {
                    stored: Some(id), ..
                },
                Command::SendText { account, chat, .. },
            ) = (&pending, &command)
            {
                self.resend_in(account.clone(), chat.clone(), id.clone());
                continue;
            }
            let request_id = self.request_id();
            match &mut command {
                Command::SendText { request_id: id, .. }
                | Command::SendFiles { request_id: id, .. } => *id = request_id,
                _ => continue,
            }
            self.pending.insert(request_id, pending);
            self.submit(command);
        }
        self.ask_next_held();
        self.sync_safety();
    }

    /// accept_safety_number failed: that chat's held sends stay failed, and the bar says
    /// why.
    pub(super) fn safety_accept_failed(&mut self) {
        if let Some(held) = self.safety.held.pop_front() {
            self.held_sends_dropped(held);
        }
        self.ask_next_held();
        self.sync_safety();
    }

    /// Held sends that won't go: their rows show failed, as any failed send, and a held
    /// voice note is kept to send again once the number is checked (hub/recording.rs).
    fn held_sends_dropped(&mut self, held: Held) {
        for (_, pending) in held.sends {
            match pending {
                Pending::Send { local, stored } => {
                    let ops = self
                        .timeline
                        .fail(&*self.clock, stored.as_ref().unwrap_or(&local));
                    self.sink.messages(ops);
                }
                Pending::SendVoice {
                    account,
                    chat,
                    path,
                    duration_ms,
                } => self.voice_send_failed(
                    ErrorCode::UntrustedIdentity,
                    super::recording::Kept {
                        account,
                        chat,
                        path,
                        duration_ms,
                    },
                ),
                _ => {}
            }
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

    /// Copies the dialog's held chat into the properties QML reads.
    fn sync_safety(&mut self) {
        let (held, names, can_accept, accepting) = match self.safety.held.front() {
            Some(h) => (
                true,
                h.names.clone(),
                h.asking.is_none() && !h.accepted,
                h.accepted,
            ),
            None => (false, String::new(), false, false),
        };
        self.safety_held = held;
        self.safety_held_names = names;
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
