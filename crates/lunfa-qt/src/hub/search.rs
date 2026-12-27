//! Message search (#42). Typing in the chat-list search still filters chat names at once;
//! from two letters on, QML also asks here (debounced), and the hits show under the
//! chats: every account's messages, newest first, a page at a time. A hit opens its chat
//! at that message, switching account if needed.
//!
//! Two filters narrow it further and stay while the words change: messages from one
//! person (their direct chat, in the shown account only) and a time range. Either
//! alone is a search too: "everything Ana sent last week". With two or more accounts a
//! third keeps one account's messages.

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
    filters: Filters,
}

/// What narrows the search besides its words and kind; it stays as the words change.
#[derive(Debug, Default, Clone)]
struct Filters {
    /// Only messages from this person (their direct chat in the shown account), and
    /// the name the chip shows.
    sender: Option<(ChatId, String)>,
    /// Only this time range: an id from [`DATE_RANGES`].
    dates: Option<&'static str>,
    /// Only this account's messages (with two or more).
    account: Option<AccountId>,
}

impl Filters {
    fn any(&self) -> bool {
        self.sender.is_some() || self.dates.is_some() || self.account.is_some()
    }
}

/// The time ranges the date chip offers (SearchResults.qml names them): (id, from days
/// ago, to days ago).
const DATE_RANGES: &[(&str, Option<u64>, Option<u64>)] = &[
    ("week", Some(7), None),
    ("month", Some(30), None),
    ("year", Some(365), None),
    ("older", None, Some(365)),
];

const DAY_MS: u64 = 24 * 60 * 60 * 1000;

/// One person the "From…" picker offers.
#[derive(serde::Serialize)]
struct PersonJson<'a> {
    chat: &'a str,
    title: &'a str,
    initials: String,
    tint: i32,
}

/// The most people the "From…" picker lists at once.
const PEOPLE_MAX: usize = 8;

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
    let filters = std::mem::take(&mut hub.search.filters);
    restart(hub, query, kind, filters);
}

/// A new search from the first page, with these words and filters.
fn restart(hub: &mut UiHub, query: String, kind: Option<SearchKind>, filters: Filters) {
    hub.search = Search {
        query,
        kind,
        filters,
        ..Search::default()
    };
    if hub.search.active() {
        hub.search.busy = true;
        hub.send_search(None);
    }
    hub.sync_search();
}

/// Same words, new filters.
fn refilter(hub: &mut UiHub, filters: Filters) {
    let query = std::mem::take(&mut hub.search.query);
    let kind = hub.search.kind;
    restart(hub, query, kind, filters);
}

/// The "From…" picker chose `chat` (a direct chat in the account searched); "" clears
/// it.
pub(super) fn set_search_sender(hub: &mut UiHub, chat: &str) {
    let sender = ChatId::try_from(chat.to_owned()).ok().and_then(|id| {
        let chat = scope_chats(hub)?.get(&id).filter(|c| is_person(c))?;
        let title = chat.title.clone();
        Some((id, title))
    });
    if chat.is_empty() || sender.is_some() {
        let mut filters = hub.search.filters.clone();
        filters.sender = sender;
        refilter(hub, filters);
    }
}

/// The account a "From" person belongs to: the account chip's, else the shown one.
fn scope_account(hub: &UiHub) -> Option<&AccountId> {
    hub.search.filters.account.as_ref().or(hub.account.as_ref())
}

/// That account's chat list, where the "From…" people come from.
fn scope_chats(hub: &UiHub) -> Option<&crate::chats::ChatList> {
    match scope_account(hub) {
        Some(account) if Some(account) != hub.account.as_ref() => hub.others.get(account),
        _ => Some(&hub.chats),
    }
}

/// The date chip chose a range (an id of [`DATE_RANGES`]); "" clears it.
pub(super) fn set_search_dates(hub: &mut UiHub, range: &str) {
    let dates = DATE_RANGES
        .iter()
        .find(|(id, ..)| *id == range)
        .map(|(id, ..)| *id);
    if range.is_empty() || dates.is_some() {
        let mut filters = hub.search.filters.clone();
        filters.dates = dates;
        refilter(hub, filters);
    }
}

/// The account chip chose `account` (one of the linked accounts); "" clears it.
pub(super) fn set_search_account(hub: &mut UiHub, account: &str) {
    let picked = AccountId::try_from(account.to_owned())
        .ok()
        .filter(|a| hub.account_ids.contains(a));
    if account.is_empty() || picked.is_some() {
        let mut filters = hub.search.filters.clone();
        // A person belongs to the account searched: another one drops them.
        if picked.as_ref().or(hub.account.as_ref()) != scope_account(hub) {
            filters.sender = None;
        }
        filters.account = picked;
        refilter(hub, filters);
    }
}

/// Another account is shown: with no account chip, the "From" person was the shown
/// account's, so it goes; the rest stays.
pub(super) fn drop_search_sender(hub: &mut UiHub) {
    if hub.search.filters.sender.is_some() && hub.search.filters.account.is_none() {
        let mut filters = hub.search.filters.clone();
        filters.sender = None;
        refilter(hub, filters);
    }
}

/// The account filter off if that account is gone (unlinked).
pub(super) fn drop_gone_search_account(hub: &mut UiHub) {
    if let Some(account) = &hub.search.filters.account
        && !hub.account_ids.contains(account)
    {
        let mut filters = hub.search.filters.clone();
        filters.account = None;
        // The person was that account's too.
        filters.sender = None;
        refilter(hub, filters);
    }
}

/// Every filter off (the search was cleared).
pub(super) fn clear_search_filters(hub: &mut UiHub) {
    if hub.search.filters.any() {
        refilter(hub, Filters::default());
    }
}

/// A one-to-one chat with someone (not a group, Note to Self or an import).
fn is_person(chat: &lunfa_core::ChatSummary) -> bool {
    chat.kind == ChatKind::Direct && !chat.local_only
}

/// The people whose name has `text` in it, for the "From…" picker: the searched
/// account's one-to-one chats (not Note to Self, groups or imports), most recent first.
pub(super) fn search_people(hub: &UiHub, text: &str) -> String {
    let needle = text.trim().to_lowercase();
    let Some(chats) = scope_chats(hub) else {
        return String::from("[]");
    };
    let mut people: Vec<&lunfa_core::ChatSummary> = chats
        .all_ids()
        .iter()
        .filter_map(|id| chats.get(id))
        .filter(|c| is_person(c))
        .filter(|c| needle.is_empty() || c.title.to_lowercase().contains(&needle))
        .collect();
    people.sort_by_key(|c| std::cmp::Reverse(c.last_activity_ms));
    let json: Vec<PersonJson<'_>> = people
        .into_iter()
        .take(PEOPLE_MAX)
        .map(|c| PersonJson {
            chat: c.id.as_str(),
            title: &c.title,
            initials: format::initials(&c.title),
            tint: format::tint(c.id.as_str()),
        })
        .collect();
    serde_json::to_string(&json).unwrap_or_else(|_| String::from("[]"))
}

impl Search {
    /// Anything to search for: words, a kind or a filter.
    fn active(&self) -> bool {
        worth_searching(&self.query) || self.kind.is_some() || self.filters.any()
    }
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
        let now = self.clock.now_ms();
        let (from_ms, to_ms) = self
            .search
            .filters
            .dates
            .and_then(|id| DATE_RANGES.iter().find(|(r, ..)| *r == id))
            .map_or((None, None), |(_, from, to)| {
                (
                    from.map(|d| now.saturating_sub(d * DAY_MS)),
                    to.map(|d| now.saturating_sub(d * DAY_MS)),
                )
            });
        // A person is a chat of one account: search only there then.
        let filters = &self.search.filters;
        let (account, sender) = match &filters.sender {
            Some((chat, _)) => (scope_account(self).cloned(), Some(chat.clone())),
            None => (filters.account.clone(), None),
        };
        self.submit(Command::Search {
            request_id,
            query: self.search.query.clone(),
            account,
            chat: None,
            sender,
            kind: self.search.kind,
            from_ms,
            to_ms,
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
        let active = self.search.active();
        let state = match (active, self.search.busy, self.search.hits.is_empty()) {
            (false, _, _) => "",
            (true, true, _) => "searching",
            (true, false, true) => "none",
            (true, false, false) => "found",
        };
        let more = self.search.next.is_some();
        let filters = &self.search.filters;
        let sender = filters
            .sender
            .as_ref()
            .map(|(_, name)| name.clone())
            .unwrap_or_default();
        let dates = filters.dates.unwrap_or_default();
        let account = filters
            .account
            .as_ref()
            .map(|a| a.as_str().to_owned())
            .unwrap_or_default();
        if self.search_hits != json
            || self.search_state != state
            || self.search_more != more
            || self.search_sender != sender
            || self.search_dates != dates
            || self.search_account != account
        {
            self.search_hits = json;
            state.clone_into(&mut self.search_state);
            self.search_more = more;
            self.search_sender = sender;
            dates.clone_into(&mut self.search_dates);
            self.search_account = account;
            self.search_changed();
        }
    }
}
