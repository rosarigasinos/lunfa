//! The Signal backup import screen (#45, on the core's #254): pick the `SignalBackups`
//! folder a phone or Signal Desktop made, type the account's recovery key, and watch the
//! import. The key goes to the core in one command and is not kept here.
//!
//! Once a folder is picked, the core counts its photos and files (`inspect_backup`, #272)
//! so the screen can say what a copy into Lunfa's encrypted database costs on disk, with
//! the choice to leave them in the folder instead. The copy comes after the messages,
//! with its own progress, and Cancel stops either part; what was saved stays.

use lunfa_core::backup::{BackupMedia, DEMO_BACKUP_PATH, RecoveryKey};
use lunfa_core::{ErrorCode, HistoryImport, HistoryImportFailure};

use super::*;

/// What QML passes in the demo, which has no backup on disk.
const DEMO_FOLDER: &str = "demo:backup";

/// The account the screen is about, and the import's latest command.
#[derive(Debug, Default)]
pub(super) struct Backup {
    account: Option<AccountId>,
    folder: Option<String>,
    /// The `inspect_backup` whose answer counts.
    inspecting: Option<RequestId>,
    /// Files the copy left in the folder, from its last `copying_media`.
    left_files: u64,
    /// The copy so far, from its last `copying_media`: copied and in all.
    copied_files: u64,
    total_files: u64,
}

/// An import is under way: the screen shows it, whatever the folder step held.
fn running(state: &str) -> bool {
    matches!(state, "starting" | "importing" | "copying" | "cancelling")
}

/// Opens the screen on the folder step (or on the import, if one is running).
pub(super) fn open_backup(hub: &mut UiHub) {
    if running(&hub.backup_state) {
        return;
    }
    hub.backup = Backup {
        account: hub.account.clone(),
        ..Backup::default()
    };
    hub.backup_state.clear();
    hub.backup_folder.clear();
    hub.backup_problem.clear();
    hub.backup_progress.clear();
    hub.backup_media.clear();
    hub.backup_missing.clear();
    hub.backup_copy = true;
    hub.backup_fraction = -1.0;
    hub.backup_changed();
}

/// The folder picker chose `folder` (a `file:` URL, or the demo's).
pub(super) fn choose_backup_folder(hub: &mut UiHub, folder: &str) {
    let path = if folder == DEMO_FOLDER {
        DEMO_BACKUP_PATH.to_owned()
    } else if let Some(path) = crate::save::path_from_file_url(folder) {
        path.to_string_lossy().into_owned()
    } else {
        return;
    };
    if running(&hub.backup_state) {
        return;
    }
    hub.backup_folder.clone_from(&path);
    hub.backup.folder = Some(path.clone());
    hub.backup_problem.clear();
    hub.backup_media = String::from("Counting the backup's photos and files…");
    hub.backup_missing.clear();
    let request_id = hub.request_id();
    hub.backup.inspecting = Some(request_id);
    hub.pending.insert(request_id, Pending::BackupInspect);
    hub.submit(Command::InspectBackup {
        request_id,
        folder: path,
    });
    hub.backup_changed();
}

/// The "copy them into Lunfa" switch.
pub(super) fn set_backup_copy(hub: &mut UiHub, copy: bool) {
    if hub.backup_copy != copy && !running(&hub.backup_state) {
        hub.backup_copy = copy;
        hub.backup_changed();
    }
}

/// Cancel: the core stops the import; what it saved stays.
pub(super) fn cancel_backup_import(hub: &mut UiHub) {
    let Some(account) = hub.backup.account.clone() else {
        return;
    };
    if !matches!(hub.backup_state.as_str(), "importing" | "copying") {
        return;
    }
    let request_id = hub.request_id();
    hub.pending.insert(request_id, Pending::BackupCancel);
    hub.submit(Command::CancelBackupImport {
        request_id,
        account,
    });
    hub.backup_state = String::from("cancelling");
    hub.backup_changed();
}

/// Import with recovery key `key`. Returns whether the key went to the core (QML then
/// clears its field).
pub(super) fn start_backup_import(hub: &mut UiHub, key: String) -> bool {
    let (Some(account), Some(folder)) = (hub.backup.account.clone(), hub.backup.folder.clone())
    else {
        return false;
    };
    let recovery_key = match RecoveryKey::new(key) {
        Ok(key) => key,
        Err(_) => {
            hub.backup_problem = String::from(
                "That isn't a recovery key: it's 64 letters and digits. Signal shows it under Settings › Chats › Backups.",
            );
            hub.backup_changed();
            return false;
        }
    };
    let request_id = hub.request_id();
    hub.pending.insert(request_id, Pending::BackupImport);
    hub.submit(Command::ImportBackup {
        request_id,
        account,
        folder,
        recovery_key,
        media: if hub.backup_copy {
            BackupMedia::Copy
        } else {
            BackupMedia::InFolder
        },
    });
    hub.backup.left_files = 0;
    hub.backup.copied_files = 0;
    hub.backup.total_files = 0;
    hub.backup_fraction = -1.0;
    hub.backup_state = String::from("starting");
    hub.backup_problem.clear();
    hub.backup_changed();
    true
}

/// Closes the screen. A running import goes on; reopening shows it.
pub(super) fn close_backup(hub: &mut UiHub) {
    if matches!(hub.backup_state.as_str(), "done" | "failed" | "stopped") {
        hub.backup_state.clear();
        hub.backup_changed();
    }
}

impl UiHub {
    /// The core found the backup and the key opens it.
    pub(super) fn backup_started(&mut self, account: &AccountId, snapshot: &str) {
        if self.backup.account.as_ref() != Some(account) {
            return;
        }
        self.backup_state = String::from("importing");
        self.backup_progress = match snapshot_time(snapshot) {
            Some(when) => format!("Importing the backup made {when}…"),
            None => String::from("Importing the backup…"),
        };
        self.backup_changed();
    }

    /// The import went on, finished or stopped.
    pub(super) fn backup_progressed(&mut self, account: AccountId, progress: HistoryImport) {
        if self.backup.account.as_ref() != Some(&account) {
            return;
        }
        // Stopped: nothing more counts. Cancelling: only an end that crossed it.
        let end = matches!(
            progress,
            HistoryImport::Done { .. } | HistoryImport::Failed { .. }
        );
        if self.backup_state == "stopped" || (self.backup_state == "cancelling" && !end) {
            return;
        }
        match progress {
            HistoryImport::Importing { messages } if messages > 0 => {
                self.backup_state = String::from("importing");
                self.backup_progress = format!("Importing… {} messages so far", count(messages));
            }
            HistoryImport::CopyingMedia {
                copied_files,
                left_files,
                total_files,
                copied_bytes,
                total_bytes,
            } => {
                self.backup_state = String::from("copying");
                self.backup.left_files = left_files;
                self.backup.copied_files = copied_files;
                self.backup.total_files = total_files;
                self.backup_fraction = share(copied_bytes, total_bytes);
                self.backup_progress = format!(
                    "Copying photos and files: {} of {} ({} of {})…",
                    count(copied_files + left_files),
                    count(total_files),
                    size_text(copied_bytes),
                    size_text(total_bytes)
                );
            }
            HistoryImport::Done {
                chats,
                messages,
                skipped,
            } => {
                self.backup_state = String::from("done");
                self.backup_fraction = -1.0;
                self.backup_progress = done_text(chats, messages, skipped);
                if self.backup.left_files > 0 {
                    self.backup_progress.push_str(&format!(
                        " {} stay in the backup folder (too big or unreadable): keep the folder to see them.",
                        plural(self.backup.left_files, "photo or file", "photos and files")
                    ));
                } else if !self.backup_copy {
                    self.backup_progress.push_str(
                        " Photos and files load from the backup folder: keep it where it is.",
                    );
                }
                // The imported chats aren't pushed one by one: read the list again.
                if self.account.as_ref() == Some(&account) {
                    self.list_chats(account);
                }
            }
            HistoryImport::Failed { reason } => {
                self.backup_state = String::from("failed");
                self.backup_problem = match reason {
                    HistoryImportFailure::NotSaved => String::from(
                        "Lunfa couldn't save the backup's messages. Those saved so far stay; import again to add the rest.",
                    ),
                    _ => String::from(
                        "The backup couldn't be read: it may be damaged or still being written. Messages saved so far stay.",
                    ),
                };
            }
            _ => {}
        }
        self.backup_changed();
    }

    /// The folder was counted: what a copy costs, and what's missing.
    pub(super) fn backup_inspected(
        &mut self,
        request_id: RequestId,
        media_files: u64,
        media_bytes: u64,
        missing_files: u64,
    ) {
        if self.backup.inspecting != Some(request_id) {
            return;
        }
        self.backup.inspecting = None;
        self.backup_media = if media_files == 0 {
            String::new()
        } else {
            format!(
                "This copies {} ({}) into Lunfa's encrypted storage, so they stay if the backup folder goes.",
                plural(media_files, "photo or file", "photos and files"),
                size_text(media_bytes)
            )
        };
        self.backup_missing = if missing_files == 0 {
            String::new()
        } else {
            format!(
                "{} the backup lists aren't in its folder: they show as a description, or load from Signal if it still has them.",
                plural(missing_files, "photo or file", "photos and files")
            )
        };
        self.backup_changed();
    }

    /// Counting the folder failed: say why there, as an import would.
    pub(super) fn backup_inspect_failed(
        &mut self,
        request_id: Option<RequestId>,
        code: ErrorCode,
        message: &str,
    ) {
        if request_id.is_none() || self.backup.inspecting != request_id {
            return;
        }
        self.backup.inspecting = None;
        self.backup_media.clear();
        self.backup_failed(code, message);
    }

    /// Cancel was answered.
    pub(super) fn backup_cancelled(&mut self, account: &AccountId, stopped: bool) {
        if self.backup.account.as_ref() != Some(account) || self.backup_state != "cancelling" {
            return;
        }
        // Not stopped: it had just ended, and its done or failed is on its way or in.
        if stopped {
            self.backup_state = String::from("stopped");
            self.backup_fraction = -1.0;
            self.backup_progress = if self.backup.total_files > 0 {
                format!(
                    "Stopped. The messages and {} of {} photos and files were kept; import the same backup again to copy the rest.",
                    count(self.backup.copied_files),
                    count(self.backup.total_files)
                )
            } else {
                String::from(
                    "Stopped. The messages imported so far were kept; import the same backup again to add the rest.",
                )
            };
            if self.account.as_ref() == Some(account) {
                self.list_chats(account.clone());
            }
            self.backup_changed();
        }
    }

    /// The ImportBackup command was refused: back to the key step, saying why.
    pub(super) fn backup_failed(&mut self, code: ErrorCode, message: &str) {
        self.backup_state.clear();
        self.backup_problem = match code {
            ErrorCode::NotFound => String::from(
                "There's no Signal backup in that folder. Pick the SignalBackups folder Signal made, or a backup inside it.",
            ),
            ErrorCode::NotAllowed => format!("Can't import it: {message}."),
            ErrorCode::Unsupported => String::from("This account can't import Signal backups."),
            _ => format!("Couldn't start the import: {message}"),
        };
        self.backup_changed();
    }
}

/// "20/12/2026, 10:00" from `signal-backup-2026-12-20-10-00-00`.
fn snapshot_time(snapshot: &str) -> Option<String> {
    let parts: Vec<&str> = snapshot
        .strip_prefix("signal-backup-")?
        .split('-')
        .collect();
    let [year, month, day, hour, minute, _] = parts.as_slice() else {
        return None;
    };
    Some(format!("{day}/{month}/{year}, {hour}:{minute}"))
}

use super::telegram::{plural, thousands as count};
use crate::attachments::size_text;

/// `part` of `whole`, 0..1, in thousandths so it needs no lossy cast.
fn share(part: u64, whole: u64) -> f64 {
    if whole == 0 {
        return 0.0;
    }
    let permille = u128::from(part.min(whole)) * 1000 / u128::from(whole);
    f64::from(u32::try_from(permille).unwrap_or(1000)) / 1000.0
}

fn done_text(chats: u64, messages: u64, skipped: u64) -> String {
    if messages == 0 && chats == 0 {
        return String::from("Nothing new: everything in the backup is already here.");
    }
    let mut text = format!(
        "Imported {} and {}.",
        plural(chats, "chat", "chats"),
        plural(messages, "message", "messages")
    );
    if skipped > 0 {
        text.push_str(&format!(
            " {} left out on purpose (disappearing, view-once or unreadable).",
            count(skipped)
        ));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_backup_folder_name_reads_as_a_date() {
        assert_eq!(
            snapshot_time("signal-backup-2026-12-20-10-00-00").as_deref(),
            Some("20/12/2026, 10:00")
        );
        assert_eq!(snapshot_time("something-else"), None);
    }

    #[test]
    fn the_done_line_counts_and_says_when_nothing_was_new() {
        assert_eq!(
            done_text(3, 1204, 2),
            "Imported 3 chats and 1,204 messages. 2 left out on purpose (disappearing, view-once or unreadable)."
        );
        assert_eq!(done_text(1, 1, 0), "Imported 1 chat and 1 message.");
        assert_eq!(
            done_text(0, 0, 0),
            "Nothing new: everything in the backup is already here."
        );
    }
}
