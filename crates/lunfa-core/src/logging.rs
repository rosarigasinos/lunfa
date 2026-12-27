//! What may reach the logs.
//!
//! Lunfa's own code never logs message text, phone numbers or keys
//! (`research/rust-best-practices.md` §8). The libraries under it are not as careful:
//! libsignal-service logs whole message bodies at `debug` and `trace` (for example
//! `src/sender.rs`, "not syncing to self", at rev bd40cb4). So the binaries pass every
//! log event through [`may_log`]: Lunfa's own crates at any level the user asks for,
//! everything else at `info` or above only.
//!
//! Some libraries also log who someone is: presage logs "trusting new identity" with the
//! sender's whole service id at `warn` (`presage-store-sqlite`'s `protocol.rs`), so a
//! filter by level can't keep it out. So every line is also passed through [`redact`]
//! before it is written ([`redacting_stderr`], and the memory below): it hides service
//! ids (any UUID) and phone numbers, whoever logged them.
//!
//! The binaries also keep this run's newest lines in memory ([`memory_layer`]), for the
//! startup screen's Show log ([`Command::GetLog`](crate::Command::GetLog)). Nothing is
//! written to disk for it.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::sync::{Mutex, PoisonError};

use tracing::{Level, Metadata, Subscriber};
use tracing_subscriber::Layer;
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::registry::LookupSpan;

use crate::api::LOG_LINES_MAX;

/// This run's newest log lines, oldest first, at most [`LOG_LINES_MAX`].
static LINES: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());

/// Whether an event or span may be logged, whatever level the user asked for.
///
/// ```
/// use tracing::Level;
/// // Lunfa's crates log at any level; libraries only at info and above.
/// assert!(lunfa_core::logging::target_may_log("lunfa_presage", Level::TRACE));
/// assert!(!lunfa_core::logging::target_may_log("libsignal_service::sender", Level::DEBUG));
/// assert!(lunfa_core::logging::target_may_log("presage::manager", Level::WARN));
/// ```
#[must_use]
pub fn may_log(metadata: &Metadata<'_>) -> bool {
    target_may_log(metadata.target(), *metadata.level())
}

/// [`may_log`] for a target and level.
#[must_use]
pub fn target_may_log(target: &str, level: Level) -> bool {
    is_lunfa(target) || level <= Level::INFO
}

fn is_lunfa(target: &str) -> bool {
    let krate = target.split("::").next().unwrap_or(target);
    krate == "lunfa" || krate.starts_with("lunfa_")
}

/// A layer that keeps the newest [`LOG_LINES_MAX`] lines at `info` and above in memory,
/// for [`recent_lines`]. Add it next to the [`may_log`] filter, which applies to it too.
///
/// ```
/// use tracing_subscriber::layer::SubscriberExt as _;
///
/// let subscriber = tracing_subscriber::registry()
///     .with(tracing_subscriber::filter::filter_fn(lunfa_core::logging::may_log))
///     .with(lunfa_core::logging::memory_layer());
/// tracing::subscriber::with_default(subscriber, || tracing::info!("kept in memory"));
/// let lines = lunfa_core::logging::recent_lines(10);
/// assert!(lines.iter().any(|line| line.ends_with("kept in memory")));
/// ```
#[must_use]
pub fn memory_layer<S>() -> impl Layer<S>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    tracing_subscriber::fmt::layer()
        .with_ansi(false)
        .with_writer(|| LineWriter(Vec::new()))
        .with_filter(LevelFilter::INFO)
}

/// The newest `limit` lines kept by [`memory_layer`], oldest first. Empty when no
/// memory layer is installed.
#[must_use]
pub fn recent_lines(limit: usize) -> Vec<String> {
    let lines = LINES.lock().unwrap_or_else(PoisonError::into_inner);
    let skip = lines.len().saturating_sub(limit);
    lines.iter().skip(skip).cloned().collect()
}

/// What a service id (a UUID) becomes in the logs.
pub const REDACTED_ID: &str = "[id]";
/// What a phone number becomes in the logs.
pub const REDACTED_PHONE: &str = "[phone]";
/// The fewest digits after a `+` that count as a phone number. E.164 numbers have 8 to
/// 15 digits with the country code; 6 also catches a short one cut by a log line.
const PHONE_DIGITS_MIN: usize = 6;

/// `text` with every UUID (a service id: an ACI, or a PNI after `PNI:`) and every phone
/// number (`+` and at least six digits, spaces and dashes allowed between them) replaced
/// by [`REDACTED_ID`] and [`REDACTED_PHONE`]. Hex digits of either case count; a UUID
/// inside a longer run of hex digits or letters is left as it is (it isn't one).
///
/// ```
/// use lunfa_core::logging::redact;
/// assert_eq!(
///     redact("trusting new identity address=Aci(3f9c2c1e-77b0-4c4a-9a51-0d6c2a1b9e44).1"),
///     "trusting new identity address=Aci([id]).1",
/// );
/// assert_eq!(redact("to +31 6 1234-5678 now"), "to [phone] now");
/// assert_eq!(redact("sent at 1735300000000"), "sent at 1735300000000");
/// ```
#[must_use]
pub fn redact(text: &str) -> Cow<'_, str> {
    let bytes = text.as_bytes();
    let mut out: Option<String> = None;
    let mut copied = 0;
    let mut i = 0;
    let mut before: Option<u8> = None;
    while let (Some(&byte), Some(rest)) = (bytes.get(i), bytes.get(i..)) {
        let found = if byte == b'+' {
            phone_len(rest).map(|len| (len, REDACTED_PHONE))
        } else if byte == b'%'
            && rest
                .get(1..3)
                .is_some_and(|code| code.eq_ignore_ascii_case(b"2B"))
        {
            // A URL-encoded `+`.
            rest.get(2..)
                .and_then(phone_len)
                .map(|len| (len + 2, REDACTED_PHONE))
        } else if byte.is_ascii_hexdigit() && !before.is_some_and(is_word) {
            uuid_len(rest)
                .or_else(|| hex_run_len(rest))
                .map(|len| (len, REDACTED_ID))
        } else {
            None
        };
        match found {
            Some((len, with)) => {
                // Both ends are ASCII bytes, so on char boundaries.
                let out = out.get_or_insert_with(|| String::with_capacity(text.len()));
                out.push_str(text.get(copied..i).unwrap_or_default());
                out.push_str(with);
                i += len;
                copied = i;
                before = bytes.get(i - 1).copied();
            }
            None => {
                before = Some(byte);
                i += 1;
            }
        }
    }
    match out {
        None => Cow::Borrowed(text),
        Some(mut out) => {
            out.push_str(text.get(copied..).unwrap_or_default());
            Cow::Owned(out)
        }
    }
}

fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// The length of the UUID `bytes` starts with (8-4-4-4-12 hex digits not followed by
/// another letter or digit), if it starts with one.
fn uuid_len(bytes: &[u8]) -> Option<usize> {
    const GROUPS: [usize; 5] = [8, 4, 4, 4, 12];
    let mut at = 0;
    for (n, group) in GROUPS.into_iter().enumerate() {
        if n > 0 {
            if bytes.get(at) != Some(&b'-') {
                return None;
            }
            at += 1;
        }
        let digits = bytes.get(at..at + group)?;
        if !digits.iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        at += group;
    }
    match bytes.get(at) {
        Some(&next) if is_word(next) => None,
        _ => Some(at),
    }
}

/// The fewest hex digits in a row that count as an id: an undashed UUID (32), a group
/// id (64, as in `group:<hex>` chat ids), or a key's hex.
const HEX_RUN_MIN: usize = 32;

/// The length of the run of at least [`HEX_RUN_MIN`] hex digits `bytes` starts with,
/// not followed by another letter or digit, if it starts with one.
fn hex_run_len(bytes: &[u8]) -> Option<usize> {
    let len = bytes
        .iter()
        .take_while(|byte| byte.is_ascii_hexdigit())
        .count();
    if len < HEX_RUN_MIN || bytes.get(len).is_some_and(|&next| is_word(next)) {
        return None;
    }
    Some(len)
}

/// The length of the phone number `bytes` starts with (`+`, then digits with single
/// spaces or dashes between them, at least [`PHONE_DIGITS_MIN`] digits), if it does.
fn phone_len(bytes: &[u8]) -> Option<usize> {
    let mut digits = 0;
    let mut end = 1;
    let mut at = 1;
    while let Some(&byte) = bytes.get(at) {
        if byte.is_ascii_digit() {
            digits += 1;
            at += 1;
            end = at;
        } else if (byte == b' ' || byte == b'-')
            && digits > 0
            && bytes.get(at + 1).is_some_and(u8::is_ascii_digit)
        {
            at += 1;
        } else {
            break;
        }
    }
    (digits >= PHONE_DIGITS_MIN).then_some(end)
}

/// Makes a panic's message go through [`redact`] too: the default hook prints it to
/// stderr as it is, and a panic message can hold whatever value was being handled. Call
/// once at start, in each binary.
pub fn redact_panics() {
    std::panic::set_hook(Box::new(|info| {
        let place = info
            .location()
            .map(|at| format!(" at {}:{}", at.file(), at.line()))
            .unwrap_or_default();
        let message = info
            .payload()
            .downcast_ref::<&str>()
            .map(|text| (*text).to_owned())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "(no message)".to_owned());
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("unnamed");
        // As the default hook: a backtrace only when RUST_BACKTRACE asks for one, and
        // redacted like the message.
        let backtrace = std::backtrace::Backtrace::capture();
        let backtrace = match backtrace.status() {
            std::backtrace::BacktraceStatus::Captured => format!("stack backtrace:\n{backtrace}\n"),
            _ => "note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace\n"
                .to_owned(),
        };
        let line = format!("thread '{name}' panicked{place}:\n{message}\n{backtrace}");
        let mut err = std::io::stderr();
        // Nowhere to report a failed write while panicking.
        let _unreported = std::io::Write::write_all(&mut err, redact(&line).as_bytes());
    }));
}

/// A writer for the binaries' log on stderr that passes each line through [`redact`].
/// Use it as the `fmt` layer's writer: `.with_writer(lunfa_core::logging::redacting_stderr)`.
#[must_use]
pub fn redacting_stderr() -> impl std::io::Write {
    Redacting {
        buffer: Vec::new(),
        out: std::io::stderr(),
    }
}

/// Collects one formatted event, and writes it redacted when dropped (or flushed).
struct Redacting<W: std::io::Write> {
    buffer: Vec<u8>,
    out: W,
}

impl<W: std::io::Write> std::io::Write for Redacting<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.buffer.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if !self.buffer.is_empty() {
            let text = String::from_utf8_lossy(&self.buffer);
            self.out.write_all(redact(&text).as_bytes())?;
            self.buffer.clear();
        }
        self.out.flush()
    }
}

impl<W: std::io::Write> Drop for Redacting<W> {
    fn drop(&mut self) {
        // Nowhere to report a failed log write.
        let _unreported = std::io::Write::flush(self);
    }
}

/// Collects one formatted event and keeps its lines when dropped.
struct LineWriter(Vec<u8>);

impl std::io::Write for LineWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Drop for LineWriter {
    fn drop(&mut self) {
        keep(&String::from_utf8_lossy(&self.0));
    }
}

fn keep(text: &str) {
    let max = usize::try_from(LOG_LINES_MAX).unwrap_or(usize::MAX);
    let mut lines = LINES.lock().unwrap_or_else(PoisonError::into_inner);
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        if lines.len() >= max {
            lines.pop_front();
        }
        lines.push_back(redact(line).into_owned());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_memory_log_keeps_the_newest_lines_only() {
        let max = usize::try_from(LOG_LINES_MAX).unwrap();
        for i in 0..max + 5 {
            keep(&format!("test-line {i}\n"));
        }
        let lines = recent_lines(max * 2);
        assert_eq!(lines.len(), max);
        let last = recent_lines(1);
        assert_eq!(last, [format!("test-line {}", max + 4)]);
    }

    #[test]
    fn only_lunfa_crates_log_below_info() {
        for target in ["lunfa_core", "lunfa_core::engine", "lunfa_cli", "lunfa"] {
            assert!(target_may_log(target, Level::TRACE), "{target}");
        }
        for target in ["presage", "libsignal_service::sender", "lunfafake", "tokio"] {
            assert!(!target_may_log(target, Level::DEBUG), "{target}");
            assert!(target_may_log(target, Level::INFO), "{target}");
            assert!(target_may_log(target, Level::ERROR), "{target}");
        }
    }

    #[test]
    fn service_ids_and_phone_numbers_never_reach_the_logs() {
        let aci = "3f9c2c1e-77b0-4c4a-9a51-0d6c2a1b9e44";
        let upper = aci.to_uppercase();
        for (line, want) in [
            (
                format!(
                    "WARN presage_store_sqlite::protocol: trusting new identity address={aci}.1"
                ),
                "WARN presage_store_sqlite::protocol: trusting new identity address=[id].1"
                    .to_owned(),
            ),
            (
                format!("PNI:{upper} and {aci}"),
                "PNI:[id] and [id]".to_owned(),
            ),
            (
                format!("sent: 1735300000000:{aci}"),
                "sent: 1735300000000:[id]".to_owned(),
            ),
            (
                "from +5491112345678.".to_owned(),
                "from [phone].".to_owned(),
            ),
            (
                "+1 415-555-0100 called".to_owned(),
                "[phone] called".to_owned(),
            ),
        ] {
            assert_eq!(redact(&line), want);
        }
        // Left alone: timestamps, short "+n", hashes that only contain a UUID's shape.
        for kept in [
            "at 1735300000000 ms",
            "retry +3 s",
            "chat-sofia-0005",
            "acc-1",
            "x3f9c2c1e-77b0-4c4a-9a51-0d6c2a1b9e44",
            "3f9c2c1e-77b0-4c4a-9a51-0d6c2a1b9e44ff",
            "deadbeef",
            "%2B3",
            "",
        ] {
            assert_eq!(redact(kept), kept);
        }
    }

    #[test]
    fn the_writers_redact_what_they_write() {
        let aci = "3f9c2c1e-77b0-4c4a-9a51-0d6c2a1b9e44";
        let mut out = Vec::new();
        {
            let mut writer = Redacting {
                buffer: Vec::new(),
                out: &mut out,
            };
            std::io::Write::write_all(&mut writer, format!("identity {aci}\n").as_bytes()).unwrap();
        }
        assert_eq!(String::from_utf8(out).unwrap(), "identity [id]\n");
        keep(&format!("memory-line {aci} +31612345678\n"));
        assert!(
            recent_lines(usize::try_from(LOG_LINES_MAX).unwrap())
                .iter()
                .any(|line| line == "memory-line [id] [phone]")
        );
    }
}
