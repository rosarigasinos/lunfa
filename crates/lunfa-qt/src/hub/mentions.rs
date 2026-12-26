//! @-mentions in groups (#255, part 3). The composer is plain text: picking a member
//! types "@Name", and the hub remembers whom it picked. At send, each "@Name" of a
//! picked member becomes U+FFFC with a mention over it, as Signal sends them (ranges in
//! UTF-16 code units). An "@Name" the person typed by hand, or broke by editing, stays
//! text.

use lunfa_core::{ChatId, Command, GroupMember, Mention, OutgoingMention};

use super::{Pending, UiHub};

/// The placeholder a mention covers in the text sent.
const PLACEHOLDER: char = '\u{FFFC}';

/// How many names the picker lists at once.
const MATCHES_MAX: usize = 8;

/// The open group's members, for the picker, and the ones picked for the next send.
#[derive(Default)]
pub(crate) struct Mentions {
    /// The group these members are of; None until list_group_members answers.
    chat: Option<ChatId>,
    members: Vec<GroupMember>,
    picked: Vec<GroupMember>,
}

/// Asks the core for the open group's members (on opening a group chat).
pub(super) fn chat_opened(hub: &mut UiHub, chat: &ChatId, group: bool) {
    hub.mentions = Mentions::default();
    let Some(account) = hub.account.clone().filter(|_| group) else {
        return;
    };
    let request_id = hub.request_id();
    hub.pending.insert(request_id, Pending::GroupMembers);
    hub.submit(Command::ListGroupMembers {
        request_id,
        account,
        chat: chat.clone(),
    });
}

/// list_group_members answered. Kept only if that group is still open.
pub(super) fn members_listed(hub: &mut UiHub, chat: ChatId, members: Vec<GroupMember>) {
    if hub.timeline.chat() == Some(&chat) {
        hub.mentions.chat = Some(chat);
        hub.mentions.members = members;
    }
}

/// The members whose name, or a word of it, starts with `query` (case ignored), as JSON
/// for the picker: `[{recipient, name, initials, tint}]`. "" lists everyone.
pub(super) fn mention_matches(hub: &UiHub, query: &str) -> String {
    let query = query.to_lowercase();
    let list: Vec<serde_json::Value> = hub
        .mentions
        .members
        .iter()
        .filter(|m| {
            let name = m.name.to_lowercase();
            name.starts_with(&query) || name.split_whitespace().any(|w| w.starts_with(&query))
        })
        .take(MATCHES_MAX)
        .map(|m| {
            serde_json::json!({
                "recipient": m.recipient.as_str(),
                "name": m.name,
                "initials": crate::format::initials(&m.name),
                "tint": crate::format::tint(m.recipient.as_str()),
            })
        })
        .collect();
    serde_json::Value::Array(list).to_string()
}

/// The picker chose `recipient`: remembers them for the send and returns the name to
/// type after the @ ("" when they aren't a member of the open group).
pub(super) fn pick_mention(hub: &mut UiHub, recipient: &str) -> String {
    let Some(member) = hub
        .mentions
        .members
        .iter()
        .find(|m| m.recipient.as_str() == recipient)
        .cloned()
    else {
        return String::new();
    };
    let name = member.name.clone();
    if !hub
        .mentions
        .picked
        .iter()
        .any(|m| m.recipient == member.recipient)
    {
        hub.mentions.picked.push(member);
    }
    name
}

/// Turns the picked members' "@Name" in `text` into placeholders. Returns the text to
/// send, the mentions for the core, and the same mentions for our echo. Clears the picks.
pub(super) fn take_for_send(
    hub: &mut UiHub,
    text: &str,
) -> (String, Vec<OutgoingMention>, Vec<Mention>) {
    let picked = std::mem::take(&mut hub.mentions.picked);
    encode(text, &picked)
}

/// An edit of a message with `mentions` started: they count as picked, so the "@Name"s
/// left in the edited text go as mentions again (edit_text replaces them all).
pub(super) fn edit_started(hub: &mut UiHub, mentions: &[Mention]) {
    hub.mentions.picked = mentions
        .iter()
        .filter_map(|m| {
            Some(GroupMember {
                recipient: m.recipient.clone()?,
                name: m.name.clone(),
            })
        })
        .collect();
}

/// Forgets the picks (a caption or a schedule, which take no mentions, or an edit that
/// ended).
pub(super) fn clear_picked(hub: &mut UiHub) {
    hub.mentions.picked.clear();
}

fn encode(text: &str, picked: &[GroupMember]) -> (String, Vec<OutgoingMention>, Vec<Mention>) {
    // Longest names first, so "@Ana María" wins over "@Ana".
    let mut by_length: Vec<&GroupMember> = picked.iter().filter(|m| !m.name.is_empty()).collect();
    by_length.sort_by_key(|m| std::cmp::Reverse(m.name.len()));
    let mut out = String::with_capacity(text.len());
    let mut outgoing = Vec::new();
    let mut echo = Vec::new();
    let mut units: u32 = 0;
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('@') {
        out.push_str(before);
        units = units.saturating_add(utf16_len(before));
        // The longest picked name right after the @, not running on into a longer word.
        let hit = by_length.iter().find_map(|m| {
            after
                .strip_prefix(m.name.as_str())
                .filter(|tail| tail.chars().next().is_none_or(|c| !c.is_alphanumeric()))
                .map(|tail| (*m, tail))
        });
        if let Some((member, tail)) = hit {
            out.push(PLACEHOLDER);
            outgoing.push(OutgoingMention {
                start: units,
                length: 1,
                recipient: member.recipient.clone(),
            });
            echo.push(Mention {
                start: units,
                length: 1,
                name: member.name.clone(),
                is_me: false,
                recipient: Some(member.recipient.clone()),
            });
            units = units.saturating_add(1);
            rest = tail;
        } else {
            out.push('@');
            units = units.saturating_add(1);
            rest = after;
        }
    }
    out.push_str(rest);
    (out, outgoing, echo)
}

fn utf16_len(text: &str) -> u32 {
    u32::try_from(text.encode_utf16().count()).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(id: &str, name: &str) -> GroupMember {
        GroupMember {
            recipient: ChatId::try_from(id).unwrap(),
            name: name.into(),
        }
    }

    #[test]
    fn a_picked_name_becomes_a_placeholder_at_its_utf16_place() {
        let ana = member("chat-ana", "Ana");
        let (text, out, echo) = encode("¿😀 @Ana venís?", std::slice::from_ref(&ana));
        assert_eq!(text, "¿😀 \u{FFFC} venís?");
        // "¿" is 1 unit, the emoji 2, the space 1.
        assert_eq!((out[0].start, out[0].length), (4, 1));
        assert_eq!(out[0].recipient, ana.recipient);
        assert_eq!(echo[0].name, "Ana");
    }

    #[test]
    fn longest_name_wins_and_a_longer_word_or_an_unpicked_name_stays_text() {
        let picked = [member("chat-ana", "Ana"), member("chat-am", "Ana María")];
        let (text, out, _) = encode("@Ana María y @Ana, no @Anabel ni @Lucía", &picked);
        assert_eq!(text, "\u{FFFC} y \u{FFFC}, no @Anabel ni @Lucía");
        let who: Vec<&str> = out.iter().map(|m| m.recipient.as_str()).collect();
        assert_eq!(who, ["chat-am", "chat-ana"]);
        assert_eq!(out[1].start, 4);
    }

    #[test]
    fn no_picks_send_the_text_as_it_is() {
        let (text, out, echo) = encode("mail@ana.com @Ana", &[]);
        assert_eq!(text, "mail@ana.com @Ana");
        assert!(out.is_empty() && echo.is_empty());
    }
}
