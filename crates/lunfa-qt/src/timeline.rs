//! The open chat's messages: a window of them, and what each bubble shows.
//!
//! [`Timeline`] holds a window of at most [`WINDOW_MAX`] messages, **newest first**: the
//! view draws bottom to top, so a new message is an insert at row 0 and an older page is
//! a run of appends, which Qt Bridges does one row at a time without moving what is on
//! screen. Scrolling far up drops the newest rows; scrolling back down reloads them
//! (`at_latest` is false until then).
//!
//! A bubble's decoration (day header, sender name, grouping) depends only on the message
//! and the one just older than it, so a change touches at most two rows.

use lunfa_core::{ChatId, EDIT_WINDOW_MS, Message, MessageId, MessageKind, MessageStatus};
use qtbridge::QModelItem;

use crate::attachments;
use crate::format::{self, Clock};
use crate::models::ModelOp;

/// The most messages the model holds at once.
pub(crate) const WINDOW_MAX: usize = 1_000;
/// How the ids of local echoes start: messages shown before the core stored them
/// (`UiHub::send_text`). The core never makes such ids, so they never reach it.
pub(crate) const LOCAL_ID_PREFIX: &str = "local-";

/// Messages from one sender this close together share one group of bubbles.
const GROUP_GAP_MS: u64 = 5 * 60_000;

/// One message bubble, as QML draws it. Each field is a role.
#[derive(Debug, Clone, Default, PartialEq, Eq, QModelItem)]
pub(crate) struct MessageRow {
    /// The message id. (QML reserves `id`.)
    pub(crate) key: String,
    /// Ours (right side) or theirs.
    pub(crate) mine: bool,
    /// The sender's name; empty for ours.
    pub(crate) sender: String,
    pub(crate) text: String,
    /// `14:05`.
    pub(crate) time: String,
    /// For ours: `sending`, `sent`, `delivered`, `read` or `failed`. Empty for theirs.
    pub(crate) status: String,
    /// Draw the sender's name above the bubble (groups, first of a run).
    pub(crate) show_sender: bool,
    /// A day header to draw above this message, or empty.
    pub(crate) day: String,
    /// Same sender as the message above, close in time: draw them tight together.
    pub(crate) grouped: bool,
    /// Colour for the sender's name, an index into QML's `Theme.tints`.
    pub(crate) tint: i32,
    /// The attachments as JSON (`attachments::describe`), or empty when there are none.
    pub(crate) attachments: String,
    /// How to draw it (#32): `text`, `sticker`, `story_reply`, `deleted` (in a bubble), or
    /// `group_update`, `timer` and `call` (a centred line).
    pub(crate) kind: String,
    /// What else it carries, as JSON, "" when nothing (see [`extras_json`]). One role for
    /// all of it: an item has at most 15 roles (research/qt-bridges-best-practices.md §4).
    pub(crate) extras: String,
    /// "3 unread messages" on the first message that was unread when the chat opened, so
    /// a line marks where to start reading; empty on every other row.
    pub(crate) unread: String,
}

/// What a view-once message holds (#38): "photo", "video" or "media" (unknown, or gone
/// once viewed).
pub(crate) fn view_once_media(attachment: Option<&lunfa_core::AttachmentSummary>) -> &'static str {
    match attachment.map(|a| a.content_type.as_str()) {
        Some(kind) if kind.starts_with("image/") => "photo",
        Some(kind) if kind.starts_with("video/") => "video",
        _ => "media",
    }
}

fn kind_name(message: &Message) -> &'static str {
    if message.extras.deleted {
        return "deleted";
    }
    match message.extras.kind {
        MessageKind::Text => "text",
        MessageKind::Sticker => "sticker",
        MessageKind::GroupUpdate => "group_update",
        // A centred line with a shield (MessageDelegate.qml).
        MessageKind::SafetyNumberChange => "safety_number",
        MessageKind::TimerChange => "timer",
        // A centred line too, as a group change is drawn, until it has its own look.
        MessageKind::DeliveryIssue => "group_update",
        MessageKind::Call => "call",
        MessageKind::StoryReply => "story_reply",
    }
}

/// The message's reactions, replied-to message and mentions, as QML's MessageDelegate reads
/// them:
///
/// - `reactions`: `[{emoji, count, mine, names}]`, one per emoji in the order first used;
///   `names` lists who, "You" for us.
/// - `quote`: `{sender, text, attachment, mine, tint, key}`; `sender` is "You" for us,
///   `tint` colours the quoted sender as their own messages are, `key` is the quoted
///   message's id ("" when it isn't on this device).
/// - `styled`: the text as Qt StyledText with each mention as `@Name` in bold (and
///   `color="mention"` for QML to set the colour), and each web link as `<a href>`
///   (links.rs). Every character of the message is escaped first, so nothing a sender
///   writes can become markup. Only with mentions or links.
///
/// "" when the message has none of these.
fn extras_json(message: &Message) -> String {
    let extras = &message.extras;
    let mut out = serde_json::Map::new();
    if !extras.reactions.is_empty() {
        // (emoji, count, mine, names), in the order each emoji was first used.
        let mut groups: Vec<(String, u32, bool, Vec<String>)> = Vec::new();
        for reaction in &extras.reactions {
            let name = if reaction.from_me {
                String::from("You")
            } else {
                reaction.sender_name.clone().unwrap_or_default()
            };
            if let Some(group) = groups.iter_mut().find(|g| g.0 == reaction.emoji) {
                group.1 = group.1.saturating_add(1);
                group.2 |= reaction.from_me;
                group.3.push(name);
            } else {
                groups.push((reaction.emoji.clone(), 1, reaction.from_me, vec![name]));
            }
        }
        let list = groups
            .into_iter()
            .map(|(emoji, count, mine, names)| {
                serde_json::json!({
                    "emoji": emoji, "count": count, "mine": mine, "names": names.join(", "),
                })
            })
            .collect();
        out.insert("reactions".into(), serde_json::Value::Array(list));
    }
    if let Some(quote) = &extras.quote {
        let sender = if quote.from_me {
            String::from("You")
        } else {
            quote.sender_name.clone().unwrap_or_default()
        };
        out.insert(
            "quote".into(),
            serde_json::json!({
                "sender": sender,
                "text": quote.text,
                "attachment": quote.has_attachments,
                "mine": quote.from_me,
                "tint": format::tint(&sender),
                // The quoted message's key, to jump to it; "" when it isn't on this device.
                "key": quote.message.as_ref().map(|id| id.as_str()).unwrap_or_default(),
            }),
        );
    }
    // View-once (#38): a button to open it once, or "Viewed"; never a thumbnail.
    if extras.view_once && !extras.deleted {
        let state = if extras.viewed || message.from_me {
            "viewed"
        } else {
            "unopened"
        };
        out.insert(
            "viewOnce".into(),
            serde_json::json!({
                "state": state,
                "media": view_once_media(message.attachments.first()),
            }),
        );
    }
    // Our group message that missed someone (#255): who, and a Retry.
    if let Some(delivery) = extras
        .group_delivery
        .as_ref()
        .filter(|d| message.from_me && !extras.deleted && !d.failed.is_empty())
    {
        let names: Vec<&str> = delivery.failed.iter().map(|m| m.name.as_str()).collect();
        out.insert(
            "delivery".into(),
            serde_json::json!({
                "missed": format::names_list(&names),
                "sent": delivery.sent,
                "total": delivery.total,
                // View-once media can't be sent again: who it missed, but no Retry.
                "retry": !extras.view_once,
            }),
        );
    }
    // Our text that didn't go: "Not sent" and a Retry, sent whole at its own time.
    if can_resend(message) {
        out.insert("resend".into(), true.into());
    }
    // A group call still running (#32): "In progress" on its line. Lunfa has no calls,
    // so there is nothing to join.
    if extras.call_active && extras.kind == MessageKind::Call {
        out.insert("callActive".into(), true.into());
    }
    // It disappears (#38): a ⏱ beside its time.
    if extras.expire_timer_s.is_some() && extras.kind != MessageKind::TimerChange {
        out.insert("disappears".into(), true.into());
    }
    let has_links = !crate::links::find(&message.text).is_empty();
    if (!extras.mentions.is_empty() || has_links) && !extras.deleted {
        out.insert("styled".into(), styled_with_mentions(message).into());
    }
    if out.is_empty() {
        String::new()
    } else {
        serde_json::Value::Object(out).to_string()
    }
}

/// `text` as Qt StyledText, escaped, with each mention's range replaced by `@Name` in
/// bold and the web links in the text between them as links. Ranges count UTF-16 code units (`Mention`); one that doesn't fit the text, or
/// overlaps the one before, is left as it is.
fn styled_with_mentions(message: &Message) -> String {
    let mut out = String::new();
    for piece in pieces(message) {
        match piece {
            Piece::Text(text) => out.push_str(&escape_linked(&text)),
            Piece::Mention(mention) => {
                let weight = if mention.is_me { "b" } else { "span" };
                out.push_str(&format!(
                    "<{weight}><font color=\"mention\">@{}</font></{weight}>",
                    escape(&mention.name)
                ));
            }
        }
    }
    out
}

/// `message`'s text as plain text, with "@Name" for each mention's placeholder: for
/// previews, quotes, notifications, copying and editing (#255).
pub(crate) fn plain_text(message: &Message) -> String {
    if message.extras.mentions.is_empty() {
        return message.text.clone();
    }
    let mut out = String::with_capacity(message.text.len());
    for piece in pieces(message) {
        match piece {
            Piece::Text(text) => out.push_str(&text),
            Piece::Mention(mention) => {
                out.push('@');
                out.push_str(&mention.name);
            }
        }
    }
    out
}

enum Piece<'a> {
    Text(String),
    Mention(&'a lunfa_core::Mention),
}

/// `message`'s text cut at its mentions. Ranges count UTF-16 code units (`Mention`); one
/// that doesn't fit the text, or overlaps the one before, is left as text.
fn pieces(message: &Message) -> Vec<Piece<'_>> {
    let units: Vec<u16> = message.text.encode_utf16().collect();
    let mut mentions: Vec<_> = message.extras.mentions.iter().collect();
    mentions.sort_by_key(|m| m.start);
    let mut out = Vec::new();
    let mut at = 0usize;
    for mention in mentions {
        let Ok(start) = usize::try_from(mention.start) else {
            continue;
        };
        let Some(end) = usize::try_from(mention.length)
            .ok()
            .and_then(|len| start.checked_add(len))
        else {
            continue;
        };
        if start < at || end > units.len() {
            continue;
        }
        out.push(Piece::Text(String::from_utf16_lossy(
            units.get(at..start).unwrap_or_default(),
        )));
        out.push(Piece::Mention(mention));
        at = end;
    }
    out.push(Piece::Text(String::from_utf16_lossy(
        units.get(at..).unwrap_or_default(),
    )));
    out
}

/// [`escape`]s `text`, with each web link in it as `<a href="…">…</a>`. The URL is
/// escaped too, so it can't close the attribute.
fn escape_linked(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut at = 0usize;
    for link in crate::links::find(text) {
        out.push_str(&escape(text.get(at..link.start).unwrap_or_default()));
        out.push_str(&format!(
            "<a href=\"{}\">{}</a>",
            escape(&link.url),
            escape(text.get(link.start..link.end).unwrap_or_default())
        ));
        at = link.end;
    }
    out.push_str(&escape(text.get(at..).unwrap_or_default()));
    out
}

/// Escapes everything StyledText could read as markup, and keeps line breaks.
pub(crate) fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            '\n' => out.push_str("<br>"),
            other => out.push(other),
        }
    }
    out
}

fn status_name(status: Option<MessageStatus>) -> &'static str {
    match status {
        None => "",
        Some(MessageStatus::Sending) => "sending",
        Some(MessageStatus::Sent) => "sent",
        Some(MessageStatus::Delivered) => "delivered",
        Some(MessageStatus::Read) => "read",
        Some(MessageStatus::Failed) => "failed",
    }
}

/// Whether `b` continues `a`'s run of bubbles: same author, and neither is a notice
/// line (a group change, a timer change, a call), which ends a run. Without that, a
/// group message right after its author's "created the group" lost its name.
fn same_author(a: &Message, b: &Message) -> bool {
    let notice = |m: &Message| {
        matches!(
            m.extras.kind,
            MessageKind::GroupUpdate
                | MessageKind::TimerChange
                | MessageKind::Call
                | MessageKind::SafetyNumberChange
                | MessageKind::DeliveryIssue
        )
    };
    !notice(a) && !notice(b) && a.from_me == b.from_me && a.sender_name == b.sender_name
}

/// The row for `message`, given the message just older than it.
fn decorate(
    clock: &dyn Clock,
    group: bool,
    message: &Message,
    older: Option<&Message>,
) -> MessageRow {
    let new_day = older.is_none_or(|o| {
        format::day_of(clock, o.sent_at_ms) != format::day_of(clock, message.sent_at_ms)
    });
    let author_continues = older.is_some_and(|o| same_author(o, message));
    let close =
        older.is_some_and(|o| message.sent_at_ms.saturating_sub(o.sent_at_ms) <= GROUP_GAP_MS);
    let sender = message.sender_name.clone().unwrap_or_default();
    MessageRow {
        key: message.id.as_str().to_owned(),
        mine: message.from_me,
        show_sender: group && !message.from_me && (new_day || !author_continues),
        tint: format::tint(&sender),
        sender,
        text: if message.extras.kind == MessageKind::TimerChange {
            // Who changed it, by the name we know them by (#38).
            let who = (!message.from_me).then(|| message.sender_name.as_deref().unwrap_or("They"));
            lunfa_core::timer_change_text(who, message.extras.expire_timer_s)
        } else {
            message.text.clone()
        },
        time: match message.extras.edited_at_ms {
            // Telegram's "edited 14:05": the time stays when it was sent.
            Some(_) if !message.extras.deleted => {
                format!("edited {}", format::message_time(clock, message.sent_at_ms))
            }
            _ => format::message_time(clock, message.sent_at_ms),
        },
        kind: kind_name(message).to_owned(),
        extras: extras_json(message),
        status: status_name(message.status).to_owned(),
        day: if new_day {
            format::day_label(clock, message.sent_at_ms)
        } else {
            String::new()
        },
        grouped: !new_day && author_continues && close,
        // View-once media is never drawn in the timeline: the row shows a button instead.
        attachments: if message.extras.view_once {
            String::new()
        } else if message.extras.kind == MessageKind::Sticker && !message.extras.deleted {
            attachments::describe_sticker(&message.attachments)
        } else if message.extras.imported_from.is_some() {
            attachments::describe_imported(&message.attachments)
        } else {
            attachments::describe(&message.attachments)
        },
        unread: String::new(),
    }
}

/// The text of the "unread messages" line.
fn unread_label(count: u32) -> String {
    if count == 1 {
        String::from("1 unread message")
    } else {
        format!("{count} unread messages")
    }
}

/// Where the "unread messages" line goes: found once per opened chat, counting messages
/// from others back from the newest, as the chat's unread count does.
#[derive(Debug, Default)]
struct UnreadLine {
    /// The chat's unread count when it opened.
    count: u32,
    /// Messages from others counted so far, newest first.
    seen: u32,
    /// The window holds every message from the newest down to its oldest, so counting
    /// can go on with each older page. False after a jump.
    counting: bool,
    /// The first unread message, once found.
    at: Option<MessageId>,
}

impl UnreadLine {
    fn new(count: u32) -> Self {
        Self {
            count,
            ..Self::default()
        }
    }

    /// Counts `messages` (newest first), the next run of older messages in the window.
    fn count<'a>(&mut self, messages: impl Iterator<Item = &'a Message>) {
        if !self.counting || self.at.is_some() || self.count == 0 {
            return;
        }
        for message in messages {
            // What the unread count leaves out: ours, centred lines and imported history.
            if message.from_me
                || !message.extras.kind.counts_as_unread()
                || message.extras.imported_from.is_some()
            {
                continue;
            }
            self.seen = self.seen.saturating_add(1);
            if self.seen >= self.count {
                self.at = Some(message.id.clone());
                return;
            }
        }
    }

    /// Puts the line on `row` if it belongs there.
    fn mark(&self, message: &Message, mut row: MessageRow) -> MessageRow {
        if self.at.as_ref() == Some(&message.id) {
            row.unread = unread_label(self.count);
        }
        row
    }
}

#[derive(Debug, Clone)]
struct Entry {
    message: Message,
    row: MessageRow,
}

/// The open chat's message window.
#[derive(Debug)]
pub(crate) struct Timeline {
    chat: Option<ChatId>,
    group: bool,
    /// Newest first; the rows match the model's.
    entries: Vec<Entry>,
    /// Older messages exist before the oldest one here.
    has_older: bool,
    /// The window reaches the newest message.
    at_latest: bool,
    window_max: usize,
    unread: UnreadLine,
}

impl Default for Timeline {
    fn default() -> Self {
        Self {
            chat: None,
            group: false,
            entries: Vec::new(),
            has_older: false,
            at_latest: true,
            window_max: WINDOW_MAX,
            unread: UnreadLine::default(),
        }
    }
}

impl Timeline {
    /// The open chat.
    pub(crate) fn chat(&self) -> Option<&ChatId> {
        self.chat.as_ref()
    }

    /// Whether older messages can be loaded.
    pub(crate) fn has_older(&self) -> bool {
        self.has_older
    }

    /// Whether the newest message is in the window.
    pub(crate) fn at_latest(&self) -> bool {
        self.at_latest
    }

    /// A loaded message of the open chat.
    pub(crate) fn find(&self, id: &MessageId) -> Option<&Message> {
        self.entries
            .iter()
            .map(|e| &e.message)
            .find(|m| &m.id == id)
    }

    /// The oldest loaded message: the `before` for the next older page.
    pub(crate) fn oldest(&self) -> Option<&MessageId> {
        self.entries.last().map(|e| &e.message.id)
    }

    /// The newest message the core has stored (not a local echo), if the window reaches
    /// the newest messages.
    pub(crate) fn newest_stored(&self) -> Option<&Message> {
        if !self.at_latest {
            return None;
        }
        self.entries
            .iter()
            .map(|e| &e.message)
            .find(|m| !m.id.as_str().starts_with(LOCAL_ID_PREFIX))
    }

    /// Switches to `chat` (or to none), empty until its messages arrive. `unread` is the
    /// chat's unread count: the "unread messages" line goes above that many messages from
    /// others, counted back from the newest.
    pub(crate) fn open(
        &mut self,
        chat: Option<ChatId>,
        group: bool,
        unread: u32,
    ) -> Vec<ModelOp<MessageRow>> {
        self.chat = chat;
        self.group = group;
        self.unread = UnreadLine::new(unread);
        self.entries.clear();
        self.has_older = false;
        self.at_latest = true;
        vec![ModelOp::Reset(Vec::new())]
    }

    /// Shows the newest messages (oldest first, as the core sends them).
    pub(crate) fn show_latest(
        &mut self,
        clock: &dyn Clock,
        messages: Vec<Message>,
        has_more: bool,
    ) -> Vec<ModelOp<MessageRow>> {
        // Only the first page after opening counts: a later reload of the newest (after
        // scrolling far up or a jump) keeps the line where it was.
        if self.unread.seen == 0 && self.unread.at.is_none() {
            self.unread.counting = true;
            self.unread.count(messages.iter().rev());
        }
        self.fill(clock, messages, has_more)
    }

    /// Replaces the window with `messages` (oldest first).
    fn fill(
        &mut self,
        clock: &dyn Clock,
        messages: Vec<Message>,
        has_more: bool,
    ) -> Vec<ModelOp<MessageRow>> {
        self.entries.clear();
        let mut older: Option<&Message> = None;
        let mut rows = Vec::with_capacity(messages.len());
        for message in &messages {
            let row = decorate(clock, self.group, message, older);
            rows.push(self.unread.mark(message, row));
            older = Some(message);
        }
        self.entries = messages
            .into_iter()
            .zip(rows)
            .rev()
            .map(|(message, row)| Entry { message, row })
            .collect();
        self.has_older = has_more;
        self.at_latest = true;
        let mut ops = vec![ModelOp::Reset(
            self.entries.iter().map(|e| e.row.clone()).collect(),
        )];
        ops.extend(self.trim_newest());
        ops
    }

    /// Shows a window around a message we jumped to (oldest first, as the core sends
    /// them). Newer messages may follow it: then new ones wait until the window reaches
    /// the newest again.
    pub(crate) fn show_around(
        &mut self,
        clock: &dyn Clock,
        messages: Vec<Message>,
        has_more: bool,
        has_newer: bool,
    ) -> Vec<ModelOp<MessageRow>> {
        // The window no longer runs down from the newest: older pages can't be counted.
        self.unread.counting = false;
        let ops = self.fill(clock, messages, has_more);
        self.at_latest = self.at_latest && !has_newer;
        ops
    }

    /// Adds a page of newer messages (oldest first) below the window, after a jump or
    /// after scrolling far up dropped the newest. Ignored once the window reaches the
    /// newest messages.
    pub(crate) fn add_newer(
        &mut self,
        clock: &dyn Clock,
        messages: Vec<Message>,
        has_newer: bool,
    ) -> Vec<ModelOp<MessageRow>> {
        if self.at_latest {
            return Vec::new();
        }
        let mut ops = Vec::new();
        for message in messages {
            if self.position(&message.id).is_some() {
                continue;
            }
            let older = self.entries.first().map(|e| &e.message);
            let row = self
                .unread
                .mark(&message, decorate(clock, self.group, &message, older));
            self.entries.insert(
                0,
                Entry {
                    message,
                    row: row.clone(),
                },
            );
            ops.push(ModelOp::Insert(0, row));
        }
        self.at_latest = !has_newer;
        ops.extend(self.trim_oldest());
        ops
    }

    /// The newest loaded message: the `after` for the next newer page.
    pub(crate) fn newest(&self) -> Option<&MessageId> {
        self.entries.first().map(|e| &e.message.id)
    }

    /// Our newest message that Signal still lets us edit at `now_ms`: sent (not sending
    /// or failed), plain text, not deleted, and younger than [`EDIT_WINDOW_MS`]. Only
    /// looks at the window, and only when it reaches the newest messages.
    pub(crate) fn last_editable(&self, now_ms: u64) -> Option<&Message> {
        if !self.at_latest {
            return None;
        }
        self.entries
            .iter()
            .map(|e| &e.message)
            .find(|m| m.from_me && !m.id.as_str().starts_with(LOCAL_ID_PREFIX))
            .filter(|m| can_edit(m, now_ms))
    }

    /// Adds a page of older messages (oldest first) above the window.
    pub(crate) fn add_older(
        &mut self,
        clock: &dyn Clock,
        messages: Vec<Message>,
        has_more: bool,
    ) -> Vec<ModelOp<MessageRow>> {
        let previous_oldest = self.entries.len().checked_sub(1);
        for message in messages.into_iter().rev() {
            if self.position(&message.id).is_none() {
                self.entries.push(Entry {
                    row: MessageRow::default(),
                    message,
                });
            }
        }
        self.has_older = has_more;
        let mut ops = Vec::new();
        let first_new = previous_oldest.map_or(0, |i| i.saturating_add(1));
        self.unread
            .count(self.entries.iter().skip(first_new).map(|e| &e.message));
        // The old oldest row now has a message above it: its header may go.
        if let Some(index) = previous_oldest {
            ops.extend(self.redecorate(clock, index));
        }
        for index in first_new..self.entries.len() {
            let row = self.decorated(clock, index);
            if let Some(entry) = self.entries.get_mut(index) {
                entry.row = row.clone();
                ops.push(ModelOp::Insert(index, row));
            }
        }
        ops.extend(self.trim_newest());
        ops
    }

    /// Adds a message that just arrived or was just sent. Ignored if it belongs to another
    /// chat, or while the window does not reach the newest messages.
    pub(crate) fn add_newest(
        &mut self,
        clock: &dyn Clock,
        message: Message,
    ) -> Vec<ModelOp<MessageRow>> {
        if self.chat.as_ref() != Some(&message.chat) {
            return Vec::new();
        }
        if self.position(&message.id).is_some() {
            return self.update(clock, message);
        }
        if !self.at_latest {
            return Vec::new();
        }
        let older = self.entries.first().map(|e| &e.message);
        let row = self
            .unread
            .mark(&message, decorate(clock, self.group, &message, older));
        self.entries.insert(
            0,
            Entry {
                message,
                row: row.clone(),
            },
        );
        vec![ModelOp::Insert(0, row)]
    }

    /// Shows a message's new state (status ticks, edits).
    pub(crate) fn update(
        &mut self,
        clock: &dyn Clock,
        message: Message,
    ) -> Vec<ModelOp<MessageRow>> {
        let Some(index) = self.position(&message.id) else {
            return Vec::new();
        };
        if let Some(entry) = self.entries.get_mut(index) {
            entry.message = message;
        }
        let mut ops = self.redecorate(clock, index);
        // The row below (newer) is decorated against this one.
        if let Some(newer) = index.checked_sub(1) {
            ops.extend(self.redecorate(clock, newer));
        }
        ops
    }

    /// Replaces a message we showed before the core stored it (a local echo) with the
    /// stored one. If the stored one is already here, the echo goes.
    pub(crate) fn replace(
        &mut self,
        clock: &dyn Clock,
        local: &MessageId,
        stored: Message,
    ) -> Vec<ModelOp<MessageRow>> {
        let Some(index) = self.position(local) else {
            return self.add_newest(clock, stored);
        };
        if self.position(&stored.id).is_some() {
            self.entries.remove(index);
            let mut ops = vec![ModelOp::Remove(index)];
            if let Some(newer) = index.checked_sub(1) {
                ops.extend(self.redecorate(clock, newer));
            }
            return ops;
        }
        if let Some(entry) = self.entries.get_mut(index) {
            entry.message = stored;
        }
        self.redecorate(clock, index)
    }

    /// Takes message `id` out of the window (deleted for us, on this or another of our
    /// devices). The row above it is decorated against the one below now.
    pub(crate) fn remove(&mut self, clock: &dyn Clock, id: &MessageId) -> Vec<ModelOp<MessageRow>> {
        let Some(index) = self.position(id) else {
            return Vec::new();
        };
        self.entries.remove(index);
        let mut ops = vec![ModelOp::Remove(index)];
        if let Some(newer) = index.checked_sub(1) {
            ops.extend(self.redecorate(clock, newer));
        }
        ops
    }

    /// Marks a local echo as failed.
    pub(crate) fn fail(
        &mut self,
        clock: &dyn Clock,
        local: &MessageId,
    ) -> Vec<ModelOp<MessageRow>> {
        let Some(index) = self.position(local) else {
            return Vec::new();
        };
        if let Some(entry) = self.entries.get_mut(index) {
            entry.message.status = Some(MessageStatus::Failed);
        }
        self.redecorate(clock, index)
    }

    /// Re-labels times and day headers ("Today" becomes "Yesterday" after midnight).
    pub(crate) fn relabel(&mut self, clock: &dyn Clock) -> Vec<ModelOp<MessageRow>> {
        (0..self.entries.len())
            .flat_map(|index| self.redecorate(clock, index))
            .collect()
    }

    /// The row of the "unread messages" line, if it is in the window.
    pub(crate) fn unread_row(&self) -> Option<usize> {
        self.position(self.unread.at.as_ref()?)
    }

    /// The window's messages, newest first (row 0 first).
    pub(crate) fn messages(&self) -> impl Iterator<Item = &Message> {
        self.entries.iter().map(|e| &e.message)
    }

    /// The row of message `id`, if it is in the window.
    pub(crate) fn position(&self, id: &MessageId) -> Option<usize> {
        self.entries.iter().position(|e| &e.message.id == id)
    }

    fn decorated(&self, clock: &dyn Clock, index: usize) -> MessageRow {
        let Some(entry) = self.entries.get(index) else {
            return MessageRow::default();
        };
        let older = index.checked_add(1).and_then(|i| self.entries.get(i));
        let row = decorate(clock, self.group, &entry.message, older.map(|e| &e.message));
        self.unread.mark(&entry.message, row)
    }

    /// Recomputes one row; a `Set` if it changed.
    fn redecorate(&mut self, clock: &dyn Clock, index: usize) -> Vec<ModelOp<MessageRow>> {
        let row = self.decorated(clock, index);
        match self.entries.get_mut(index) {
            Some(entry) if entry.row != row => {
                entry.row = row.clone();
                vec![ModelOp::Set(index, row)]
            }
            _ => Vec::new(),
        }
    }

    /// Keeps the window at most `window_max` rows by dropping the newest.
    fn trim_newest(&mut self) -> Vec<ModelOp<MessageRow>> {
        let mut ops = Vec::new();
        while self.entries.len() > self.window_max {
            self.entries.remove(0);
            self.at_latest = false;
            ops.push(ModelOp::Remove(0));
        }
        ops
    }

    /// Keeps the window at most `window_max` rows by dropping the oldest (after paging
    /// down); they can be loaded again.
    fn trim_oldest(&mut self) -> Vec<ModelOp<MessageRow>> {
        let mut ops = Vec::new();
        while self.entries.len() > self.window_max {
            self.entries.pop();
            self.has_older = true;
            ops.push(ModelOp::Remove(self.entries.len()));
        }
        ops
    }

    #[cfg(test)]
    pub(crate) fn rows(&self) -> Vec<MessageRow> {
        self.entries.iter().map(|e| e.row.clone()).collect()
    }
}

/// Whether Signal still lets us edit `message` at `now_ms`: ours, sent (not sending or
/// failed), plain text, not deleted, and younger than [`EDIT_WINDOW_MS`].
pub(crate) fn can_edit(message: &Message, now_ms: u64) -> bool {
    message.from_me
        && !message.id.as_str().starts_with(LOCAL_ID_PREFIX)
        && matches!(
            message.status,
            Some(MessageStatus::Sent | MessageStatus::Delivered | MessageStatus::Read)
        )
        && message.extras.kind == MessageKind::Text
        && !message.extras.deleted
        && !message.text.is_empty()
        && now_ms.saturating_sub(message.sent_at_ms) <= EDIT_WINDOW_MS
}

/// Whether `message` is our text whose send failed, kept by the core, so Retry can send
/// it again: whole, at its own time, which their apps read as the same message. Files and
/// view-once media go anew instead (the core refuses those).
pub(crate) fn can_resend(message: &Message) -> bool {
    message.from_me
        && message.status == Some(MessageStatus::Failed)
        && !message.id.as_str().starts_with(LOCAL_ID_PREFIX)
        && message.extras.kind == MessageKind::Text
        && message.attachments.is_empty()
        && !message.extras.deleted
        && !message.extras.view_once
        && !message.text.is_empty()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::chats::tests::play;
    use crate::format::tests::{CLOCK, DAY, HOUR, NOW};

    const MIN: u64 = 60_000;

    pub(crate) fn msg(id: &str, sender: Option<&str>, at: u64) -> Message {
        Message {
            id: MessageId::try_from(id).unwrap(),
            chat: ChatId::try_from("chat-1").unwrap(),
            from_me: sender.is_none(),
            sender_name: sender.map(str::to_owned),
            text: format!("text of {id}"),
            sent_at_ms: at,
            status: sender.is_none().then_some(MessageStatus::Sent),
            attachments: Vec::new(),
            extras: lunfa_core::MessageExtras::default(),
        }
    }

    fn opened(group: bool) -> (Timeline, Vec<MessageRow>) {
        let mut t = Timeline::default();
        let mut model = Vec::new();
        play(
            &mut model,
            t.open(Some(ChatId::try_from("chat-1").unwrap()), group, 0),
        );
        (t, model)
    }

    fn ids(rows: &[MessageRow]) -> Vec<&str> {
        rows.iter().map(|r| r.key.as_str()).collect()
    }

    /// `n` messages one minute apart ending at NOW, oldest first, ids m0..m{n-1}.
    fn history(n: u64) -> Vec<Message> {
        (0..n)
            .map(|i| msg(&format!("m{i}"), Some("Ana"), NOW - (n - i) * MIN))
            .collect()
    }

    #[test]
    fn a_notice_line_ends_a_run_so_the_next_message_names_its_sender() {
        let mut created = msg("m1", Some("Martín"), NOW - MIN);
        created.extras.kind = MessageKind::GroupUpdate;
        let next = msg("m2", Some("Martín"), NOW);
        let row = decorate(&CLOCK, true, &next, Some(&created));
        assert!(row.show_sender);
        assert!(!row.grouped);
        let after = msg("m3", Some("Martín"), NOW);
        assert!(!decorate(&CLOCK, true, &after, Some(&next)).show_sender);
    }

    #[test]
    fn plain_messages_have_no_extras() {
        let row = decorate(&CLOCK, true, &msg("m1", Some("Ana"), NOW), None);
        assert_eq!(row.kind, "text");
        assert_eq!(row.extras, "");
        assert!(!row.time.starts_with("edited"));
    }

    #[test]
    fn reactions_are_grouped_per_emoji_with_who() {
        use lunfa_core::Reaction;
        let mut m = msg("m1", Some("Ana"), NOW);
        let r = |emoji: &str, who: Option<&str>| Reaction {
            emoji: emoji.into(),
            from_me: who.is_none(),
            sender_name: who.map(str::to_owned),
            sent_at_ms: NOW,
        };
        m.extras.reactions = vec![
            r("👍", Some("Lucía")),
            r("🎉", Some("Martín")),
            r("👍", None),
        ];
        let row = decorate(&CLOCK, true, &m, None);
        let extras: serde_json::Value = serde_json::from_str(&row.extras).unwrap();
        assert_eq!(
            extras["reactions"],
            serde_json::json!([
                {"emoji": "👍", "count": 2, "mine": true, "names": "Lucía, You"},
                {"emoji": "🎉", "count": 1, "mine": false, "names": "Martín"},
            ])
        );
    }

    #[test]
    fn a_reply_carries_its_quote_and_an_edit_says_so() {
        use lunfa_core::Quote;
        let mut m = msg("m2", Some("Martín"), NOW);
        m.extras.quote = Some(Quote {
            message: None,
            from_me: true,
            sender_name: None,
            text: "¿Confirmamos?".into(),
            has_attachments: false,
        });
        m.extras.edited_at_ms = Some(NOW + MIN);
        let row = decorate(&CLOCK, true, &m, None);
        let extras: serde_json::Value = serde_json::from_str(&row.extras).unwrap();
        assert_eq!(extras["quote"]["sender"], "You");
        assert_eq!(extras["quote"]["text"], "¿Confirmamos?");
        assert!(row.time.starts_with("edited "), "{}", row.time);
    }

    #[test]
    fn deleted_and_event_messages_have_their_kind() {
        let mut m = msg("m3", Some("Martín"), NOW);
        m.extras.deleted = true;
        m.extras.edited_at_ms = Some(NOW);
        let row = decorate(&CLOCK, true, &m, None);
        assert_eq!(row.kind, "deleted");
        assert!(
            !row.time.starts_with("edited"),
            "a deleted message isn't 'edited'"
        );
        let mut call = msg("m4", None, NOW);
        call.extras.kind = MessageKind::Call;
        assert_eq!(decorate(&CLOCK, true, &call, None).kind, "call");
        let mut update = msg("m5", None, NOW);
        update.extras.kind = MessageKind::GroupUpdate;
        assert_eq!(decorate(&CLOCK, true, &update, None).kind, "group_update");
    }

    #[test]
    fn web_links_become_links_and_nothing_else_does() {
        let mut m = msg("m7", Some("Ana"), NOW);
        m.text = "mirá https://a.example/?q=\"x\"&y=<b> y javascript:alert(1)".into();
        let row = decorate(&CLOCK, false, &m, None);
        let extras: serde_json::Value = serde_json::from_str(&row.extras).unwrap();
        assert_eq!(
            extras["styled"],
            "mirá <a href=\"https://a.example/?q=\">https://a.example/?q=</a>&quot;x&quot;&amp;y=&lt;b&gt; \
             y javascript:alert(1)"
        );
        // No link, no mention: plain text, no markup at all.
        m.text = "hola www. y http://".into();
        assert_eq!(decorate(&CLOCK, false, &m, None).extras, "");
        // Deleted: nothing to click.
        m.text = String::new();
        m.extras.deleted = true;
        let row = decorate(&CLOCK, false, &m, None);
        assert!(!row.extras.contains("styled"));
    }

    #[test]
    fn links_and_mentions_together() {
        use lunfa_core::Mention;
        let mut m = msg("m8", Some("Lucía"), NOW);
        m.text = "\u{FFFC} mirá www.example.com".into();
        m.extras.mentions = vec![Mention {
            start: 0,
            length: 1,
            name: "Ana".into(),
            is_me: false,
            recipient: None,
        }];
        let row = decorate(&CLOCK, true, &m, None);
        let extras: serde_json::Value = serde_json::from_str(&row.extras).unwrap();
        assert_eq!(
            extras["styled"],
            "<span><font color=\"mention\">@Ana</font></span> mirá \
             <a href=\"https://www.example.com\">www.example.com</a>"
        );
    }

    #[test]
    fn mentions_are_styled_and_nothing_else_becomes_markup() {
        use lunfa_core::Mention;
        let mut m = msg("m6", Some("Lucía"), NOW);
        // An emoji before the mention: two UTF-16 units, so the range must count units.
        m.text = "😬 \u{FFFC} <b>¿vos</b> & \"yo\"\nok".into();
        m.extras.mentions = vec![Mention {
            start: 3,
            length: 1,
            name: "You <3".into(),
            is_me: true,
            recipient: None,
        }];
        let row = decorate(&CLOCK, true, &m, None);
        let extras: serde_json::Value = serde_json::from_str(&row.extras).unwrap();
        assert_eq!(
            extras["styled"],
            "😬 <b><font color=\"mention\">@You &lt;3</font></b> &lt;b&gt;¿vos&lt;/b&gt; \
             &amp; &quot;yo&quot;<br>ok"
        );
        // A range past the end is left alone, not a panic.
        m.extras.mentions[0].start = 99;
        let row = decorate(&CLOCK, true, &m, None);
        let extras: serde_json::Value = serde_json::from_str(&row.extras).unwrap();
        assert!(extras["styled"].as_str().unwrap().contains("\u{FFFC}"));
    }

    #[test]
    fn latest_page_is_stored_newest_first_with_one_day_header() {
        let (mut t, mut model) = opened(false);
        play(&mut model, t.show_latest(&CLOCK, history(3), true));
        assert_eq!(ids(&model), ["m2", "m1", "m0"]);
        assert_eq!(
            model[2].day, "Today",
            "the oldest loaded row carries the header"
        );
        assert!(model[0].day.is_empty() && model[1].day.is_empty());
        assert!(model[0].grouped && model[1].grouped && !model[2].grouped);
        assert!(t.has_older());
        assert_eq!(t.oldest().map(MessageId::as_str), Some("m0"));
        assert_eq!(model, t.rows());
    }

    #[test]
    fn older_pages_append_and_fix_the_old_boundary_row() {
        let (mut t, mut model) = opened(false);
        let all = history(6);
        play(&mut model, t.show_latest(&CLOCK, all[3..].to_vec(), true));
        assert_eq!(model[2].day, "Today");
        let ops = t.add_older(&CLOCK, all[..3].to_vec(), false);
        // One Set (m3 loses its header), then three appends in order.
        assert!(
            matches!(ops.first(), Some(ModelOp::Set(2, r)) if r.day.is_empty()),
            "{ops:?}"
        );
        let inserts: Vec<usize> = ops
            .iter()
            .filter_map(|op| match op {
                ModelOp::Insert(i, _) => Some(*i),
                _ => None,
            })
            .collect();
        assert_eq!(inserts, [3, 4, 5], "appends only: nothing on screen moves");
        play(&mut model, ops);
        assert_eq!(ids(&model), ["m5", "m4", "m3", "m2", "m1", "m0"]);
        assert_eq!(model[5].day, "Today");
        assert!(!t.has_older());
        assert_eq!(model, t.rows());
    }

    #[test]
    fn three_hundred_messages_page_in_without_duplicates() {
        let (mut t, mut model) = opened(false);
        let all = history(300);
        play(&mut model, t.show_latest(&CLOCK, all[250..].to_vec(), true));
        let mut end: usize = 250;
        while t.has_older() {
            let start = end.saturating_sub(50);
            play(
                &mut model,
                t.add_older(&CLOCK, all[start..end].to_vec(), start > 0),
            );
            end = start;
        }
        assert_eq!(model.len(), 300);
        assert_eq!(model.first().map(|r| r.key.as_str()), Some("m299"));
        assert_eq!(model.last().map(|r| r.key.as_str()), Some("m0"));
        assert_eq!(model, t.rows());
        // A page that overlaps what is loaded adds nothing twice.
        play(&mut model, t.add_older(&CLOCK, all[..10].to_vec(), false));
        assert_eq!(model.len(), 300);
    }

    #[test]
    fn day_headers_and_sender_names_in_groups() {
        let (mut t, mut model) = opened(true);
        let page = vec![
            msg("a", Some("Lucía"), NOW - DAY - HOUR),
            msg("b", Some("Lucía"), NOW - 2 * HOUR),
            msg("c", Some("Lucía"), NOW - 2 * HOUR + MIN),
            msg("d", Some("Tomás"), NOW - 2 * HOUR + 2 * MIN),
            msg("e", None, NOW - HOUR),
        ];
        play(&mut model, t.show_latest(&CLOCK, page, false));
        let by_id = |id: &str| model.iter().find(|r| r.key == id).unwrap().clone();
        assert_eq!(by_id("a").day, "Yesterday");
        assert_eq!(by_id("b").day, "Today");
        assert!(by_id("b").show_sender, "a new day shows the name again");
        assert!(!by_id("c").show_sender && by_id("c").grouped);
        assert!(by_id("d").show_sender && !by_id("d").grouped);
        let mine = by_id("e");
        assert!(mine.mine && !mine.show_sender && mine.sender.is_empty());
        assert_eq!(mine.status, "sent");
    }

    #[test]
    fn direct_chats_never_show_sender_names() {
        let (mut t, mut model) = opened(false);
        play(&mut model, t.show_latest(&CLOCK, history(2), false));
        assert!(model.iter().all(|r| !r.show_sender));
    }

    #[test]
    fn new_messages_go_to_row_zero_and_updates_are_sets() {
        let (mut t, mut model) = opened(false);
        play(&mut model, t.show_latest(&CLOCK, history(2), false));
        let mut mine = msg("new", None, NOW);
        let ops = t.add_newest(&CLOCK, mine.clone());
        assert!(matches!(ops.as_slice(), [ModelOp::Insert(0, _)]));
        play(&mut model, ops);
        mine.status = Some(MessageStatus::Delivered);
        let ops = t.update(&CLOCK, mine.clone());
        assert!(
            matches!(ops.as_slice(), [ModelOp::Set(0, r)] if r.status == "delivered"),
            "{ops:?}"
        );
        play(&mut model, ops);
        // The same message again (say, pushed after its answer) is an update, not a copy.
        mine.status = Some(MessageStatus::Read);
        play(&mut model, t.add_newest(&CLOCK, mine));
        assert_eq!(ids(&model), ["new", "m1", "m0"]);
        assert_eq!(model[0].status, "read");
        assert_eq!(model, t.rows());
    }

    #[test]
    fn messages_for_other_chats_are_ignored() {
        let (mut t, _) = opened(false);
        let mut other = msg("x", Some("Ana"), NOW);
        other.chat = ChatId::try_from("chat-2").unwrap();
        assert!(t.add_newest(&CLOCK, other).is_empty());
        assert!(t.update(&CLOCK, msg("unknown", None, NOW)).is_empty());
    }

    #[test]
    fn a_local_echo_becomes_the_stored_message() {
        let (mut t, mut model) = opened(false);
        play(&mut model, t.show_latest(&CLOCK, history(1), false));
        let local = MessageId::try_from("local-1").unwrap();
        let mut echo = msg("local-1", None, NOW);
        echo.status = Some(MessageStatus::Sending);
        play(&mut model, t.add_newest(&CLOCK, echo));
        assert_eq!(model[0].status, "sending");
        let stored = msg("m-77", None, NOW);
        play(&mut model, t.replace(&CLOCK, &local, stored));
        assert_eq!(ids(&model), ["m-77", "m0"]);
        assert_eq!(model[0].status, "sent");
        assert_eq!(model, t.rows());
    }

    #[test]
    fn an_echo_whose_message_already_arrived_is_removed() {
        let (mut t, mut model) = opened(false);
        let local = MessageId::try_from("local-1").unwrap();
        play(&mut model, t.add_newest(&CLOCK, msg("local-1", None, NOW)));
        play(&mut model, t.add_newest(&CLOCK, msg("m-77", None, NOW)));
        play(
            &mut model,
            t.replace(&CLOCK, &local, msg("m-77", None, NOW)),
        );
        assert_eq!(ids(&model), ["m-77"]);
        assert_eq!(model, t.rows());
    }

    #[test]
    fn a_failed_send_is_marked() {
        let (mut t, mut model) = opened(false);
        let local = MessageId::try_from("local-1").unwrap();
        play(&mut model, t.add_newest(&CLOCK, msg("local-1", None, NOW)));
        play(&mut model, t.fail(&CLOCK, &local));
        assert_eq!(model[0].status, "failed");
    }

    #[test]
    fn the_window_drops_the_newest_and_stops_taking_new_messages() {
        let (mut t, mut model) = opened(false);
        t.window_max = 4;
        let all = history(6);
        play(&mut model, t.show_latest(&CLOCK, all[3..].to_vec(), true));
        play(&mut model, t.add_older(&CLOCK, all[..3].to_vec(), false));
        assert_eq!(ids(&model), ["m3", "m2", "m1", "m0"]);
        assert!(!t.at_latest());
        assert!(
            t.add_newest(&CLOCK, msg("late", Some("Ana"), NOW))
                .is_empty()
        );
        // Back at the bottom, the hub reloads the newest page.
        play(&mut model, t.show_latest(&CLOCK, all[3..].to_vec(), true));
        assert!(t.at_latest());
        assert_eq!(model, t.rows());
    }

    #[test]
    fn opening_another_chat_empties_the_view() {
        let (mut t, mut model) = opened(false);
        play(&mut model, t.show_latest(&CLOCK, history(2), true));
        play(
            &mut model,
            t.open(Some(ChatId::try_from("chat-2").unwrap()), true, 0),
        );
        assert!(model.is_empty());
        assert!(!t.has_older());
        assert!(t.oldest().is_none());
    }

    #[test]
    fn relabel_after_midnight() {
        let (mut t, mut model) = opened(false);
        play(&mut model, t.show_latest(&CLOCK, history(1), false));
        let tomorrow = crate::format::tests::FixedClock {
            now_ms: NOW + DAY,
            ..CLOCK
        };
        play(&mut model, t.relabel(&tomorrow));
        assert_eq!(model[0].day, "Yesterday");
    }

    #[test]
    fn a_removed_message_leaves_the_timeline() {
        let (mut t, mut model) = opened(false);
        play(&mut model, t.show_latest(&CLOCK, history(3), false));
        let before = model.len();
        play(
            &mut model,
            t.remove(&CLOCK, &MessageId::try_from("m1").unwrap()),
        );
        assert_eq!(model.len(), before - 1);
        assert!(!ids(&model).contains(&"m1"));
        assert!(t.find(&MessageId::try_from("m1").unwrap()).is_none());
        // Gone already: nothing to do.
        assert!(
            t.remove(&CLOCK, &MessageId::try_from("m1").unwrap())
                .is_empty()
        );
    }

    #[test]
    fn newest_stored_skips_local_echoes_and_needs_the_newest_page() {
        let mut timeline = Timeline::default();
        let _ = timeline.open(Some(ChatId::try_from("chat-1").unwrap()), false, 0);
        assert!(timeline.newest_stored().is_none(), "nothing loaded");
        let _ = timeline.show_latest(
            &CLOCK,
            vec![
                msg("m-1", Some("Ana"), NOW - HOUR),
                msg("m-2", None, NOW - MIN),
            ],
            false,
        );
        assert_eq!(timeline.newest_stored().map(|m| m.id.as_str()), Some("m-2"));
        let mut echo = msg(&format!("{LOCAL_ID_PREFIX}1"), None, NOW);
        echo.status = Some(MessageStatus::Sending);
        let _ = timeline.add_newest(&CLOCK, echo);
        assert_eq!(
            timeline.newest_stored().map(|m| m.id.as_str()),
            Some("m-2"),
            "the echo is not stored yet"
        );
        timeline.at_latest = false;
        assert!(
            timeline.newest_stored().is_none(),
            "the newest are not loaded"
        );
    }

    #[test]
    fn an_attachment_state_change_redraws_its_row() {
        let (mut t, mut model) = opened(false);
        let mut m = msg("m0", Some("Ana"), NOW);
        m.attachments = vec![crate::attachments::tests::picture("p", Some(4), Some(3))];
        play(&mut model, t.show_latest(&CLOCK, vec![m.clone()], false));
        assert!(model[0].attachments.contains("not_downloaded"));
        assert!(t.find(&m.id).is_some());
        if let Some(a) = m.attachments.first_mut() {
            a.state = lunfa_core::AttachmentState::Ready;
        }
        let ops = t.update(&CLOCK, m);
        assert!(
            matches!(ops.as_slice(), [ModelOp::Set(0, r)] if r.attachments.contains("\"ready\"")),
            "{ops:?}"
        );
    }

    #[test]
    fn a_quote_carries_the_key_of_the_message_it_quotes() {
        let mut m = msg("m2", Some("Ana"), NOW);
        m.extras.quote = Some(lunfa_core::Quote {
            message: Some(MessageId::try_from("m1").unwrap()),
            from_me: true,
            sender_name: None,
            text: "hola".into(),
            has_attachments: false,
        });
        let row = decorate(&CLOCK, false, &m, None);
        let extras: serde_json::Value = serde_json::from_str(&row.extras).unwrap();
        assert_eq!(extras["quote"]["key"], "m1");
        m.extras.quote.as_mut().unwrap().message = None;
        let row = decorate(&CLOCK, false, &m, None);
        let extras: serde_json::Value = serde_json::from_str(&row.extras).unwrap();
        assert_eq!(
            extras["quote"]["key"], "",
            "not on this device: nothing to jump to"
        );
    }

    #[test]
    fn a_jump_shows_a_window_and_pages_down_to_the_newest() {
        let (mut t, mut model) = opened(false);
        let all = history(9);
        play(&mut model, t.show_latest(&CLOCK, all[6..].to_vec(), true));
        // Jump to m3: the core sends m2..m4, with more on both sides.
        play(
            &mut model,
            t.show_around(&CLOCK, all[2..5].to_vec(), true, true),
        );
        assert_eq!(ids(&model), ["m4", "m3", "m2"]);
        assert!(!t.at_latest());
        assert!(t.has_older());
        assert!(
            t.add_newest(&CLOCK, msg("late", Some("Ana"), NOW))
                .is_empty(),
            "new messages wait until the window reaches the newest"
        );
        assert!(
            t.last_editable(NOW).is_none(),
            "editing needs the newest messages"
        );
        assert_eq!(t.newest().map(MessageId::as_str), Some("m4"));
        play(&mut model, t.add_newer(&CLOCK, all[5..7].to_vec(), true));
        assert_eq!(ids(&model), ["m6", "m5", "m4", "m3", "m2"]);
        assert!(!t.at_latest());
        // The last page overlaps what is here; nothing is shown twice.
        play(&mut model, t.add_newer(&CLOCK, all[6..].to_vec(), false));
        assert_eq!(ids(&model), ["m8", "m7", "m6", "m5", "m4", "m3", "m2"]);
        assert!(t.at_latest());
        assert_eq!(model, t.rows(), "rows are decorated as if loaded at once");
        assert!(t.add_newer(&CLOCK, history(1), false).is_empty());
    }

    #[test]
    fn a_jump_to_a_message_in_the_newest_page_stays_at_the_newest() {
        let (mut t, mut model) = opened(false);
        play(&mut model, t.show_around(&CLOCK, history(3), false, false));
        assert!(t.at_latest());
    }

    #[test]
    fn paging_down_drops_the_oldest_past_the_window() {
        let (mut t, mut model) = opened(false);
        t.window_max = 4;
        let all = history(6);
        play(
            &mut model,
            t.show_around(&CLOCK, all[..3].to_vec(), false, true),
        );
        play(&mut model, t.add_newer(&CLOCK, all[3..].to_vec(), false));
        assert_eq!(ids(&model), ["m5", "m4", "m3", "m2"]);
        assert!(t.has_older(), "the dropped ones can load again");
        assert_eq!(model, t.rows());
    }

    #[test]
    fn only_our_newest_sent_text_message_is_editable() {
        let (mut t, mut model) = opened(true);
        let mut mine = msg("mine", None, NOW - HOUR);
        mine.status = Some(MessageStatus::Delivered);
        let theirs = msg("theirs", Some("Ana"), NOW - MIN);
        play(
            &mut model,
            t.show_latest(&CLOCK, vec![mine.clone(), theirs], false),
        );
        assert_eq!(
            t.last_editable(NOW).map(|m| m.id.as_str()),
            Some("mine"),
            "theirs is newer, but only ours can be edited"
        );
        assert!(
            t.last_editable(NOW + EDIT_WINDOW_MS).is_none(),
            "Signal allows edits for a day"
        );
        // Our newest is a failed send: nothing to edit (Telegram edits only the last one).
        let mut failed = msg("failed", None, NOW);
        failed.status = Some(MessageStatus::Failed);
        play(&mut model, t.add_newest(&CLOCK, failed));
        assert!(t.last_editable(NOW).is_none());
        let mut sticker = msg("sticker", None, NOW);
        sticker.extras.kind = MessageKind::Sticker;
        let (mut t, mut model) = opened(true);
        play(
            &mut model,
            t.show_latest(&CLOCK, vec![mine, sticker], false),
        );
        assert!(
            t.last_editable(NOW).is_none(),
            "a sticker has no text to edit"
        );
    }

    #[test]
    fn a_sticker_draws_its_image_as_a_sticker_and_a_photo_does_not() {
        let mut image = crate::attachments::tests::picture("s1", Some(512), Some(512));
        image.content_type = String::from("image/webp");
        let mut sticker = msg("st", Some("Ana"), NOW);
        sticker.extras.kind = MessageKind::Sticker;
        sticker.text = String::from("🧉");
        sticker.attachments = vec![image.clone()];
        let row = decorate(&CLOCK, false, &sticker, None);
        let media: serde_json::Value = serde_json::from_str(&row.attachments).unwrap();
        assert_eq!(media["album"]["sticker"], true);
        assert_eq!(row.text, "🧉", "the emoji stays, as the fallback");

        let mut photo = msg("ph", Some("Ana"), NOW);
        photo.attachments = vec![image];
        let row = decorate(&CLOCK, false, &photo, None);
        let media: serde_json::Value = serde_json::from_str(&row.attachments).unwrap();
        assert_eq!(media["album"]["sticker"], false);
    }

    fn opened_unread(unread: u32) -> (Timeline, Vec<MessageRow>) {
        let mut t = Timeline::default();
        let mut model = Vec::new();
        play(
            &mut model,
            t.open(Some(ChatId::try_from("chat-1").unwrap()), false, unread),
        );
        (t, model)
    }

    fn lines(rows: &[MessageRow]) -> Vec<(&str, &str)> {
        rows.iter()
            .filter(|r| !r.unread.is_empty())
            .map(|r| (r.key.as_str(), r.unread.as_str()))
            .collect()
    }

    #[test]
    fn the_unread_line_sits_above_the_unread_messages_and_skips_ours() {
        let (mut t, mut model) = opened_unread(2);
        let page = vec![
            msg("m0", Some("Ana"), NOW - 4 * MIN),
            msg("m1", Some("Ana"), NOW - 3 * MIN),
            msg("m2", Some("Ana"), NOW - 2 * MIN),
            msg("m3", None, NOW - MIN),
            msg("m4", Some("Ana"), NOW),
        ];
        play(&mut model, t.show_latest(&CLOCK, page, false));
        assert_eq!(lines(&model), [("m2", "2 unread messages")]);
        assert_eq!(t.unread_row(), Some(2));
        assert_eq!(model, t.rows());

        // New messages and a fresh reload of the newest leave it where it was.
        play(
            &mut model,
            t.add_newest(&CLOCK, msg("m5", Some("Ana"), NOW + MIN)),
        );
        assert_eq!(lines(&model), [("m2", "2 unread messages")]);
        play(&mut model, t.show_latest(&CLOCK, history(5), false));
        assert_eq!(lines(&model), [("m2", "2 unread messages")]);
    }

    #[test]
    fn the_unread_line_skips_calls_and_imported_history_as_the_count_does() {
        let (mut t, mut model) = opened_unread(1);
        let mut call = msg("m1", Some("Ana"), NOW - 2 * MIN);
        call.extras.kind = MessageKind::Call;
        let mut imported = msg("m2", Some("Ana"), NOW - MIN);
        imported.extras.imported_from = Some(String::from("telegram"));
        let page = vec![msg("m0", Some("Ana"), NOW - 3 * MIN), call, imported];
        play(&mut model, t.show_latest(&CLOCK, page, false));
        assert_eq!(lines(&model), [("m0", "1 unread message")]);
    }

    #[test]
    fn nothing_unread_draws_no_line() {
        let (mut t, mut model) = opened_unread(0);
        play(&mut model, t.show_latest(&CLOCK, history(5), false));
        assert!(lines(&model).is_empty());
        assert_eq!(t.unread_row(), None);
    }

    #[test]
    fn one_unread_message_says_so_in_the_singular() {
        let (mut t, mut model) = opened_unread(1);
        play(&mut model, t.show_latest(&CLOCK, history(3), false));
        assert_eq!(lines(&model), [("m2", "1 unread message")]);
    }

    #[test]
    fn the_unread_line_is_found_in_an_older_page() {
        let all = history(6);
        let (mut t, mut model) = opened_unread(4);
        play(&mut model, t.show_latest(&CLOCK, all[3..].to_vec(), true));
        assert!(lines(&model).is_empty());
        assert_eq!(t.unread_row(), None);
        play(&mut model, t.add_older(&CLOCK, all[..3].to_vec(), false));
        assert_eq!(lines(&model), [("m2", "4 unread messages")]);
        assert_eq!(model, t.rows());
    }

    #[test]
    fn after_a_jump_older_pages_are_not_counted() {
        let all = history(6);
        let (mut t, mut model) = opened_unread(5);
        play(&mut model, t.show_latest(&CLOCK, all[4..].to_vec(), true));
        play(
            &mut model,
            t.show_around(&CLOCK, all[1..3].to_vec(), true, true),
        );
        play(&mut model, t.add_older(&CLOCK, all[..1].to_vec(), false));
        assert!(lines(&model).is_empty());
    }

    #[test]
    fn opening_another_chat_forgets_the_line() {
        let (mut t, mut model) = opened_unread(2);
        play(&mut model, t.show_latest(&CLOCK, history(4), false));
        assert_eq!(t.unread_row(), Some(1));
        play(
            &mut model,
            t.open(Some(ChatId::try_from("chat-1").unwrap()), false, 0),
        );
        play(&mut model, t.show_latest(&CLOCK, history(4), false));
        assert!(lines(&model).is_empty());
    }

    #[test]
    fn plain_text_puts_the_names_where_the_placeholders_were() {
        let mut m = msg("m1", Some("Lucía"), NOW);
        m.text = "😬 \u{FFFC} y \u{FFFC}, ¿vienen?".into();
        m.extras.mentions = vec![
            lunfa_core::Mention {
                start: 3,
                length: 1,
                name: "Ana".into(),
                is_me: false,
                recipient: None,
            },
            lunfa_core::Mention {
                start: 7,
                length: 1,
                name: "You".into(),
                is_me: true,
                recipient: None,
            },
        ];
        assert_eq!(plain_text(&m), "😬 @Ana y @You, ¿vienen?");
    }

    #[test]
    fn a_running_group_call_says_so_and_an_ended_one_does_not() {
        let mut call = msg("m1", Some("Martín"), NOW);
        call.extras.kind = MessageKind::Call;
        call.extras.call_active = true;
        let row = decorate(&CLOCK, true, &call, None);
        let extras: serde_json::Value = serde_json::from_str(&row.extras).unwrap();
        assert_eq!(extras["callActive"], true);
        call.extras.call_active = false;
        call.extras.call_ended_at_ms = Some(NOW);
        assert!(decorate(&CLOCK, true, &call, None).extras.is_empty());
    }
}
