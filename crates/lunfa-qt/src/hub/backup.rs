//! The Signal backup import screen (#45, on the core's #254): pick the `SignalBackups`
//! folder a phone or Signal Desktop made, type the account's recovery key, and watch the
//! import. The key goes to the core in one command and is not kept here.

use lunfa_core::backup::{DEMO_BACKUP_PATH, RecoveryKey};
use lunfa_core::{ErrorCode, HistoryImport, HistoryImportFailure};

use super::*;

/// What QML passes in the demo, which has no backup on disk.
const DEMO_FOLDER: &str = "demo:backup";

/// The account the screen is about, and the import's latest command.
#[derive(Debug, Default)]
pub(super) struct Backup {
    account: Option<AccountId>,
    folder: Option<String>,
}

/// Opens the screen on the folder step (or on the import, if one is running).
pub(super) fn open_backup(hub: &mut UiHub) {
    if matches!(hub.backup_state.as_str(), "starting" | "importing") {
        return;
    }
    hub.backup = Backup {
        account: hub.account.clone(),
        folder: None,
    };
    hub.backup_state.clear();
    hub.backup_folder.clear();
    hub.backup_problem.clear();
    hub.backup_progress.clear();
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
    hub.backup_folder.clone_from(&path);
    hub.backup.folder = Some(path);
    hub.backup_problem.clear();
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
        media: lunfa_core::backup::BackupMedia::Copy,
    });
    hub.backup_state = String::from("starting");
    hub.backup_problem.clear();
    hub.backup_changed();
    true
}

/// Closes the screen. A running import goes on; reopening shows it.
pub(super) fn close_backup(hub: &mut UiHub) {
    if matches!(hub.backup_state.as_str(), "done" | "failed") {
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
        match progress {
            HistoryImport::Importing { messages } if messages > 0 => {
                self.backup_state = String::from("importing");
                self.backup_progress = format!("Importing… {} messages so far", count(messages));
            }
            HistoryImport::Done {
                chats,
                messages,
                skipped,
            } => {
                self.backup_state = String::from("done");
                self.backup_progress = done_text(chats, messages, skipped);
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
