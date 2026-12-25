//! Message search (#42). Typing in the chat-list search still filters chat names at once;
//! from two letters on, QML also asks here (debounced), and the hits show under the
//! chats: every account's messages, newest first, a page at a time. A hit opens its chat
//! at that message, switching account if needed.

use lunfa_core::{SearchHit, SearchKind};

use super::*;
use crate::searching::{highlighted, worth_searching};

/// One page's size: enough to fill the list, small enough to answer fast.
const PAGE: u32 = 50;

/// The search as it stands.
#[derive(Debug, Default)]
pub(super) struct Search {
    query: String,
    kind: Option<SearchKind>,
    /// The request whose answer counts; older ones are dropped.
    latest: Option<RequestId>,
    pub(super) hits: Vec<SearchHit>,
    next: Option<String>,
    /// The first page is out: "searching…".
    busy: bool,
}

/// One hit as QML draws it.
#[derive(serde::Serialize)]
struct HitJson<'a> {
    chat: &'a str,
    /// The account it's in, when that isn't the shown one: "" otherwise.
    account: String,
    when: String,
    /// StyledText, escaped: "Who: " and the snippet with its matches in bold.
    snippet: String,
}

fn kind_from(name: &str) -> Option<SearchKind> {
    match name {
        "media" => Some(SearchKind::Media),
        "files" => Some(SearchKind::Files),
        "links" => Some(SearchKind::Links),
        "voice" => Some(SearchKind::Voice),
        _ => None,
    }
}

/// QML's debounce fired: search for `query` (and `kind`: "", media, files, links,
/// voice) from the first page.
pub(super) fn search_messages(hub: &mut UiHub, query: String, kind: String) {
    let query = query.trim().to_owned();
    let kind = kind_from(&kind);
    if query == hub.search.query && kind == hub.search.kind && hub.search.latest.is_some() {
        return;
    }
    hub.search = Search {
        query,
        kind,
        ..Search::default()
    };
    if worth_searching(&hub.search.query) || hub.search.kind.is_some() {
        hub.search.busy = true;
        hub.send_search(None);
    }
    hub.sync_search();
}

/// The list reached its end: the next page, if there is one.
pub(super) fn search_more(hub: &mut UiHub) {
    if hub.search.busy
        || hub
            .search
            .latest
            .is_some_and(|id| hub.pending.contains_key(&id))
    {
        return;
    }
    if let Some(next) = hub.search.next.clone() {
        hub.send_search(Some(next));
    }
}

/// A hit was clicked: its chat opens at the message.
pub(super) fn open_search_hit(hub: &mut UiHub, index: i32) {
    let Some(hit) = usize::try_from(index)
        .ok()
        .and_then(|i| hub.search.hits.get(i))
        .cloned()
    else {
        return;
    };
    if hub.account.as_ref() != Some(&hit.account) {
        hub.use_account(Some(hit.account.clone()));
    }
    if hub.timeline.chat() == Some(&hit.chat) {
        hub.jump_to_message(hit.message.as_str().to_owned());
    } else {
        hub.open_at = Some((hit.chat.clone(), hit.message.clone()));
        hub.open_chat(hit.chat.as_str().to_owned());
    }
}

impl UiHub {
    fn send_search(&mut self, before: Option<String>) {
        let request_id = self.request_id();
        self.search.latest = Some(request_id);
        self.pending.insert(request_id, Pending::Search);
        self.submit(Command::Search {
            request_id,
            query: self.search.query.clone(),
            account: None,
            chat: None,
            sender: None,
            kind: self.search.kind,
            from_ms: None,
            to_ms: None,
            before,
            limit: PAGE,
        });
    }

    /// The core answered a search: only the latest counts.
    pub(super) fn search_results(
        &mut self,
        request_id: RequestId,
        messages: Vec<SearchHit>,
        next: Option<String>,
    ) {
        self.pending.remove(&request_id);
        if self.search.latest != Some(request_id) {
            return;
        }
        self.search.busy = false;
        self.search.hits.extend(messages);
        self.search.next = next;
        self.sync_search();
    }

    /// A search failed: the list says so in place of hits.
    pub(super) fn search_failed(&mut self, request_id: Option<RequestId>) {
        if request_id.is_some() && request_id == self.search.latest {
            self.search.busy = false;
            self.search.next = None;
            self.sync_search();
        }
    }

    pub(super) fn sync_search(&mut self) {
        let json: Vec<HitJson<'_>> = self
            .search
            .hits
            .iter()
            .map(|h| {
                let who = if h.from_me {
                    Some("You")
                } else {
                    // In a one-to-one chat the title already says who.
                    h.sender_name
                        .as_deref()
                        .filter(|n| !n.is_empty() && *n != h.chat_title)
                };
                let spans: Vec<(usize, usize)> = h
                    .highlights
                    .iter()
                    .filter_map(|[s, l]| {
                        Some((usize::try_from(*s).ok()?, usize::try_from(*l).ok()?))
                    })
                    .collect();
                let text = highlighted(&h.snippet, &spans);
                HitJson {
                    chat: &h.chat_title,
                    account: if self.account.as_ref() == Some(&h.account) {
                        String::new()
                    } else {
                        self.account_label(&h.account).unwrap_or_default()
                    },
                    when: format::list_time(&*self.clock, h.sent_at_ms),
                    snippet: match who {
                        Some(who) => format!("{}: {text}", crate::timeline::escape(who)),
                        None => text,
                    },
                }
            })
            .collect();
        let json = serde_json::to_string(&json).unwrap_or_else(|_| String::from("[]"));
        let active = worth_searching(&self.search.query) || self.search.kind.is_some();
        let state = match (active, self.search.busy, self.search.hits.is_empty()) {
            (false, _, _) => "",
            (true, true, _) => "searching",
            (true, false, true) => "none",
            (true, false, false) => "found",
        };
        let more = self.search.next.is_some();
        if self.search_hits != json || self.search_state != state || self.search_more != more {
            self.search_hits = json;
            state.clone_into(&mut self.search_state);
            self.search_more = more;
            self.search_changed();
        }
    }
}
