//! Linking an account from the window (#213): the link dialog's state, its countdown and
//! words, and the QR code drawn from memory.
//!
//! The link URL holds a one-time public key, no secret, but it is still never logged or
//! written to disk: it lives in [`LinkView`] while the code is shown and goes when the
//! link ends.

use lunfa_core::ErrorCode;

/// The name a new linked device gets unless the person types another.
pub(crate) const DEFAULT_DEVICE_NAME: &str = "Lunfa";

/// Where the link dialog is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Phase {
    /// No link running: the dialog shows the device name and the history switch.
    #[default]
    Idle,
    /// Asked the core; no QR code yet.
    Waiting,
    /// The QR code is up, waiting for the phone.
    Showing,
    /// It stopped: `problem` says why, with Try again.
    Failed,
}

impl Phase {
    /// The name QML reads.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Idle => "",
            Self::Waiting => "waiting",
            Self::Showing => "showing",
            Self::Failed => "failed",
        }
    }
}

/// The link dialog's state.
#[derive(Debug, Default)]
pub(crate) struct LinkView {
    phase: Phase,
    /// The QR code as a `data:` URL, while it is shown.
    qr: String,
    problem: String,
    /// When the core gives up waiting, in the hub clock's ms.
    deadline_ms: Option<u64>,
    /// When the code shown runs out (Signal drops it after about 90 s and the core sends
    /// a fresh one), in the hub clock's ms.
    code_deadline_ms: Option<u64>,
}

impl LinkView {
    pub(crate) fn phase(&self) -> Phase {
        self.phase
    }

    pub(crate) fn qr(&self) -> &str {
        &self.qr
    }

    pub(crate) fn problem(&self) -> &str {
        &self.problem
    }

    /// A link was asked for at `now_ms`, waiting at most `timeout_secs`. Refused (false)
    /// while one is already running.
    pub(crate) fn start(&mut self, now_ms: u64, timeout_secs: u32) -> bool {
        if matches!(self.phase, Phase::Waiting | Phase::Showing) {
            return false;
        }
        self.phase = Phase::Waiting;
        self.qr.clear();
        self.problem.clear();
        self.deadline_ms = Some(now_ms.saturating_add(u64::from(timeout_secs) * 1000));
        self.code_deadline_ms = None;
        true
    }

    /// The core sent the URL to show at `now_ms`, good for about `code_secs`. A new one
    /// (the last ran out) replaces the old and restarts the countdown. False if no link
    /// is running, or the code can't be drawn.
    pub(crate) fn show(&mut self, url: &str, now_ms: u64, code_secs: u32) -> bool {
        if !matches!(self.phase, Phase::Waiting | Phase::Showing) {
            return false;
        }
        match qr_data_url(url) {
            Some(qr) => {
                self.qr = qr;
                self.phase = Phase::Showing;
                self.code_deadline_ms = Some(now_ms.saturating_add(u64::from(code_secs) * 1000));
                true
            }
            None => {
                self.fail(String::from(
                    "Couldn't draw the QR code. Try again, or link with lunfa-cli link.",
                ));
                true
            }
        }
    }

    /// The link ended well, or was cancelled: back to the start, nothing kept.
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    /// The link failed with this error from the core.
    pub(crate) fn failed(&mut self, code: ErrorCode, message: &str) {
        self.fail(problem_text(code, message));
    }

    pub(crate) fn fail(&mut self, problem: String) {
        self.phase = Phase::Failed;
        self.qr.clear();
        self.deadline_ms = None;
        self.code_deadline_ms = None;
        self.problem = problem;
    }

    /// Whole seconds left before the code shown expires (or, before one shows, the whole
    /// link), while the link runs; else 0.
    pub(crate) fn seconds_left(&self, now_ms: u64) -> i32 {
        let deadline = match (self.deadline_ms, self.code_deadline_ms) {
            (Some(link), Some(code)) => Some(link.min(code)),
            (link, code) => code.or(link),
        };
        match (self.phase, deadline) {
            (Phase::Waiting | Phase::Showing, Some(deadline)) => {
                let left = deadline.saturating_sub(now_ms).div_ceil(1000);
                i32::try_from(left).unwrap_or(i32::MAX)
            }
            _ => 0,
        }
    }
}

/// What the dialog says when a link stops, by the core's error code.
pub(crate) fn problem_text(code: ErrorCode, message: &str) -> String {
    match code {
        ErrorCode::Timeout => {
            String::from("No phone scanned a code in time. Try again when your phone is at hand.")
        }
        // A build with no switch (debug): it never links a real account.
        ErrorCode::NotAllowed if message == lunfa_core::PRODUCTION_LINK_OFF => String::from(
            "This build of Lunfa can't link to Signal's production servers. It links test \
             accounts on Signal's staging servers.",
        ),
        // Linking again with another phone's account, say: the core says why.
        ErrorCode::NotAllowed => format!("Couldn't link: {message}."),
        ErrorCode::Unavailable | ErrorCode::Busy => {
            String::from("Another link is still running. Wait for it, or cancel it, and try again.")
        }
        ErrorCode::InvalidCommand => format!("Check the device name: {message}."),
        _ => format!("Couldn't link: {message}."),
    }
}

/// Seconds as the countdown shows them: `4:05`.
pub(crate) fn countdown(seconds: i32) -> String {
    let seconds = seconds.max(0);
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// Pixels per QR module in the bitmap. QML scales it up without smoothing, so a few are
/// enough for sharp edges.
const MODULE_PX: usize = 4;
/// The dark modules' grey: near black, which phones read as well, but not the pure
/// black that `cargo smoke` takes for a control the style didn't draw (#113).
const QR_DARK: u8 = 0x14;
/// The quiet zone around the code, in modules (the QR standard's 4).
const QUIET_MODULES: usize = 4;

/// The QR code for `url`, near black on white with its quiet zone, as a `data:image/bmp` URL.
/// `None` if the URL doesn't fit in a QR code.
pub(crate) fn qr_data_url(url: &str) -> Option<String> {
    qr_bytes_data_url(url.as_bytes())
}

/// The QR code that carries `bytes` (a safety number's scannable form, say), as
/// [`qr_data_url`] draws it.
pub(crate) fn qr_bytes_data_url(bytes: &[u8]) -> Option<String> {
    let code = qrcode::QrCode::new(bytes).ok()?;
    let modules = code.width();
    let colors = code.to_colors();
    let side_modules = modules.checked_add(QUIET_MODULES * 2)?;
    let side = side_modules.checked_mul(MODULE_PX)?;
    let mut pixels = vec![0xff_u8; side.checked_mul(side)?.checked_mul(3)?];
    for (i, color) in colors.iter().enumerate() {
        if *color != qrcode::Color::Dark {
            continue;
        }
        let (row, col) = (i / modules + QUIET_MODULES, i % modules + QUIET_MODULES);
        for y in row * MODULE_PX..(row + 1) * MODULE_PX {
            let start = (y * side + col * MODULE_PX) * 3;
            pixels.get_mut(start..start + MODULE_PX * 3)?.fill(QR_DARK);
        }
    }
    let side = u32::try_from(side).ok()?;
    let bmp = crate::blurhash::bmp(side, side, &pixels)?;
    Some(format!(
        "data:image/bmp;base64,{}",
        crate::blurhash::base64(&bmp)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "sgnl://linkdevice?uuid=abc&pub_key=BQ%2Bkey";
    const URL2: &str = "sgnl://linkdevice?uuid=def&pub_key=BQ%2Bother";

    #[test]
    fn the_qr_code_is_a_square_bitmap_with_its_quiet_zone() {
        let url = qr_data_url(URL).unwrap();
        assert!(url.starts_with("data:image/bmp;base64,Qk"), "{url:.40}");
        let code = qrcode::QrCode::new(URL.as_bytes()).unwrap();
        let side = (code.width() + 2 * QUIET_MODULES) * MODULE_PX;
        let expected_rows = (side * 3).div_ceil(4) * 4 * side + 54;
        assert_eq!(
            url.len(),
            "data:image/bmp;base64,".len() + expected_rows.div_ceil(3) * 4
        );
    }

    #[test]
    fn a_link_shows_the_code_counts_down_and_forgets_it() {
        let mut link = LinkView::default();
        assert!(link.start(10_000, 300));
        assert_eq!(link.phase(), Phase::Waiting);
        assert!(!link.start(10_000, 300), "one link at a time");
        assert_eq!(link.seconds_left(10_000), 300);
        assert!(link.show(URL, 10_000, 90));
        assert_eq!(link.phase(), Phase::Showing);
        assert!(!link.qr().is_empty());
        assert_eq!(
            link.seconds_left(10_000 + 54_500),
            36,
            "this code's own time"
        );
        assert_eq!(countdown(36), "0:36");
        // The code ran out and the core sent a fresh one: the countdown starts again.
        let old = link.qr().to_owned();
        assert!(link.show(URL2, 100_000, 90));
        assert_ne!(link.qr(), old);
        assert_eq!(link.seconds_left(100_000), 90);
        // Never past the whole link's wait.
        assert!(link.show(URL, 250_000, 90));
        assert_eq!(link.seconds_left(250_000), 60);
        assert_eq!(link.seconds_left(10_000 + 400_000), 0);
        link.reset();
        assert_eq!(link.phase(), Phase::Idle);
        assert!(link.qr().is_empty());
        assert!(!link.show(URL, 0, 90), "no code after the link ended");
    }

    #[test]
    fn a_failed_link_says_why_and_can_start_again() {
        let mut link = LinkView::default();
        link.start(0, 60);
        link.show(URL, 0, 90);
        link.failed(ErrorCode::Timeout, "link timed out");
        assert_eq!(link.phase(), Phase::Failed);
        assert!(link.qr().is_empty(), "the code goes with the link");
        assert!(link.problem().contains("in time"), "{}", link.problem());
        assert_eq!(link.seconds_left(0), 0);
        assert!(link.start(1_000, 60), "Try again");
        assert!(link.problem().is_empty());
    }

    #[test]
    fn each_error_gets_its_own_words() {
        assert!(
            problem_text(ErrorCode::NotAllowed, lunfa_core::PRODUCTION_LINK_OFF)
                .contains("staging")
        );
        assert_eq!(
            problem_text(ErrorCode::NotAllowed, "that phone is another account"),
            "Couldn't link: that phone is another account."
        );
        assert!(problem_text(ErrorCode::Unavailable, "x").contains("Another link"));
        assert_eq!(
            problem_text(ErrorCode::Backend, "the phone refused"),
            "Couldn't link: the phone refused."
        );
    }
}
