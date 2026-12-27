//! The screen for making a Signal backup (#284, on the core's #281 and #282): pick a
//! folder, read what a restore does and what the backup leaves out, and watch it being
//! written and checked. The backup opens with the account's own recovery key; Lunfa
//! never asks for it.
//!
//! The core has no cancel yet: closing the screen leaves the backup going, and
//! reopening shows it.

use lunfa_core::ErrorCode;
use lunfa_core::backup::{
    BackupCreateFailure, BackupCreation, DEMO_BACKUP_TARGET, MEDIA_KEY_WAIT_SECS,
};

use super::telegram::{plural, thousands as count};
use super::*;

/// What QML passes in the demo, which writes no backups to disk.
const DEMO_FOLDER: &str = "demo:backup-target";

/// The account the screen is about and where its backup goes.
#[derive(Debug, Default)]
pub(super) struct BackupMake {
    account: Option<AccountId>,
    folder: Option<String>,
}

/// A backup is under way: the screen shows it, whatever the folder step held.
fn running(state: &str) -> bool {
    matches!(state, "starting" | "waiting" | "writing" | "checking")
}

/// Opens the screen on the folder step (or on the backup, if one is being made).
pub(super) fn open_backup_make(hub: &mut UiHub) {
    if running(&hub.backup_make_state) {
        return;
    }
    hub.backup_make = BackupMake {
        account: hub.account.clone(),
        folder: None,
    };
    hub.backup_make_state.clear();
    hub.backup_make_folder.clear();
    hub.backup_make_text.clear();
    hub.backup_make_problem.clear();
    hub.backup_make_fraction = -1.0;
    hub.backup_make_changed();
}

/// The folder picker chose `folder` (a `file:` URL, or the demo's).
pub(super) fn choose_backup_make_folder(hub: &mut UiHub, folder: &str) {
    if running(&hub.backup_make_state) {
        return;
    }
    let path = if folder == DEMO_FOLDER {
        DEMO_BACKUP_TARGET.to_owned()
    } else if let Some(path) = crate::save::path_from_file_url(folder) {
        path.to_string_lossy().into_owned()
    } else {
        return;
    };
    hub.backup_make_folder.clone_from(&path);
    hub.backup_make.folder = Some(path);
    hub.backup_make_problem.clear();
    hub.backup_make_changed();
}

/// Make the backup in the picked folder.
pub(super) fn start_backup_make(hub: &mut UiHub) {
    let (Some(account), Some(folder)) = (
        hub.backup_make.account.clone(),
        hub.backup_make.folder.clone(),
    ) else {
        return;
    };
    if running(&hub.backup_make_state) {
        return;
    }
    let request_id = hub.request_id();
    hub.pending.insert(request_id, Pending::BackupMake);
    hub.submit(Command::CreateBackup {
        request_id,
        account,
        folder,
    });
    hub.backup_make_state = String::from("starting");
    hub.backup_make_text.clear();
    hub.backup_make_problem.clear();
    hub.backup_make_fraction = -1.0;
    hub.backup_make_changed();
}

/// Closes the screen. A backup being made goes on; reopening shows it.
pub(super) fn close_backup_make(hub: &mut UiHub) {
    if matches!(hub.backup_make_state.as_str(), "done" | "failed") {
        hub.backup_make_state.clear();
        hub.backup_make_changed();
    }
}

impl UiHub {
    /// The core took the command: progress follows.
    pub(super) fn backup_make_started(&mut self, account: &AccountId) {
        if self.backup_make.account.as_ref() == Some(account)
            && self.backup_make_state == "starting"
        {
            self.backup_make_text = String::from("Reading this account's history…");
            self.backup_make_changed();
        }
    }

    /// How the backup is going.
    pub(super) fn backup_make_progressed(&mut self, account: &AccountId, progress: BackupCreation) {
        if self.backup_make.account.as_ref() != Some(account) {
            return;
        }
        self.backup_make_problem.clear();
        let (state, text, fraction) = match progress {
            BackupCreation::WaitingForPhone => (
                "waiting",
                format!(
                    "Asking your phone for the key the backup needs. Keep Signal open on it; this waits up to {} minutes.",
                    MEDIA_KEY_WAIT_SECS / 60
                ),
                -1.0,
            ),
            BackupCreation::Writing {
                done_messages,
                total_messages,
            } => (
                "writing",
                format!(
                    "Writing {} of {} messages…",
                    count(done_messages),
                    count(total_messages)
                ),
                share(done_messages, total_messages),
            ),
            BackupCreation::Checking => (
                "checking",
                String::from("Checking the backup with Signal's own reader…"),
                -1.0,
            ),
            BackupCreation::Done {
                snapshot,
                folder,
                chats,
                messages,
                skipped,
                files,
                files_left_out,
            } => {
                self.backup_make_folder = folder;
                (
                    "done",
                    done_text(&snapshot, chats, messages, skipped, files, files_left_out),
                    -1.0,
                )
            }
            BackupCreation::Failed { reason } => {
                self.backup_make_problem = failure_text(reason);
                ("failed", String::new(), -1.0)
            }
        };
        self.backup_make_state = state.to_owned();
        self.backup_make_text = text;
        self.backup_make_fraction = fraction;
        self.backup_make_changed();
    }

    /// The CreateBackup command was refused: back to the folder step, saying why.
    pub(super) fn backup_make_failed(&mut self, code: ErrorCode, message: &str) {
        self.backup_make_state.clear();
        self.backup_make_text.clear();
        self.backup_make_problem = match code {
            ErrorCode::NotAllowed => format!("Can't make it now: {message}."),
            ErrorCode::Unsupported => String::from("This account can't make Signal backups."),
            _ => format!("Couldn't start the backup: {message}"),
        };
        self.backup_make_changed();
    }
}

/// What the backup holds, and what it doesn't.
fn done_text(
    snapshot: &str,
    chats: u64,
    messages: u64,
    skipped: u64,
    files: u64,
    files_left_out: u64,
) -> String {
    let mut text = format!(
        "Made {snapshot}: {}, {} and {}.",
        plural(chats, "chat", "chats"),
        plural(messages, "message", "messages"),
        plural(files, "photo or file", "photos and files")
    );
    if files_left_out > 0 {
        text.push_str(&format!(
            " {} couldn't be copied; their messages are in it, and a phone may still download them.",
            count(files_left_out)
        ));
    }
    if skipped > 0 {
        text.push_str(&format!(
            " {} left out (stickers, calls and group changes).",
            plural(skipped, "message", "messages")
        ));
    }
    text
}

fn failure_text(reason: BackupCreateFailure) -> String {
    String::from(match reason {
        BackupCreateFailure::NoMediaKey => {
            "Your phone didn't answer in time. Open Signal on it, keep it open, and try again. Nothing was written."
        }
        BackupCreateFailure::NotRead => {
            "Lunfa couldn't read this account's history, so nothing was written."
        }
        BackupCreateFailure::NotWritten => {
            "The folder couldn't be written: it may be full, read-only or gone. Nothing was kept."
        }
        BackupCreateFailure::CheckFailed => {
            "Signal's reader refused the backup, so it wasn't kept. That's a bug in Lunfa: please report it on Lunfa's issue tracker."
        }
    })
}

/// `part` of `whole`, 0..1, in thousandths so it needs no lossy cast.
fn share(part: u64, whole: u64) -> f64 {
    if whole == 0 {
        return 0.0;
    }
    let permille = u128::from(part.min(whole)) * 1000 / u128::from(whole);
    f64::from(u32::try_from(permille).unwrap_or(1000)) / 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_done_line_counts_what_is_in_and_what_isn_t() {
        assert_eq!(
            done_text("signal-backup-x", 3, 1204, 0, 12, 0),
            "Made signal-backup-x: 3 chats, 1,204 messages and 12 photos and files."
        );
        assert_eq!(
            done_text("signal-backup-x", 1, 1, 2, 0, 3),
            "Made signal-backup-x: 1 chat, 1 message and 0 photos and files. 3 couldn't be copied; their messages are in it, and a phone may still download them. 2 messages left out (stickers, calls and group changes)."
        );
    }
}
