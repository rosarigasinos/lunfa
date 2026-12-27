//! Scheduled sends (#39): schedule the composer's text for later, and see, send now, edit
//! or drop what waits in the open chat.
//!
//! The core keeps the schedules and sends them while Lunfa runs. The hub keeps a copy per
//! account (asked for with every chat list) to draw the header's 🕓 chip and the list, and
//! says so when one was missed or failed: then the person decides.

use jiff::civil::{Date, DateTime, Time};
use lunfa_core::{SCHEDULE_MIN_AHEAD_MS, ScheduleId, ScheduleState, ScheduledSend};

use super::*;

/// How many days ahead the dialog offers, today included.
const SCHEDULE_DAYS: i64 = 30;

/// A choice in the schedule dialog: a local day and time.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
struct Slot {
    label: String,
    date: String,
    hour: i8,
    minute: i8,
}

/// What the schedule dialog offers, as JSON for QML: `presets` ("In 1 hour", "Tonight,
/// 20:00", "Tomorrow, 09:00") and the `days` to pick from (`{label, date}`).
pub(super) fn schedule_options(hub: &UiHub) -> String {
    let clock = &*hub.clock;
    let Some(now) = clock.local(clock.now_ms()) else {
        return String::from("{}");
    };
    let today = now.date();
    let mut presets = Vec::new();
    // In an hour, rounded up to the next 5 minutes.
    if let Some(later) =
        round_up_5(now).and_then(|t| t.checked_add(jiff::Span::new().hours(1)).ok())
    {
        presets.push(Slot {
            label: String::from("In 1 hour"),
            date: later.date().to_string(),
            hour: later.hour(),
            minute: later.minute(),
        });
    }
    if now.hour() < 19 {
        presets.push(Slot {
            label: String::from("Tonight, 20:00"),
            date: today.to_string(),
            hour: 20,
            minute: 0,
        });
    }
    if let Ok(tomorrow) = today.tomorrow() {
        presets.push(Slot {
            label: String::from("Tomorrow, 09:00"),
            date: tomorrow.to_string(),
            hour: 9,
            minute: 0,
        });
    }
    let days: Vec<serde_json::Value> = (0..SCHEDULE_DAYS)
        .filter_map(|n| today.checked_add(jiff::Span::new().days(n)).ok())
        .map(|day| {
            let label = match day.since(today).map(|s| s.get_days()).unwrap_or(0) {
                0 => String::from("Today"),
                1 => String::from("Tomorrow"),
                _ => day.strftime("%a %-d %b").to_string(),
            };
            serde_json::json!({ "label": label, "date": day.to_string() })
        })
        .collect();
    serde_json::json!({ "presets": presets, "days": days }).to_string()
}

fn round_up_5(t: DateTime) -> Option<DateTime> {
    let extra = (5 - i64::from(t.minute()) % 5) % 5;
    let t = t.with().second(0).subsec_nanosecond(0).build().ok()?;
    t.checked_add(jiff::Span::new().minutes(extra)).ok()
}

/// The instant of local `date` (YYYY-MM-DD) at `hour`:`minute`, if it is far enough ahead
/// for the core; else why not, for people.
fn send_at(hub: &UiHub, date: &str, hour: i32, minute: i32) -> Result<u64, String> {
    let date: Date = date.parse().map_err(|_| String::from("Pick a day."))?;
    let time = Time::new(
        i8::try_from(hour).unwrap_or(-1),
        i8::try_from(minute).unwrap_or(-1),
        0,
        0,
    )
    .map_err(|_| String::from("Pick a time."))?;
    let instant = hub
        .clock
        .zone()
        .to_timestamp(date.to_datetime(time))
        .map_err(|_| String::from("That time doesn't exist here."))?;
    let ms =
        u64::try_from(instant.as_millisecond()).map_err(|_| String::from("Pick a later time."))?;
    if ms < hub.clock.now_ms().saturating_add(SCHEDULE_MIN_AHEAD_MS) {
        return Err(String::from("Pick a time at least a minute from now."));
    }
    Ok(ms)
}

/// Schedules `text` for the open chat at local `date` `hour`:`minute`, with the picked
/// files if any (the text is then their caption, and may be empty). Returns whether it
/// was taken (the composer then clears); says why not otherwise.
pub(super) fn schedule_send(
    hub: &mut UiHub,
    text: String,
    date: String,
    hour: i32,
    minute: i32,
) -> bool {
    let text = text.trim().to_owned();
    if text.is_empty() && hub.picked.is_empty() {
        return false;
    }
    // A schedule keeps no view-once flag: it would go as a normal photo, to keep.
    if hub.picked_once && !hub.picked.is_empty() {
        hub.report_error(
            None,
            String::from(
                "A view-once photo can't be scheduled: send it now, or turn view-once off.",
            ),
        );
        return false;
    }
    // A schedule keeps no mentions: the names go as typed.
    super::mentions::clear_picked(hub);
    let chars = text.chars().count();
    if chars > TEXT_MAX_CHARS {
        hub.report_error(
            None,
            format!("The message is too long: {chars} characters, the most is {TEXT_MAX_CHARS}."),
        );
        return false;
    }
    let send_at_ms = match send_at(hub, &date, hour, minute) {
        Ok(ms) => ms,
        Err(why) => {
            hub.report_error(None, why);
            return false;
        }
    };
    let (Some(account), Some(chat)) = (hub.account.clone(), hub.timeline.chat().cloned()) else {
        return false;
    };
    // The core reads the files now and keeps them encrypted until they go.
    let files = hub.take_picked();
    let request_id = hub.request_id();
    hub.pending.insert(request_id, Pending::Schedule);
    hub.submit(Command::ScheduleSend {
        request_id,
        account,
        chat,
        text,
        files,
        quote: None,
        send_at_ms,
    });
    true
}

/// A schedule of the open chat, as the edit dialog starts: `{text, date, hour, minute}`.
pub(super) fn scheduled_fields(hub: &UiHub, key: &str) -> String {
    let Some(s) = hub.find_scheduled(key) else {
        return String::from("{}");
    };
    let Some(when) = hub.clock.local(s.send_at_ms) else {
        return String::from("{}");
    };
    serde_json::json!({
        "text": s.text,
        "date": when.date().to_string(),
        "hour": when.hour(),
        "minute": when.minute(),
    })
    .to_string()
}

pub(super) fn edit_scheduled(
    hub: &mut UiHub,
    key: String,
    text: String,
    date: String,
    hour: i32,
    minute: i32,
) -> bool {
    let text = text.trim().to_owned();
    let Some((id, has_files)) = hub
        .find_scheduled(&key)
        .map(|s| (s.id.clone(), !s.files.is_empty()))
    else {
        return false;
    };
    // With files the caption may go; without, there'd be nothing to send.
    if text.is_empty() && !has_files {
        return false;
    }
    let send_at_ms = match send_at(hub, &date, hour, minute) {
        Ok(ms) => ms,
        Err(why) => {
            hub.report_error(None, why);
            return false;
        }
    };
    let Some(account) = hub.account.clone() else {
        return false;
    };
    let request_id = hub.request_id();
    hub.pending.insert(request_id, Pending::Schedule);
    hub.submit(Command::EditScheduled {
        request_id,
        account,
        id,
        text,
        send_at_ms,
    });
    true
}

pub(super) fn send_scheduled_now(hub: &mut UiHub, key: String) {
    let (Some(id), Some(account)) = (
        hub.find_scheduled(&key).map(|s| s.id.clone()),
        hub.account.clone(),
    ) else {
        return;
    };
    // If this try fails too, say so again.
    hub.schedules_told.remove(&(account.clone(), id.clone()));
    let request_id = hub.request_id();
    hub.pending
        .insert(request_id, Pending::SendScheduledNow(id.clone()));
    hub.submit(Command::SendScheduledNow {
        request_id,
        account,
        id,
    });
}

pub(super) fn cancel_scheduled(hub: &mut UiHub, key: String) {
    let (Some(id), Some(account)) = (
        hub.find_scheduled(&key).map(|s| s.id.clone()),
        hub.account.clone(),
    ) else {
        return;
    };
    let request_id = hub.request_id();
    hub.pending.insert(request_id, Pending::Schedule);
    hub.submit(Command::CancelScheduled {
        request_id,
        account,
        id,
    });
}

/// One schedule as the list draws it.
#[derive(serde::Serialize)]
struct Row<'a> {
    key: &'a str,
    text: &'a str,
    when: String,
    /// `waiting`, `missed` or `failed`.
    state: &'static str,
    /// Why it wasn't sent, for people; "" while waiting.
    problem: String,
    /// The files that go with it: "📎 plan.pdf · 2.0 KB", "📎 2 files · 3.1 MB"; "" for none.
    files: String,
    /// Their names, one per line, for the tooltip.
    file_names: String,
}

/// The list's line for a schedule's files.
fn files_line(files: &[lunfa_core::ScheduledFile]) -> String {
    let size: u64 = files.iter().map(|f| f.size_bytes).sum();
    let size = crate::attachments::size_text(size);
    match files {
        [] => String::new(),
        [one] => format!("📎 {} · {size}", one.name),
        many => format!("📎 {} files · {size}", many.len()),
    }
}

impl UiHub {
    fn find_scheduled(&self, key: &str) -> Option<&ScheduledSend> {
        let account = self.account.as_ref()?;
        self.scheduled
            .get(account)?
            .iter()
            .find(|s| s.id.as_str() == key && Some(&s.chat) == self.timeline.chat())
    }

    /// Asks for `account`'s schedules; done with every chat list.
    pub(super) fn list_scheduled(&mut self, account: AccountId) {
        let request_id = self.request_id();
        self.pending.insert(request_id, Pending::Schedule);
        self.submit(Command::ListScheduled {
            request_id,
            account,
        });
    }

    /// `account`'s whole list arrived.
    pub(super) fn scheduled_listed(&mut self, account: AccountId, list: Vec<ScheduledSend>) {
        let attention: Vec<ScheduledSend> = list
            .iter()
            .filter(|s| !matches!(s.state, ScheduleState::Waiting))
            .cloned()
            .collect();
        self.scheduled.insert(account.clone(), list);
        for s in attention {
            self.scheduled_needs_you(&account, &s);
        }
        self.sync_scheduled();
    }

    /// One schedule is new or changed.
    pub(super) fn schedule_upserted(&mut self, account: AccountId, s: ScheduledSend, pushed: bool) {
        if pushed && !matches!(s.state, ScheduleState::Waiting) {
            self.scheduled_needs_you(&account, &s);
        }
        let list = self.scheduled.entry(account).or_default();
        match list.iter_mut().find(|x| x.id == s.id) {
            Some(old) => *old = s,
            None => list.push(s),
        }
        list.sort_by_key(|s| s.send_at_ms);
        self.sync_scheduled();
    }

    /// One schedule is gone (sent, or dropped).
    pub(super) fn scheduled_gone(&mut self, account: &AccountId, id: &ScheduleId) {
        if let Some(list) = self.scheduled.get_mut(account) {
            list.retain(|s| &s.id != id);
        }
        self.sync_scheduled();
    }

    /// A schedule was missed or failed: say so, naming the chat, once per schedule.
    fn scheduled_needs_you(&mut self, account: &AccountId, s: &ScheduledSend) {
        if !self.schedules_told.insert((account.clone(), s.id.clone())) {
            return;
        }
        let to = self
            .chats
            .get(&s.chat)
            .filter(|_| self.account.as_ref() == Some(account))
            .map(|c| format!(" to {}", c.title))
            .unwrap_or_default();
        let what = match &s.state {
            ScheduleState::Failed { .. } => "couldn't be sent",
            _ => "wasn't sent: Lunfa was closed at its time",
        };
        self.report_error(
            None,
            format!("A scheduled message{to} {what}. Open the chat's 🕓 to send it now, edit or drop it."),
        );
    }

    /// Redraws the open chat's schedules: the 🕓 chip and its list.
    pub(super) fn sync_scheduled(&mut self) {
        let list = match (self.account.as_ref(), self.timeline.chat()) {
            (Some(account), Some(chat)) => self
                .scheduled
                .get(account)
                .map(|all| all.iter().filter(|s| &s.chat == chat).collect::<Vec<_>>())
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        let unlinked = self.shown_unlinked();
        let rows: Vec<Row<'_>> = list
            .iter()
            .map(|s| Row {
                key: s.id.as_str(),
                text: &s.text,
                when: format::schedule_time(&*self.clock, s.send_at_ms),
                state: match s.state {
                    ScheduleState::Waiting => "waiting",
                    ScheduleState::Missed => "missed",
                    ScheduleState::Failed { .. } => "failed",
                },
                problem: match &s.state {
                    // The core refuses its send while unlinked (#50): say so before.
                    ScheduleState::Waiting if unlinked => {
                        String::from("Paused until you link this computer again")
                    }
                    ScheduleState::Waiting => String::new(),
                    ScheduleState::Missed => String::from("Missed: Lunfa was closed at its time"),
                    ScheduleState::Failed { error } => format!("Not sent: {error}"),
                },
                files: files_line(&s.files),
                file_names: s
                    .files
                    .iter()
                    .map(|f| f.name.as_str())
                    .collect::<Vec<_>>()
                    .join("\n"),
            })
            .collect();
        let needs = i32::try_from(
            list.iter()
                .filter(|s| !matches!(s.state, ScheduleState::Waiting))
                .count(),
        )
        .unwrap_or(i32::MAX);
        let count = i32::try_from(list.len()).unwrap_or(i32::MAX);
        let json = serde_json::to_string(&rows).unwrap_or_else(|_| String::from("[]"));
        let changed = self.chat_scheduled != json
            || self.chat_scheduled_count != count
            || self.chat_scheduled_attention != needs;
        if changed {
            self.chat_scheduled = json;
            self.chat_scheduled_count = count;
            self.chat_scheduled_attention = needs;
            self.chat_scheduled_changed();
        }
    }
}
