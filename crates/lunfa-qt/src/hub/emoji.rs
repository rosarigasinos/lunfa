//! The composer's emoji picker: its tabs, its search, and the recently used emoji, which
//! are saved with the window's settings. The table is `crate::emoji`.

use serde_json::json;

use super::UiHub;
use crate::emoji::{self, CATEGORIES};
use crate::settings::Change;

/// How many emoji a search shows.
const MATCHES_MAX: usize = 48;

/// The tabs as JSON `[{id, icon, title, emoji: [..]}]`; "recent" comes first once
/// something was picked.
pub(super) fn sections(hub: &UiHub) -> String {
    let mut out = Vec::with_capacity(CATEGORIES.len() + 1);
    if !hub.recent_emoji.is_empty() {
        out.push(json!({
            "id": "recent",
            "icon": "🕘",
            "title": "Recently used",
            "emoji": hub.recent_emoji,
        }));
    }
    for category in CATEGORIES {
        let list: Vec<&str> = category.emoji.iter().map(|(emoji, _)| *emoji).collect();
        out.push(json!({
            "id": category.id,
            "icon": category.icon,
            "title": category.title,
            "emoji": list,
        }));
    }
    serde_json::Value::Array(out).to_string()
}

/// The emoji found by `query`, as a JSON list of strings.
pub(super) fn matches(query: &str) -> String {
    json!(emoji::search(query, MATCHES_MAX)).to_string()
}

/// `picked` went into the composer: remember it first and save. Anything not in the
/// table is ignored, so QML can't fill the settings with text.
pub(super) fn used(hub: &mut UiHub, picked: &str) {
    if !emoji::known(picked) {
        return;
    }
    emoji::remember(&mut hub.recent_emoji, picked);
    (hub.save_settings)(Change::RecentEmoji(hub.recent_emoji.clone()));
}

impl UiHub {
    /// The recent emoji saved last time (at startup, before the window). Unknown ones
    /// are dropped.
    pub(crate) fn set_recent_emoji_saved(&mut self, mut recent: Vec<String>) {
        recent.retain(|each| emoji::known(each));
        recent.truncate(emoji::RECENT_MAX);
        self.recent_emoji = recent;
    }
}
