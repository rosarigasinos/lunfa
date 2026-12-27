//! The window's own preferences, kept in `<data root>/ui-settings.json`.
//!
//! The notification settings ([`Prefs`]) and shortcut overrides (`shortcuts.rs`), both
//! changed in the settings screen. Nothing in it is secret, and it's the same
//! for every server and account, so it sits at the data root, beside the per-server
//! directories (`lunfa_core::storage`). Once the app database exists (#28), settings move
//! there.
//!
//! Reading happens once at startup, before the window. Writing happens on a thread of its
//! own ([`Saver`]): slots run on the Qt thread and must not do I/O
//! (research/qt-bridges-best-practices.md §5).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::notify::{BadgeCount, Prefs, Privacy};

/// The file's name inside the data root.
pub(crate) const FILE_NAME: &str = "ui-settings.json";

/// What the file holds. Unknown keys are ignored and missing ones take their defaults, so
/// an older or newer Lunfa can read it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct UiSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    notifications_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    notification_privacy: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    notification_draw_attention: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    notification_sound: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    badge_count: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    notification_reactions: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    badge_muted_chats: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    notify_muted_mentions: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    notify_muted_replies: Option<bool>,
    /// Minutes without use before the window locks itself (with the app lock on); 0 or
    /// none is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    auto_lock_minutes: Option<u32>,
    /// Closing the window keeps Lunfa running (and notifying); none is on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    keep_running: Option<bool>,
    /// Shortcut overrides: action id → keys ("" turns one off).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    shortcuts: BTreeMap<String, String>,
    /// The emoji picker's recently used emoji, newest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    recent_emoji: Vec<String>,
}

/// The shortcut overrides saved in `path`; none when the file is missing or invalid (the
/// notification settings' [`load`] logs why).
pub(crate) fn load_shortcuts(path: &Path) -> BTreeMap<String, String> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<UiSettings>(&text).ok())
        .map(|settings| settings.shortcuts)
        .unwrap_or_default()
}

/// The auto-lock minutes saved in `path`; 0 (off) when missing or invalid.
pub(crate) fn load_auto_lock(path: &Path) -> u32 {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<UiSettings>(&text).ok())
        .and_then(|settings| settings.auto_lock_minutes)
        .unwrap_or(0)
}

/// The emoji picker's recent emoji saved in `path`, newest first; none when missing or
/// invalid.
pub(crate) fn load_recent_emoji(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<UiSettings>(&text).ok())
        .map(|settings| settings.recent_emoji)
        .unwrap_or_default()
}

/// Whether closing the window keeps Lunfa running, as saved in `path`; on when missing
/// or invalid.
pub(crate) fn load_keep_running(path: &Path) -> bool {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<UiSettings>(&text).ok())
        .and_then(|settings| settings.keep_running)
        .unwrap_or(true)
}

/// The notification settings saved in `path`; what's missing takes its default. A file
/// that can't be read or parsed is logged and ignored: the window must start either way.
pub(crate) fn load(path: &Path) -> Prefs {
    let defaults = Prefs::default();
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return defaults,
        Err(err) => {
            tracing::warn!(error = %err, "could not read the window settings; using defaults");
            return defaults;
        }
    };
    let settings: UiSettings = match serde_json::from_str(&text) {
        Ok(settings) => settings,
        Err(err) => {
            tracing::warn!(error = %err, "the window settings are not valid; using defaults");
            return defaults;
        }
    };
    let privacy = match settings.notification_privacy.as_deref() {
        None => defaults.privacy,
        Some(name) => Privacy::from_name(name).unwrap_or_else(|| {
            tracing::warn!("unknown notification privacy level in the settings; using the default");
            defaults.privacy
        }),
    };
    let badge = match settings.badge_count.as_deref() {
        None => defaults.badge,
        Some(name) => BadgeCount::from_name(name).unwrap_or_else(|| {
            tracing::warn!("unknown badge count in the settings; using the default");
            defaults.badge
        }),
    };
    Prefs {
        enabled: settings.notifications_enabled.unwrap_or(defaults.enabled),
        sound: settings.notification_sound.unwrap_or(defaults.sound),
        badge,
        privacy,
        draw_attention: settings
            .notification_draw_attention
            .unwrap_or(defaults.draw_attention),
        reactions: settings
            .notification_reactions
            .unwrap_or(defaults.reactions),
        muted_in_badge: settings
            .badge_muted_chats
            .unwrap_or(defaults.muted_in_badge),
        muted_mentions: settings
            .notify_muted_mentions
            .unwrap_or(defaults.muted_mentions),
        muted_replies: settings
            .notify_muted_replies
            .unwrap_or(defaults.muted_replies),
    }
}

/// A setting the person changed, to save.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Change {
    /// All the notification settings.
    Prefs(Prefs),
    /// All the shortcut overrides (`Shortcuts::overrides`).
    Shortcuts(BTreeMap<String, String>),
    /// The auto-lock minutes (0 is off).
    AutoLock(u32),
    /// The emoji picker's recent emoji, newest first.
    RecentEmoji(Vec<String>),
    /// Closing the window keeps Lunfa running.
    KeepRunning(bool),
}

/// The newest of each kind of change in a burst: only those need writing.
#[derive(Debug, Default)]
struct Pending {
    prefs: Option<Prefs>,
    shortcuts: Option<BTreeMap<String, String>>,
    auto_lock: Option<u32>,
    recent_emoji: Option<Vec<String>>,
    keep_running: Option<bool>,
}

impl Pending {
    fn add(&mut self, change: Change) {
        match change {
            Change::Prefs(prefs) => self.prefs = Some(prefs),
            Change::Shortcuts(shortcuts) => self.shortcuts = Some(shortcuts),
            Change::AutoLock(minutes) => self.auto_lock = Some(minutes),
            Change::RecentEmoji(recent) => self.recent_emoji = Some(recent),
            Change::KeepRunning(on) => self.keep_running = Some(on),
        }
    }
}

/// Writes the changes in `pending` to `path`, keeping the other settings it knows. Writes a
/// temporary file and renames it over the old one, so a crash leaves the old file or the
/// new, never half.
fn save(path: &Path, pending: Pending) -> Result<()> {
    let mut settings = std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<UiSettings>(&text).ok())
        .unwrap_or_default();
    if let Some(prefs) = pending.prefs {
        settings.notifications_enabled = Some(prefs.enabled);
        settings.notification_privacy = Some(prefs.privacy.as_str().to_owned());
        settings.notification_draw_attention = Some(prefs.draw_attention);
        settings.notification_sound = Some(prefs.sound);
        settings.badge_count = Some(prefs.badge.as_str().to_owned());
        settings.notification_reactions = Some(prefs.reactions);
        settings.badge_muted_chats = Some(prefs.muted_in_badge);
        settings.notify_muted_mentions = Some(prefs.muted_mentions);
        settings.notify_muted_replies = Some(prefs.muted_replies);
    }
    if let Some(shortcuts) = pending.shortcuts {
        settings.shortcuts = shortcuts;
    }
    if let Some(minutes) = pending.auto_lock {
        settings.auto_lock_minutes = Some(minutes);
    }
    if let Some(recent) = pending.recent_emoji {
        settings.recent_emoji = recent;
    }
    if let Some(on) = pending.keep_running {
        settings.keep_running = Some(on);
    }
    let text = serde_json::to_string_pretty(&settings).context("encoding the settings")?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text).with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
    Ok(())
}

/// Saves settings on its own thread. Dropping it lets the thread finish the queued saves
/// and end.
#[derive(Debug)]
pub(crate) struct Saver {
    tx: mpsc::Sender<Change>,
}

impl Saver {
    /// Starts the thread that writes to `path`.
    ///
    /// # Errors
    ///
    /// When the thread can't be started.
    pub(crate) fn start(path: PathBuf) -> Result<(Self, std::thread::JoinHandle<()>)> {
        let (tx, rx) = mpsc::channel::<Change>();
        let thread = std::thread::Builder::new()
            .name("lunfa-settings".to_owned())
            .spawn(move || {
                while let Ok(change) = rx.recv() {
                    // Only the newest of each kind in a burst of changes matters.
                    let mut pending = Pending::default();
                    pending.add(change);
                    while let Ok(newer) = rx.try_recv() {
                        pending.add(newer);
                    }
                    if let Err(err) = save(&path, pending) {
                        tracing::warn!("could not save the window settings: {err:#}");
                    }
                }
            })
            .context("could not start the settings thread")?;
        Ok((Self { tx }, thread))
    }

    /// Queues a save. Never blocks.
    pub(crate) fn save(&self, change: Change) {
        if self.tx.send(change).is_err() {
            tracing::warn!("the settings thread is gone; the setting was not saved");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prefs(prefs: Prefs) -> Pending {
        Pending {
            prefs: Some(prefs),
            shortcuts: None,
            auto_lock: None,
            recent_emoji: None,
            keep_running: None,
        }
    }

    const NAME_ONLY: Prefs = Prefs {
        enabled: true,
        privacy: Privacy::NameOnly,
        draw_attention: true,
        sound: true,
        badge: BadgeCount::Chats,
        reactions: false,
        muted_in_badge: true,
        muted_mentions: false,
        muted_replies: false,
    };

    #[test]
    fn saved_settings_are_read_back_over_an_older_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        assert_eq!(load(&path), Prefs::default(), "no file yet");
        // A file from before the switches existed keeps its level and takes their defaults.
        std::fs::write(
            &path,
            r#"{"notification_privacy": "nothing", "future_key": 1}"#,
        )
        .unwrap();
        assert_eq!(
            load(&path),
            Prefs {
                privacy: Privacy::Nothing,
                ..Prefs::default()
            }
        );
        save(&path, prefs(NAME_ONLY)).unwrap();
        assert_eq!(load(&path), NAME_ONLY);
        // UiSettings doesn't know `future_key`, so it isn't kept; reading still works.
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"name_only\""), "{text}");
        assert!(text.contains("\"badge_count\": \"chats\""), "{text}");
        assert!(text.contains("\"notification_sound\": true"), "{text}");
        assert!(!path.with_extension("json.tmp").exists());
    }

    #[test]
    fn shortcut_overrides_are_read_and_survive_a_save() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        assert!(load_shortcuts(&path).is_empty(), "no file yet");
        std::fs::write(
            &path,
            r#"{"shortcuts": {"next_chat": "Ctrl+J", "close": ""}}"#,
        )
        .unwrap();
        save(&path, prefs(NAME_ONLY)).unwrap();
        let shortcuts = load_shortcuts(&path);
        assert_eq!(
            shortcuts.get("next_chat").map(String::as_str),
            Some("Ctrl+J")
        );
        assert_eq!(shortcuts.get("close").map(String::as_str), Some(""));
        assert_eq!(load(&path), NAME_ONLY);
        // Saving shortcuts keeps the notification settings, and replaces the overrides.
        let mut pending = Pending::default();
        pending.add(Change::Shortcuts(BTreeMap::from([(
            "search".to_owned(),
            "Ctrl+J".to_owned(),
        )])));
        save(&path, pending).unwrap();
        assert_eq!(
            load_shortcuts(&path),
            BTreeMap::from([("search".to_owned(), "Ctrl+J".to_owned())])
        );
        assert_eq!(load(&path), NAME_ONLY);
        std::fs::write(&path, "not json").unwrap();
        assert!(load_shortcuts(&path).is_empty());
    }

    #[test]
    fn a_bad_file_or_level_falls_back_to_the_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        std::fs::write(&path, "not json").unwrap();
        assert_eq!(load(&path), Prefs::default());
        std::fs::write(
            &path,
            r#"{"notification_privacy": "loud", "notifications_enabled": false, "badge_count": "muted"}"#,
        )
        .unwrap();
        assert_eq!(
            load(&path),
            Prefs {
                enabled: false,
                ..Prefs::default()
            },
            "only the bad level and badge fall back"
        );
        // A bad file is replaced by the next save.
        save(&path, prefs(NAME_ONLY)).unwrap();
        assert_eq!(load(&path), NAME_ONLY);
    }

    #[test]
    fn auto_lock_is_off_until_saved_and_keeps_the_other_settings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        assert_eq!(load_auto_lock(&path), 0, "no file: off");
        save(&path, prefs(NAME_ONLY)).unwrap();
        assert_eq!(load_auto_lock(&path), 0, "not saved yet: off");
        let mut pending = Pending::default();
        pending.add(Change::AutoLock(5));
        save(&path, pending).unwrap();
        assert_eq!(load_auto_lock(&path), 5);
        assert_eq!(load(&path), NAME_ONLY, "the notification settings stay");
    }

    #[test]
    fn recent_emoji_are_none_until_saved_and_keep_the_other_settings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        assert!(load_recent_emoji(&path).is_empty(), "no file: none");
        save(&path, prefs(NAME_ONLY)).unwrap();
        assert!(load_recent_emoji(&path).is_empty(), "not saved yet: none");
        let mut pending = Pending::default();
        pending.add(Change::RecentEmoji(vec!["🧉".to_owned(), "👍".to_owned()]));
        save(&path, pending).unwrap();
        assert_eq!(load_recent_emoji(&path), ["🧉", "👍"]);
        assert_eq!(load(&path), NAME_ONLY, "the notification settings stay");
    }

    #[test]
    fn keeping_running_is_on_until_turned_off_and_keeps_the_other_settings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        assert!(load_keep_running(&path), "no file: on");
        save(&path, prefs(NAME_ONLY)).unwrap();
        let mut pending = Pending::default();
        pending.add(Change::KeepRunning(false));
        save(&path, pending).unwrap();
        assert!(!load_keep_running(&path));
        assert_eq!(load(&path), NAME_ONLY, "the notification settings stay");
    }

    #[test]
    fn the_saver_writes_the_newest_settings_and_ends_when_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join(FILE_NAME);
        let (saver, thread) = Saver::start(path.clone()).unwrap();
        saver.save(Change::Prefs(Prefs::default()));
        saver.save(Change::Prefs(NAME_ONLY));
        drop(saver);
        thread.join().unwrap();
        assert_eq!(load(&path), NAME_ONLY);
    }
}
