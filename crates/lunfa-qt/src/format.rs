//! Text the window shows for times, days and avatars.
//!
//! Formatting lives here, not in QML, so it has tests. Times are shown in the
//! computer's time zone: the [`Clock`] says what "now" is and how to turn an instant into
//! local time, so tests can pin both.

use jiff::Timestamp;
use jiff::civil::{Date, DateTime};
use jiff::tz::TimeZone;

/// How many avatar colours QML has (`Theme.tints`). Keep the two in step.
pub(crate) const TINT_COUNT: u32 = 8;

/// Gives the current time and the local time of an instant.
pub(crate) trait Clock: std::fmt::Debug {
    /// Milliseconds since the Unix epoch.
    fn now_ms(&self) -> u64;
    /// The time zone times are shown in.
    fn zone(&self) -> TimeZone;

    /// The local date and time of an instant (ms since the epoch); `None` if it is out of
    /// range.
    fn local(&self, ms: u64) -> Option<DateTime> {
        let ms = i64::try_from(ms).ok()?;
        let instant = Timestamp::from_millisecond(ms).ok()?;
        Some(instant.to_zoned_datetime(self.zone()).datetime())
    }
}

/// The computer's clock and time zone.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct LocalClock;

impl Clock for LocalClock {
    fn now_ms(&self) -> u64 {
        u64::try_from(Timestamp::now().as_millisecond()).unwrap_or(0)
    }

    fn zone(&self) -> TimeZone {
        // jiff caches the system zone and notices when it changes.
        TimeZone::system()
    }
}

fn local_date(clock: &dyn Clock, ms: u64) -> Option<Date> {
    clock.local(ms).map(|t| t.date())
}

fn today(clock: &dyn Clock) -> Option<Date> {
    local_date(clock, clock.now_ms())
}

/// Whole days from `day` to `today` (negative if `day` is later).
fn days_before(day: Date, today: Date) -> i64 {
    day.until(today)
        .map(|span| i64::from(span.get_days()))
        .unwrap_or(0)
}

/// The local day of an instant, to tell whether two messages share a day.
pub(crate) fn day_of(clock: &dyn Clock, ms: u64) -> Option<Date> {
    local_date(clock, ms)
}

/// A message's time: `14:05`.
pub(crate) fn message_time(clock: &dyn Clock, ms: u64) -> String {
    clock
        .local(ms)
        .map(|t| t.strftime("%H:%M").to_string())
        .unwrap_or_default()
}

/// The time in a chat-list row: `14:05` today, `Yesterday`, the weekday within the last
/// week, else `28/11/26`.
pub(crate) fn list_time(clock: &dyn Clock, ms: u64) -> String {
    let (Some(when), Some(today)) = (clock.local(ms), today(clock)) else {
        return String::new();
    };
    match days_before(when.date(), today) {
        // A clock that is a little ahead still says "today".
        ..=0 => when.strftime("%H:%M").to_string(),
        1 => String::from("Yesterday"),
        2..=6 => when.strftime("%a").to_string(),
        _ => when.strftime("%d/%m/%y").to_string(),
    }
}

/// When a scheduled send goes: `Today, 20:00`, `Tomorrow, 09:00`, else `Mon 28 Dec,
/// 09:00` (with the year when it isn't this year's).
pub(crate) fn schedule_time(clock: &dyn Clock, ms: u64) -> String {
    let (Some(when), Some(today)) = (clock.local(ms), today(clock)) else {
        return String::new();
    };
    let time = when.strftime("%H:%M");
    match days_before(when.date(), today) {
        0 => format!("Today, {time}"),
        -1 => format!("Tomorrow, {time}"),
        1 => format!("Yesterday, {time}"),
        _ if when.year() == today.year() => format!("{}, {time}", when.strftime("%a %-d %b")),
        _ => format!("{}, {time}", when.strftime("%a %-d %b %Y")),
    }
}

/// The header above a day's first message: `Today`, `Yesterday`, `2 December`, or
/// `2 December 2025` for another year.
pub(crate) fn day_label(clock: &dyn Clock, ms: u64) -> String {
    let (Some(day), Some(today)) = (local_date(clock, ms), today(clock)) else {
        return String::new();
    };
    match days_before(day, today) {
        ..=0 => String::from("Today"),
        1 => String::from("Yesterday"),
        _ if day.year() == today.year() => day.strftime("%-d %B").to_string(),
        _ => day.strftime("%-d %B %Y").to_string(),
    }
}

/// Up to two letters for an avatar: the first letters of the first two words.
pub(crate) fn initials(title: &str) -> String {
    let letters: String = title
        .split_whitespace()
        .filter_map(|word| word.chars().find(|c| c.is_alphanumeric()))
        .take(2)
        .flat_map(char::to_uppercase)
        .collect();
    if letters.is_empty() {
        String::from("?")
    } else {
        letters
    }
}

/// A stable avatar colour for an id or a name, `0..TINT_COUNT` (FNV-1a).
pub(crate) fn tint(key: &str) -> i32 {
    let hash = key.bytes().fold(0x811c_9dc5_u32, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    });
    i32::try_from(hash % TINT_COUNT).unwrap_or(0)
}

/// Unread counts stop here: presage's backend caps them (`lunfa-presage`, `UNREAD_CAP`).
const UNREAD_CAP: u32 = 999;

/// The disappearing-message timers the menu offers, in seconds, as Signal offers them
/// (#38): 30 seconds to 4 weeks.
pub(crate) const TIMER_CHOICES: [u32; 7] = [
    30,
    5 * 60,
    60 * 60,
    8 * 60 * 60,
    24 * 60 * 60,
    7 * 24 * 60 * 60,
    4 * 7 * 24 * 60 * 60,
];

/// A disappearing-message timer in words, in its largest whole unit: "1 week", "8 hours",
/// "90 seconds" (as the core's notices word it).
pub(crate) fn timer_words(seconds: u32) -> String {
    const UNITS: [(u32, &str); 5] = [
        (7 * 24 * 60 * 60, "week"),
        (24 * 60 * 60, "day"),
        (60 * 60, "hour"),
        (60, "minute"),
        (1, "second"),
    ];
    let (size, unit) = UNITS
        .into_iter()
        .find(|(size, _)| seconds.is_multiple_of(*size))
        .unwrap_or((1, "second"));
    let n = seconds / size;
    format!("{n} {unit}{}", if n == 1 { "" } else { "s" })
}

/// An unread badge: empty for none, the count, or "999+" at the core's cap (the real
/// count may be higher).
pub(crate) fn unread_badge(count: u32) -> String {
    match count {
        0 => String::new(),
        n if n >= UNREAD_CAP => format!("{UNREAD_CAP}+"),
        n => n.to_string(),
    }
}

/// Names as a short list: "Ana", "Ana and Lucas", "Ana, Lucas and Tomi", then
/// "Ana, Lucas and 3 others" from four on.
pub(crate) fn names_list(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [a, b] => format!("{a} and {b}"),
        [a, b, c] => format!("{a}, {b} and {c}"),
        [a, b, rest @ ..] => format!("{a}, {b} and {} others", rest.len()),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use jiff::tz::{Offset, TimeZone};

    /// A clock stopped at one instant, in a fixed time zone.
    #[derive(Debug, Clone, Copy)]
    pub(crate) struct FixedClock {
        pub(crate) now_ms: u64,
        pub(crate) offset_hours: i8,
    }

    impl Clock for FixedClock {
        fn now_ms(&self) -> u64 {
            self.now_ms
        }

        fn zone(&self) -> TimeZone {
            TimeZone::fixed(Offset::constant(self.offset_hours))
        }
    }

    /// 06/12/2026 12:00 UTC (a Sunday), seen from UTC+1 (13:00 local).
    pub(crate) const NOW: u64 = lunfa_core::DEMO_STATIC_NOW_MS;
    pub(crate) const CLOCK: FixedClock = FixedClock {
        now_ms: NOW,
        offset_hours: 1,
    };
    pub(crate) const HOUR: u64 = 3_600_000;
    pub(crate) const DAY: u64 = 24 * HOUR;

    #[test]
    fn message_times_are_local() {
        assert_eq!(message_time(&CLOCK, NOW), "13:00");
        let utc = FixedClock {
            offset_hours: 0,
            ..CLOCK
        };
        assert_eq!(message_time(&utc, NOW), "12:00");
    }

    #[test]
    fn list_times_get_coarser_with_age() {
        assert_eq!(list_time(&CLOCK, NOW - HOUR), "12:00");
        assert_eq!(
            list_time(&CLOCK, NOW + HOUR),
            "14:00",
            "slightly ahead: today"
        );
        assert_eq!(list_time(&CLOCK, NOW - DAY), "Yesterday");
        assert_eq!(list_time(&CLOCK, NOW - 3 * DAY), "Thu");
        assert_eq!(list_time(&CLOCK, NOW - 10 * DAY), "26/11/26");
    }

    #[test]
    fn local_midnight_decides_the_day() {
        // 23:30 UTC on the 5th is 00:30 on the 6th at UTC+1: today, not yesterday.
        let late = NOW - 12 * HOUR - 30 * 60_000;
        assert_eq!(day_label(&CLOCK, late), "Today");
        assert_eq!(day_label(&CLOCK, late - HOUR), "Yesterday");
    }

    #[test]
    fn day_labels() {
        assert_eq!(day_label(&CLOCK, NOW), "Today");
        assert_eq!(day_label(&CLOCK, NOW - 4 * DAY), "2 December");
        assert_eq!(day_label(&CLOCK, NOW - 400 * DAY), "1 November 2025");
    }

    #[test]
    fn names_list_says_others_from_four_on() {
        assert_eq!(names_list(&[]), "");
        assert_eq!(names_list(&["Ana"]), "Ana");
        assert_eq!(names_list(&["Ana", "Lucas"]), "Ana and Lucas");
        assert_eq!(names_list(&["Ana", "Lucas", "Tomi"]), "Ana, Lucas and Tomi");
        assert_eq!(
            names_list(&["Ana", "Lucas", "Tomi", "Nacho"]),
            "Ana, Lucas and 2 others"
        );
    }

    #[test]
    fn initials_of_names() {
        assert_eq!(initials("Ana Pérez"), "AP");
        assert_eq!(initials("asado del sábado"), "AD");
        assert_eq!(initials("Mamá"), "M");
        assert_eq!(initials("  ¡Hola! mundo"), "HM");
        assert_eq!(initials(""), "?");
        assert_eq!(initials("🙂"), "?");
    }

    #[test]
    fn tints_are_stable_and_in_range() {
        assert_eq!(tint("chat-ana"), tint("chat-ana"));
        let max = i32::try_from(TINT_COUNT).unwrap();
        for key in ["", "a", "chat-ana", "chat-grupo", "Lucía"] {
            assert!((0..max).contains(&tint(key)), "{key}");
        }
    }

    #[test]
    fn unread_badges_stop_at_the_cap() {
        assert_eq!(unread_badge(0), "");
        assert_eq!(unread_badge(1), "1");
        assert_eq!(unread_badge(998), "998");
        assert_eq!(unread_badge(999), "999+", "999 is the cap: maybe more");
        assert_eq!(unread_badge(5000), "999+");
    }

    #[test]
    fn schedule_times_name_the_day() {
        assert_eq!(schedule_time(&CLOCK, NOW + 7 * HOUR), "Today, 20:00");
        assert_eq!(schedule_time(&CLOCK, NOW + 20 * HOUR), "Tomorrow, 09:00");
        assert_eq!(schedule_time(&CLOCK, NOW + 2 * DAY), "Tue 8 Dec, 13:00");
    }
}
