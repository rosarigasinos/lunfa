//! The chat list: which rows, in which order, and what each shows.
//!
//! [`ChatList`] keeps the account's chat summaries sorted (most recent activity first) and
//! turns every change into [`ModelOp`]s for [`crate::models::ChatListModel`].

use lunfa_core::{ChatId, ChatKind, ChatSummary};
use qtbridge::QModelItem;

use crate::format::{self, Clock};
use crate::models::ModelOp;

/// One chat-list row, as QML draws it. Each field is a role.
#[derive(Debug, Clone, Default, PartialEq, Eq, QModelItem)]
pub(crate) struct ChatRow {
    /// The chat id, echoed back to `hub.openChat`. (QML reserves `id`.)
    pub(crate) key: String,
    pub(crate) title: String,
    /// The last message, one line; empty for an empty chat.
    pub(crate) preview: String,
    /// `14:05`, `Yesterday`, `Thu` or `28/11/26`.
    pub(crate) time: String,
    pub(crate) unread: i32,
    /// The unread badge: empty for none, the count, or "999+".
    pub(crate) badge: String,
    /// Avatar letters.
    pub(crate) initials: String,
    /// Avatar colour, an index into QML's `Theme.tints`.
    pub(crate) tint: i32,
    /// `direct`, `group` or `note_to_self`.
    pub(crate) kind: String,
    /// Muted on one of the account's devices: a grey badge and a mute mark (#70).
    pub(crate) muted: bool,
    /// Someone we never accepted wrote first (#208): a "Message request" tag.
    pub(crate) request: bool,
    /// We blocked them (#208).
    pub(crate) blocked: bool,
    /// Imported from Telegram, only in Lunfa (#87): a "Telegram" mark, read only.
    pub(crate) imported: bool,
    /// Who is typing, in place of the preview: "typing…", "Ana is typing…"; "" for
    /// nobody (#37).
    pub(crate) typing: String,
}

/// The wire name of a chat kind.
pub(crate) fn kind_name(kind: ChatKind) -> &'static str {
    match kind {
        ChatKind::Direct => "direct",
        ChatKind::Group => "group",
        ChatKind::NoteToSelf => "note_to_self",
    }
}

fn row(clock: &dyn Clock, chat: &ChatSummary) -> ChatRow {
    let initials = match chat.kind {
        // QML draws a bookmark-like mark for Note to Self; the letters are a fallback.
        ChatKind::NoteToSelf => String::from("NS"),
        ChatKind::Direct | ChatKind::Group => format::initials(&chat.title),
    };
    ChatRow {
        key: chat.id.as_str().to_owned(),
        title: chat.title.clone(),
        preview: chat.last_message_preview.clone().unwrap_or_default(),
        time: if chat.last_activity_ms == 0 {
            String::new()
        } else {
            format::list_time(clock, chat.last_activity_ms)
        },
        unread: i32::try_from(chat.unread_count).unwrap_or(i32::MAX),
        badge: format::unread_badge(chat.unread_count),
        initials,
        tint: format::tint(chat.id.as_str()),
        kind: kind_name(chat.kind).to_owned(),
        muted: chat.is_muted(clock.now_ms()),
        request: chat.request,
        blocked: chat.blocked,
        imported: chat.local_only,
        typing: String::new(),
    }
}

/// Most recent first; the id breaks ties so the order is stable.
fn comes_before(a: &ChatSummary, b: &ChatSummary) -> bool {
    (b.last_activity_ms, &a.id) < (a.last_activity_ms, &b.id)
}

/// The chat list's state.
///
/// With a filter (type-to-search, #41) the model shows only the chats whose title matches,
/// in the same order. Every change then resets the model to the matching rows: the list is
/// short, and it keeps the index arithmetic in one place.
///
/// While the mouse is over the list ([`ChatList::hold`], #41's "no reordering under the
/// mouse", as Telegram Desktop does), nothing moves: a chat that changes keeps its row and a
/// new chat goes to the bottom. Leaving sorts the list again.
#[derive(Debug, Default)]
pub(crate) struct ChatList {
    /// Sorted with [`comes_before`], except while held; with no filter, the rows match the
    /// model's.
    entries: Vec<(ChatSummary, ChatRow)>,
    /// The search text, folded ([`fold`]); empty for none.
    filter: String,
    /// The mouse is over the list: keep every row where it is.
    held: bool,
    /// The typing line of each chat someone types in (see [`ChatRow::typing`]).
    typing: std::collections::HashMap<ChatId, String>,
}

/// `chat`'s row, with its typing line.
fn row_with(
    clock: &dyn Clock,
    typing: &std::collections::HashMap<ChatId, String>,
    chat: &ChatSummary,
) -> ChatRow {
    ChatRow {
        typing: typing.get(&chat.id).cloned().unwrap_or_default(),
        ..row(clock, chat)
    }
}

/// Lower case, without accents, so "martin" finds "Martín". Only the Latin accents;
/// anything else is compared as it is.
pub(crate) fn fold(text: &str) -> String {
    text.chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'á' | 'à' | 'â' | 'ä' | 'ã' | 'å' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'í' | 'ì' | 'î' | 'ï' => 'i',
            'ó' | 'ò' | 'ô' | 'ö' | 'õ' => 'o',
            'ú' | 'ù' | 'û' | 'ü' => 'u',
            'ñ' => 'n',
            'ç' => 'c',
            other => other,
        })
        .collect()
}

impl ChatList {
    /// Replaces the whole list.
    pub(crate) fn replace(
        &mut self,
        clock: &dyn Clock,
        mut chats: Vec<ChatSummary>,
    ) -> Vec<ModelOp<ChatRow>> {
        chats.sort_by(|a, b| {
            b.last_activity_ms
                .cmp(&a.last_activity_ms)
                .then_with(|| a.id.cmp(&b.id))
        });
        chats.dedup_by(|a, b| a.id == b.id);
        self.entries = chats
            .into_iter()
            .map(|chat| {
                let row = row_with(clock, &self.typing, &chat);
                (chat, row)
            })
            .collect();
        vec![self.reset()]
    }

    /// Shows only the chats whose title contains `text` (ignoring case and accents); all of
    /// them for "". Returns the model change, or nothing when the filter didn't change.
    pub(crate) fn set_filter(&mut self, text: &str) -> Vec<ModelOp<ChatRow>> {
        let folded = fold(text.trim());
        if folded == self.filter {
            return Vec::new();
        }
        self.filter = folded;
        vec![self.reset()]
    }

    fn shown(&self, chat: &ChatSummary) -> bool {
        self.filter.is_empty() || fold(&chat.title).contains(&self.filter)
    }

    /// The model, all at once: the rows shown.
    fn reset(&self) -> ModelOp<ChatRow> {
        ModelOp::Reset(
            self.entries
                .iter()
                .filter(|(c, _)| self.shown(c))
                .map(|(_, row)| row.clone())
                .collect(),
        )
    }

    /// With a filter, any change is a reset to the rows shown.
    fn filtered(&self, ops: Vec<ModelOp<ChatRow>>) -> Vec<ModelOp<ChatRow>> {
        if self.filter.is_empty() || ops.is_empty() {
            ops
        } else {
            vec![self.reset()]
        }
    }

    /// Adds or changes one chat, moving it to its place.
    pub(crate) fn upsert(&mut self, clock: &dyn Clock, chat: ChatSummary) -> Vec<ModelOp<ChatRow>> {
        let ops = self.upsert_all(clock, chat);
        self.filtered(ops)
    }

    fn upsert_all(&mut self, clock: &dyn Clock, chat: ChatSummary) -> Vec<ModelOp<ChatRow>> {
        let new_row = row_with(clock, &self.typing, &chat);
        let mut ops = Vec::new();
        if let Some(old) = self.entries.iter().position(|(c, _)| c.id == chat.id) {
            let target = if self.held {
                old
            } else {
                self.target_index(&chat, Some(old))
            };
            if target == old {
                if let Some(entry) = self.entries.get_mut(old) {
                    let changed = entry.1 != new_row;
                    *entry = (chat, new_row.clone());
                    if changed {
                        ops.push(ModelOp::Set(old, new_row));
                    }
                }
                return ops;
            }
            self.entries.remove(old);
            ops.push(ModelOp::Remove(old));
        }
        let target = if self.held {
            self.entries.len()
        } else {
            self.target_index(&chat, None)
        };
        self.entries.insert(target, (chat, new_row.clone()));
        ops.push(ModelOp::Insert(target, new_row));
        ops
    }

    /// Drops chat `id` (deleted, #208).
    pub(crate) fn remove(&mut self, id: &ChatId) -> Vec<ModelOp<ChatRow>> {
        let Some(index) = self.entries.iter().position(|(c, _)| &c.id == id) else {
            return Vec::new();
        };
        self.entries.remove(index);
        self.filtered(vec![ModelOp::Remove(index)])
    }

    /// Holds the rows where they are (`true`: the mouse is over the list) or lets them go
    /// (`false`): then every chat that should have moved moves, one row at a time, so the
    /// list animates instead of resetting.
    pub(crate) fn hold(&mut self, held: bool) -> Vec<ModelOp<ChatRow>> {
        if held == self.held {
            return Vec::new();
        }
        self.held = held;
        if held {
            return Vec::new();
        }
        let mut ops = Vec::new();
        for place in 0..self.entries.len() {
            // The chat that belongs at `place`: the first, in order, of those not placed.
            let Some(first) = (place..self.entries.len()).reduce(|best, i| {
                match (self.entries.get(i), self.entries.get(best)) {
                    (Some((c, _)), Some((b, _))) if comes_before(c, b) => i,
                    _ => best,
                }
            }) else {
                break;
            };
            if first != place {
                let entry = self.entries.remove(first);
                ops.push(ModelOp::Remove(first));
                ops.push(ModelOp::Insert(place, entry.1.clone()));
                self.entries.insert(place, entry);
            }
        }
        self.filtered(ops)
    }

    /// Where `chat` belongs, ignoring the entry at `skip` (its old place).
    fn target_index(&self, chat: &ChatSummary, skip: Option<usize>) -> usize {
        self.entries
            .iter()
            .enumerate()
            .filter(|(i, (c, _))| Some(*i) != skip && comes_before(c, chat))
            .count()
    }

    /// Shows `line` ("Ana is typing…") in place of `chat`'s preview; "" goes back to the
    /// preview. Only that row changes, and it doesn't move.
    pub(crate) fn set_typing(
        &mut self,
        clock: &dyn Clock,
        chat: &ChatId,
        line: &str,
    ) -> Vec<ModelOp<ChatRow>> {
        if line.is_empty() {
            self.typing.remove(chat);
        } else {
            self.typing.insert(chat.clone(), line.to_owned());
        }
        let Some(summary) = self.get(chat).cloned() else {
            return Vec::new();
        };
        let ops = self.upsert_all(clock, summary);
        self.filtered(ops)
    }

    /// Re-labels the times ("14:05" becomes "Yesterday" after midnight).
    pub(crate) fn relabel(&mut self, clock: &dyn Clock) -> Vec<ModelOp<ChatRow>> {
        let ops = self.relabel_all(clock);
        self.filtered(ops)
    }

    fn relabel_all(&mut self, clock: &dyn Clock) -> Vec<ModelOp<ChatRow>> {
        let mut ops = Vec::new();
        for (index, (chat, old)) in self.entries.iter_mut().enumerate() {
            let new = row_with(clock, &self.typing, chat);
            if *old != new {
                *old = new.clone();
                ops.push(ModelOp::Set(index, new));
            }
        }
        ops
    }

    /// A chat's summary, if it is in the list.
    pub(crate) fn get(&self, id: &ChatId) -> Option<&ChatSummary> {
        self.entries.iter().map(|(c, _)| c).find(|c| &c.id == id)
    }

    /// The ids of the chats shown, in list order.
    pub(crate) fn ids(&self) -> Vec<ChatId> {
        self.entries
            .iter()
            .filter(|(c, _)| self.shown(c))
            .map(|(c, _)| c.id.clone())
            .collect()
    }

    /// Every chat's id, shown or not.
    pub(crate) fn all_ids(&self) -> Vec<ChatId> {
        self.entries.iter().map(|(c, _)| c.id.clone()).collect()
    }

    /// How many chats there are.
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    /// Unread messages across every chat, for the tray; muted chats only with
    /// `include_muted`. Each chat's count is capped by the core, so this is a floor once
    /// one is.
    pub(crate) fn unread_total(&self, include_muted: bool) -> u32 {
        self.entries
            .iter()
            .filter(|(_, r)| include_muted || !r.muted)
            .fold(0, |sum, (c, _)| sum.saturating_add(c.unread_count))
    }

    /// Chats with something unread, for the tray when it counts chats; muted chats only
    /// with `include_muted`.
    pub(crate) fn unread_chats(&self, include_muted: bool) -> u32 {
        let count = self
            .entries
            .iter()
            .filter(|(c, r)| c.unread_count > 0 && (include_muted || !r.muted))
            .count();
        u32::try_from(count).unwrap_or(u32::MAX)
    }

    /// The rows, as the model should hold them.
    pub(crate) fn rows(&self) -> Vec<ChatRow> {
        self.entries
            .iter()
            .filter(|(c, _)| self.shown(c))
            .map(|(_, r)| r.clone())
            .collect()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::format::tests::{CLOCK, DAY, HOUR, NOW};

    pub(crate) fn chat(id: &str, title: &str, activity: u64) -> ChatSummary {
        ChatSummary {
            id: ChatId::try_from(id).unwrap(),
            kind: ChatKind::Direct,
            title: title.to_owned(),
            last_message_preview: Some(format!("last in {title}")),
            last_activity_ms: activity,
            unread_count: 0,
            muted_until_ms: None,
            draft: None,
            scroll_anchor: None,
            request: false,
            blocked: false,
            expire_timer_s: None,
            send_blocked: None,
            local_only: false,
        }
    }

    /// Plays ops onto a plain Vec, as the model would.
    pub(crate) fn play<T: Clone>(rows: &mut Vec<T>, ops: Vec<ModelOp<T>>) {
        for op in ops {
            match op {
                ModelOp::Reset(new) => *rows = new,
                ModelOp::Insert(i, row) => {
                    assert!(i <= rows.len(), "insert at {i} into {}", rows.len());
                    rows.insert(i, row);
                }
                ModelOp::Set(i, row) => *rows.get_mut(i).expect("set in range") = row,
                ModelOp::Remove(i) => {
                    assert!(i < rows.len(), "remove {i} from {}", rows.len());
                    rows.remove(i);
                }
            }
        }
    }

    fn titles(rows: &[ChatRow]) -> Vec<&str> {
        rows.iter().map(|r| r.title.as_str()).collect()
    }

    #[test]
    fn a_filter_shows_matching_titles_ignoring_case_and_accents() {
        let mut list = ChatList::default();
        let mut model = Vec::new();
        play(
            &mut model,
            list.replace(
                &CLOCK,
                vec![
                    chat("a", "Martín", NOW),
                    chat("b", "Asado del domingo", NOW - HOUR),
                    chat("c", "MARTINA", NOW - DAY),
                ],
            ),
        );
        play(&mut model, list.set_filter(" martin "));
        assert_eq!(titles(&model), ["Martín", "MARTINA"]);
        assert_eq!(list.ids().len(), 2, "navigation follows what's shown");
        assert!(
            list.set_filter("MARTÍN").is_empty(),
            "the same filter changes nothing"
        );
        // A change while filtering keeps the model to the matches, in order.
        play(
            &mut model,
            list.upsert(&CLOCK, chat("c", "MARTINA", NOW + HOUR)),
        );
        assert_eq!(titles(&model), ["MARTINA", "Martín"]);
        play(
            &mut model,
            list.upsert(&CLOCK, chat("d", "Sofía", NOW + DAY)),
        );
        assert_eq!(
            titles(&model),
            ["MARTINA", "Martín"],
            "a new chat that doesn't match"
        );
        assert_eq!(model, list.rows());
        play(&mut model, list.set_filter(""));
        assert_eq!(model.len(), 4);
        assert_eq!(list.all_ids().len(), 4);
    }

    #[test]
    fn replace_sorts_most_recent_first_and_fills_rows() {
        let mut list = ChatList::default();
        let mut model = Vec::new();
        let mut group = chat("chat-g", "asado del sábado", NOW - DAY);
        group.kind = ChatKind::Group;
        group.unread_count = 3;
        play(
            &mut model,
            list.replace(
                &CLOCK,
                vec![
                    chat("chat-a", "Ana", NOW - 2 * DAY),
                    group,
                    chat("chat-b", "Beto", NOW - HOUR),
                ],
            ),
        );
        assert_eq!(titles(&model), ["Beto", "asado del sábado", "Ana"]);
        let g = &model[1];
        assert_eq!(
            (g.time.as_str(), g.unread, g.badge.as_str(), g.kind.as_str()),
            ("Yesterday", 3, "3", "group")
        );
        assert_eq!(g.initials, "AD");
        assert_eq!(model[0].time, "12:00");
        assert_eq!(model, list.rows());
    }

    #[test]
    fn a_new_message_moves_the_chat_to_the_top() {
        let mut list = ChatList::default();
        let mut model = Vec::new();
        play(
            &mut model,
            list.replace(
                &CLOCK,
                vec![
                    chat("chat-a", "Ana", NOW - 3 * HOUR),
                    chat("chat-b", "Beto", NOW - 2 * HOUR),
                    chat("chat-c", "Caro", NOW - HOUR),
                ],
            ),
        );
        let mut ana = chat("chat-a", "Ana", NOW);
        ana.last_message_preview = Some("hola".into());
        ana.unread_count = 1;
        let ops = list.upsert(&CLOCK, ana);
        assert_eq!(ops.len(), 2, "one remove, one insert: {ops:?}");
        play(&mut model, ops);
        assert_eq!(titles(&model), ["Ana", "Caro", "Beto"]);
        assert_eq!((model[0].preview.as_str(), model[0].unread), ("hola", 1));
        assert_eq!(model, list.rows());
    }

    #[test]
    fn a_change_in_place_is_one_set_and_no_change_is_nothing() {
        let mut list = ChatList::default();
        let mut model = Vec::new();
        play(
            &mut model,
            list.replace(
                &CLOCK,
                vec![
                    chat("chat-a", "Ana", NOW),
                    chat("chat-b", "Beto", NOW - HOUR),
                ],
            ),
        );
        let mut ana = chat("chat-a", "Ana", NOW);
        assert!(list.upsert(&CLOCK, ana.clone()).is_empty());
        ana.unread_count = 2;
        let ops = list.upsert(&CLOCK, ana);
        assert!(matches!(ops.as_slice(), [ModelOp::Set(0, _)]), "{ops:?}");
        play(&mut model, ops);
        assert_eq!(model, list.rows());
    }

    #[test]
    fn an_unknown_chat_is_inserted_in_order() {
        let mut list = ChatList::default();
        let mut model = Vec::new();
        play(
            &mut model,
            list.replace(
                &CLOCK,
                vec![
                    chat("chat-a", "Ana", NOW),
                    chat("chat-c", "Caro", NOW - 2 * HOUR),
                ],
            ),
        );
        play(
            &mut model,
            list.upsert(&CLOCK, chat("chat-b", "Beto", NOW - HOUR)),
        );
        assert_eq!(titles(&model), ["Ana", "Beto", "Caro"]);
        assert_eq!(model, list.rows());
    }

    #[test]
    fn relabel_changes_only_rows_whose_time_text_changed() {
        let mut list = ChatList::default();
        play(
            &mut Vec::new(),
            list.replace(
                &CLOCK,
                vec![
                    chat("chat-a", "Ana", NOW - HOUR),
                    chat("chat-b", "Beto", NOW - 30 * DAY),
                ],
            ),
        );
        let tomorrow = crate::format::tests::FixedClock {
            now_ms: NOW + DAY,
            ..CLOCK
        };
        let ops = list.relabel(&tomorrow);
        assert!(
            matches!(ops.as_slice(), [ModelOp::Set(0, r)] if r.time == "Yesterday"),
            "{ops:?}"
        );
    }

    #[test]
    fn nothing_moves_while_the_mouse_is_over_the_list() {
        let mut list = ChatList::default();
        let mut model = Vec::new();
        play(
            &mut model,
            list.replace(
                &CLOCK,
                vec![
                    chat("a", "Ana", NOW - HOUR),
                    chat("b", "Beto", NOW - 2 * HOUR),
                    chat("c", "Caro", NOW - 3 * HOUR),
                ],
            ),
        );
        assert!(list.hold(true).is_empty());
        // Caro writes: her row changes where it is.
        play(&mut model, list.upsert(&CLOCK, chat("c", "Caro", NOW)));
        // A new chat goes to the bottom for now.
        play(
            &mut model,
            list.upsert(&CLOCK, chat("d", "Dani", NOW - 60_000)),
        );
        assert_eq!(titles(&model), ["Ana", "Beto", "Caro", "Dani"]);
        assert_eq!(
            model.get(2).map(|r| r.time.clone()),
            Some(format::list_time(&CLOCK, NOW))
        );
        // The mouse leaves: each chat moves to its place, row by row (no reset).
        let ops = list.hold(false);
        assert!(
            ops.iter().all(|op| !matches!(op, ModelOp::Reset(_))),
            "{ops:?}"
        );
        play(&mut model, ops);
        assert_eq!(titles(&model), ["Caro", "Dani", "Ana", "Beto"]);
        assert_eq!(titles(&list.rows()), titles(&model));
        // Sorted again: the next message moves its chat at once.
        play(&mut model, list.upsert(&CLOCK, chat("b", "Beto", NOW + 1)));
        assert_eq!(titles(&model), ["Beto", "Caro", "Dani", "Ana"]);
        assert!(list.hold(false).is_empty(), "already let go");
    }
}
