//! Running with the window closed: closing it keeps Lunfa running and notifying, as
//! Telegram Desktop does, unless the person turns that off. QML hides the window instead
//! of closing it (Main.qml, onClosing) when it can be brought back: from the tray, or on
//! Linux by starting Lunfa again (desktop.rs, `activation`).

use super::*;

impl UiHub {
    /// The saved choice, at startup.
    pub(crate) fn set_keep_running_saved(&mut self, on: bool) {
        self.keep_running = on;
    }

    /// Another start of Lunfa asked for this one's window (desktop.rs, `activation`,
    /// Linux only).
    #[cfg(target_os = "linux")]
    pub(crate) fn raise_window(&mut self) {
        self.raise_requested();
    }
}

/// The settings switch.
pub(super) fn set_keep_running(hub: &mut UiHub, on: bool) {
    if hub.keep_running != on {
        hub.keep_running = on;
        (hub.save_settings)(Change::KeepRunning(on));
        hub.window_changed();
    }
}
