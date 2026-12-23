//! Lunfa's app id (D3, decided 23/12/2026): `io.github.rosarigasinos.Lunfa`.
//!
//! - Flathub accepts `io.github.<owner>.<Name>` for a project hosted at
//!   `github.com/<owner>`, with no domain to buy or renew.
//! - The desktop entry and icon in `packaging/linux/` carry this name; the tests below
//!   check they match.
//! - [`apply`] tells Qt (the window's Wayland app_id and X11 desktop file) and Windows (the
//!   taskbar's AppUserModelID). Linux notifications send it as their `desktop-entry` hint.
//! - Data directories and the keyring's service stay `lunfa` (lunfa-core): the id names the
//!   app to the desktop, not where it keeps things.

/// The app id: reverse-DNS, as Flathub, freedesktop and Windows want it.
pub(crate) const APP_ID: &str = "io.github.rosarigasinos.Lunfa";

#[allow(
    unsafe_code,
    reason = "Qt Bridges has no setDesktopFileName: one C++ call (AGENTS.md: unsafe only in named modules)"
)]
unsafe extern "C" {
    /// `src/cpp/identity.cpp`.
    fn lunfa_set_app_id(id: *const std::ffi::c_char, len: usize);
}

/// Tells Qt and the OS which app this is. Call it once, after the Qt app is made and
/// before the first window shows.
#[allow(unsafe_code, reason = "the one call into identity.cpp")]
pub(crate) fn apply() {
    // SAFETY: the pointer and length describe APP_ID, a 'static str, which the C++ side
    // only reads (copying it into a QString) during the call.
    unsafe { lunfa_set_app_id(APP_ID.as_ptr().cast(), APP_ID.len()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packaging() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/linux")
    }

    #[test]
    fn the_desktop_entry_and_icon_are_named_after_the_app_id() {
        let entry = packaging().join(format!("{APP_ID}.desktop"));
        let text = std::fs::read_to_string(&entry).unwrap();
        // By line: a Windows checkout may turn the file's line ends into CRLF.
        let lines: Vec<&str> = text.lines().map(str::trim_end).collect();
        assert!(lines.contains(&format!("Icon={APP_ID}").as_str()), "{text}");
        assert!(lines.contains(&"Exec=lunfa"), "{text}");
        assert!(packaging().join(format!("{APP_ID}.svg")).is_file());
    }

    #[test]
    fn the_app_id_never_names_a_person() {
        // CLAUDE.md: ids never come from Nico's name or email domain.
        assert!(APP_ID.starts_with("io.github.rosarigasinos."));
        assert!(APP_ID.split('.').all(|part| !part.is_empty()));
    }
}
