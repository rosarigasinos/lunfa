//! Sending files (#35): the files picked for the next send, shown above the composer.
//!
//! The person picks files (the 📎 button, or by dropping them on the chat); the composer
//! shows them, and Enter sends them in one message with the field's text as the caption.
//! The core reads the files; the UI only checks that they exist, how big they are, and
//! Signal's limits, so a mistake shows before the send instead of after.

use std::path::PathBuf;

use super::*;
use lunfa_core::{SEND_FILE_MAX_BYTES, SEND_FILES_MAX, SEND_FILES_TOTAL_MAX_BYTES};

/// A file picked for the next send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Picked {
    path: PathBuf,
    name: String,
    size: u64,
}

/// One picked file as QML draws it.
#[derive(serde::Serialize)]
struct PickedJson<'a> {
    name: &'a str,
    size: String,
}

/// `urls`: `file:` URLs, one per line (QML's FileDialog and drops). Adds those that are
/// files, up to Signal's limits; says why when some can't be added.
pub(super) fn add_files(hub: &mut UiHub, urls: String) {
    if hub.editing.is_some() || hub.timeline.chat().is_none() {
        return;
    }
    if hub.open_is_group() {
        hub.report_error(
            None,
            String::from("Lunfa can't send files to groups yet: only text."),
        );
        return;
    }
    let mut problem = None;
    for url in urls.lines().map(str::trim).filter(|u| !u.is_empty()) {
        let Some(path) = crate::save::path_from_file_url(url) else {
            problem = Some(String::from("Only files on this computer can be sent."));
            continue;
        };
        if hub.picked.iter().any(|p| p.path == path) {
            continue;
        }
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let size = match std::fs::metadata(&path) {
            Ok(meta) if meta.is_file() => meta.len(),
            Ok(_) => {
                problem = Some(format!("{name} is a folder: only files can be sent."));
                continue;
            }
            Err(_) => {
                problem = Some(format!("Can't read {name}."));
                continue;
            }
        };
        if size > SEND_FILE_MAX_BYTES {
            problem = Some(format!(
                "{name} is {}: Signal sends files of up to {}.",
                crate::attachments::size_text(size),
                crate::attachments::size_text(SEND_FILE_MAX_BYTES)
            ));
            continue;
        }
        if hub.picked.len() >= SEND_FILES_MAX {
            problem = Some(format!("One message takes at most {SEND_FILES_MAX} files."));
            break;
        }
        let total: u64 = hub.picked.iter().map(|p| p.size).sum::<u64>() + size;
        if total > SEND_FILES_TOTAL_MAX_BYTES {
            problem = Some(format!(
                "One message takes at most {} in all.",
                crate::attachments::size_text(SEND_FILES_TOTAL_MAX_BYTES)
            ));
            break;
        }
        hub.picked.push(Picked { path, name, size });
    }
    hub.sync_picked();
    if let Some(problem) = problem {
        hub.report_error(None, problem);
    }
}

/// The ① switch: the picked photo or video goes as view-once media (#38). Only when
/// [`UiHub::picked_once_allowed`].
pub(super) fn set_view_once(hub: &mut UiHub, on: bool) {
    let on = on && hub.picked_once_allowed;
    if hub.picked_once != on {
        hub.picked_once = on;
        hub.picked_changed();
    }
}

/// The ✕ on a picked file.
pub(super) fn remove_file(hub: &mut UiHub, index: i32) {
    if let Ok(index) = usize::try_from(index)
        && index < hub.picked.len()
    {
        hub.picked.remove(index);
        hub.sync_picked();
    }
}

/// A photo or video by its name, as the core decides what may go view-once.
fn is_photo_or_video(name: &str) -> bool {
    let kind = lunfa_core::content_type_for(name);
    kind.starts_with("image/") || kind.starts_with("video/")
}

impl UiHub {
    /// Forgets the picked files (sent, or the chat changed).
    pub(super) fn clear_picked(&mut self) {
        if !self.picked.is_empty() {
            self.picked.clear();
            self.sync_picked();
        }
    }

    pub(super) fn sync_picked(&mut self) {
        let json: Vec<PickedJson<'_>> = self
            .picked
            .iter()
            .map(|p| PickedJson {
                name: &p.name,
                size: crate::attachments::size_text(p.size),
            })
            .collect();
        let json = serde_json::to_string(&json).unwrap_or_else(|_| String::from("[]"));
        // View-once is one photo or video, in a one-to-one chat (the core's rule; groups
        // can't send yet).
        let allowed = self.current_chat_kind == "direct"
            && matches!(self.picked.as_slice(), [one] if is_photo_or_video(&one.name));
        let once = self.picked_once && allowed;
        if self.picked_files != json
            || self.picked_once != once
            || self.picked_once_allowed != allowed
        {
            self.picked_files = json;
            self.picked_once = once;
            self.picked_once_allowed = allowed;
            self.picked_changed();
        }
    }

    /// Takes the picked files out, as paths for the core (a scheduled send, #39).
    pub(super) fn take_picked(&mut self) -> Vec<String> {
        let files = self
            .picked
            .drain(..)
            .map(|p| p.path.to_string_lossy().into_owned())
            .collect();
        self.sync_picked();
        files
    }

    /// Sends the picked files with `text` as their caption, quoting `quote`. The message
    /// shows when the core answers (at once, as "sending").
    pub(super) fn send_picked(&mut self, text: &str, quote: Option<MessageId>) -> bool {
        let (Some(account), Some(chat)) = (self.account.clone(), self.timeline.chat().cloned())
        else {
            return false;
        };
        let view_once = self.picked_once;
        if view_once && !text.is_empty() {
            self.report_error(
                None,
                String::from(
                    "A view-once photo goes without a caption: clear the text, or turn view-once off.",
                ),
            );
            return false;
        }
        let files = self
            .picked
            .drain(..)
            .map(|p| p.path.to_string_lossy().into_owned())
            .collect();
        self.sync_picked();
        if !self.timeline.at_latest() {
            self.load_latest_of(chat.clone());
        }
        let request_id = self.request_id();
        self.pending.insert(request_id, Pending::SendFiles);
        self.submit(Command::SendFiles {
            request_id,
            account,
            chat,
            files,
            text: text.to_owned(),
            quote,
            view_once,
        });
        true
    }
}
