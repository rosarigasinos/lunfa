//! Find in this chat (#42): a bar in the chat's header searches only the open chat, and
//! Enter / Shift+Enter (or ↑ / ↓) step through the hits, newest first, opening the
//! timeline at each one. It's the chat-list search narrowed to one chat, kept apart from
//! it so both can be open at once.

use lunfa_core::SearchHit;

use super::*;
use crate::searching::worth_searching;

/// One page of hits: stepping past it asks for the next.
const PAGE: u32 = 50;

/// The find as it stands.
#[derive(Debug, Default)]
pub(super) struct Find {
    query: String,
    /// The chat it searched, so a late answer for another chat is dropped.
    chat: Option<ChatId>,
    /// The request whose answer counts.
    latest: Option<RequestId>,
    pub(super) hits: Vec<SearchHit>,
    pub(super) next: Option<String>,
    /// The hit shown, 0 = the newest.
    current: Option<usize>,
    busy: bool,
    /// Stepping older ran past the loaded hits: move on when the next page comes.
    step_on_answer: bool,
}

/// QML's debounce fired: find `query` in the open chat and show the newest hit.
pub(super) fn find_in_chat(hub: &mut UiHub, query: String) {
    let query = query.trim().to_owned();
    let chat = hub.timeline.chat().cloned();
    if query == hub.find.query && chat == hub.find.chat {
        return;
    }
    hub.find = Find {
        query,
        chat,
        ..Find::default()
    };
    if worth_searching(&hub.find.query) && hub.find.chat.is_some() {
        hub.find.busy = true;
        hub.send_find(None);
    }
    hub.sync_find();
}

/// Steps to the next older hit, or back to a newer one.
pub(super) fn find_step(hub: &mut UiHub, older: bool) {
    let Some(current) = hub.find.current else {
        return;
    };
    let target = if older {
        current + 1
    } else {
        let Some(newer) = current.checked_sub(1) else {
            return;
        };
        newer
    };
    if target < hub.find.hits.len() {
        hub.show_find_hit(target);
    } else if let Some(next) = hub.find.next.clone()
        && !hub.find.busy
    {
        hub.find.busy = true;
        hub.find.step_on_answer = true;
        hub.send_find(Some(next));
        hub.sync_find();
    }
}

/// The shown hit's whole text as rich text, escaped, with the words that match marked:
/// "" for any other message (QML then draws it as usual).
pub(super) fn find_styled(hub: &UiHub, key: &str) -> String {
    if key.is_empty() || key != hub.find_key {
        return String::new();
    }
    let Some(message) = MessageId::try_from(key.to_owned())
        .ok()
        .and_then(|id| hub.timeline.find(&id))
    else {
        return String::new();
    };
    if message.extras.deleted || message.extras.kind != lunfa_core::MessageKind::Text {
        return String::new();
    }
    let text = crate::timeline::plain_text(message);
    let spans = lunfa_core::match_spans(&text, &hub.find.query);
    if spans.is_empty() {
        return String::new();
    }
    marked(&text, &spans)
}

/// `text` as rich text: everything escaped, line breaks kept, each `[start, length]`
/// (chars) on the find highlight. Rich rather than styled text, for the background.
fn marked(text: &str, spans: &[[u32; 2]]) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut on = vec![false; chars.len()];
    for [start, len] in spans {
        let (Ok(start), Ok(len)) = (usize::try_from(*start), usize::try_from(*len)) else {
            continue;
        };
        let end = start.saturating_add(len).min(chars.len());
        for b in on.iter_mut().take(end).skip(start) {
            *b = true;
        }
    }
    let mut out = String::with_capacity(text.len() + 64);
    let mut run = String::new();
    let mut lit = false;
    let flush = |out: &mut String, run: &mut String, lit: bool| {
        if run.is_empty() {
            return;
        }
        let body = crate::timeline::escape(run).replace('\n', "<br>");
        if lit {
            out.push_str(&format!("<span style=\"{FIND_MARK}\">{body}</span>"));
        } else {
            out.push_str(&body);
        }
        run.clear();
    };
    for (c, b) in chars.iter().zip(on) {
        if b != lit {
            flush(&mut out, &mut run, lit);
            lit = b;
        }
        run.push(*c);
    }
    flush(&mut out, &mut run, lit);
    out
}

/// The find highlight: a yellow marker under dark text, readable in both themes.
const FIND_MARK: &str = "background-color:#ffd54f; color:#1b1b1b;";

/// The bar closed (Esc, ✕, or another chat opened).
pub(super) fn close_find(hub: &mut UiHub) {
    hub.find = Find::default();
    hub.sync_find();
}

impl UiHub {
    fn send_find(&mut self, before: Option<String>) {
        let (Some(account), Some(chat)) = (self.account.clone(), self.find.chat.clone()) else {
            return;
        };
        let request_id = self.request_id();
        self.find.latest = Some(request_id);
        self.pending.insert(request_id, Pending::Find);
        self.submit(Command::Search {
            request_id,
            query: self.find.query.clone(),
            account: Some(account),
            chat: Some(chat),
            sender: None,
            kind: None,
            from_ms: None,
            to_ms: None,
            before,
            limit: PAGE,
        });
    }

    /// The core answered a find: the first page shows the newest hit; a later one moves
    /// on if the person stepped past the end.
    pub(super) fn find_results(
        &mut self,
        request_id: RequestId,
        messages: Vec<SearchHit>,
        next: Option<String>,
    ) {
        self.pending.remove(&request_id);
        if self.find.latest != Some(request_id) {
            return;
        }
        let first = self.find.hits.is_empty();
        let had = self.find.hits.len();
        self.find.busy = false;
        self.find.hits.extend(
            messages
                .into_iter()
                .filter(|h| Some(&h.chat) == self.find.chat.as_ref()),
        );
        self.find.next = next;
        let step = std::mem::take(&mut self.find.step_on_answer);
        if first && !self.find.hits.is_empty() {
            self.show_find_hit(0);
        } else if step && self.find.hits.len() > had {
            self.show_find_hit(had);
        } else {
            self.sync_find();
        }
    }

    /// A find failed: the bar says "No results".
    pub(super) fn find_failed(&mut self, request_id: Option<RequestId>) {
        if request_id.is_some() && request_id == self.find.latest {
            self.find.busy = false;
            self.find.next = None;
            self.find.step_on_answer = false;
            self.sync_find();
        }
    }

    fn show_find_hit(&mut self, index: usize) {
        let Some(hit) = self.find.hits.get(index) else {
            return;
        };
        let message = hit.message.as_str().to_owned();
        self.find.current = Some(index);
        self.sync_find();
        if self.timeline.chat() == self.find.chat.as_ref() {
            self.jump_to_message(message);
        }
    }

    pub(super) fn sync_find(&mut self) {
        let find = &self.find;
        let state = if !worth_searching(&find.query) {
            ""
        } else if find.busy && find.hits.is_empty() {
            "searching"
        } else if find.hits.is_empty() {
            "none"
        } else {
            "found"
        };
        // "3 of 12"; "3 of 50+" while more pages wait.
        let position = match find.current {
            Some(i) if !find.hits.is_empty() => format!(
                "{} of {}{}",
                i + 1,
                find.hits.len(),
                if find.next.is_some() { "+" } else { "" }
            ),
            _ => String::new(),
        };
        let older = find
            .current
            .is_some_and(|i| i + 1 < find.hits.len() || find.next.is_some());
        let newer = find.current.is_some_and(|i| i > 0);
        let key = find
            .current
            .and_then(|i| find.hits.get(i))
            .map(|h| h.message.as_str().to_owned())
            .unwrap_or_default();
        if self.find_state != state
            || self.find_position != position
            || self.find_older != older
            || self.find_newer != newer
            || self.find_key != key
        {
            self.find_key = key;
            state.clone_into(&mut self.find_state);
            self.find_position = position;
            self.find_older = older;
            self.find_newer = newer;
            self.find_changed();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_match_is_marked_and_everything_else_escaped() {
        assert_eq!(
            marked("<b>Lago</b>\nok", &[[3, 4]]),
            format!("&lt;b&gt;<span style=\"{FIND_MARK}\">Lago</span>&lt;/b&gt;<br>ok")
        );
        assert_eq!(
            marked("hola", &[[2, 99]]),
            format!("ho<span style=\"{FIND_MARK}\">la</span>")
        );
        assert_eq!(marked("hola", &[[9, 1]]), "hola");
    }
}
