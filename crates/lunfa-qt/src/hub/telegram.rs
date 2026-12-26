//! The Telegram import screen (#87, on the core's #81): read an export, show its chats
//! and where each one goes, and let the person change that. The core keeps the staged
//! import (in the app DB); this side only shows it and sends the choices.

use lunfa_core::ErrorCode;
use lunfa_core::telegram::TelegramChatKind;
use lunfa_core::telegram::commit::TelegramImportSummary;
use lunfa_core::telegram::stage::{MatchReason, StagedChat, TelegramChoice};
use serde::Serialize;

use super::*;
use crate::attachments::size_text;

/// What the screen shows: nothing, reading the export, the staged chats, or why not.
#[derive(Debug, Default)]
pub(super) struct Telegram {
    /// The account the screen is about.
    account: Option<AccountId>,
    batch: Option<String>,
    chats: Vec<StagedChat>,
    skipped_messages: u64,
    skipped_chats: u64,
    /// The latest stage or get: older answers are dropped.
    latest: Option<RequestId>,
}

/// One row of the screen's list, for QML.
#[derive(Serialize)]
struct ChatJson<'a> {
    key: &'a str,
    name: &'a str,
    /// "Person", "Bot", "Saved Messages", "Group", "Channel".
    kind: &'static str,
    /// `1,204 messages · 87 photos and files (45.2 MB)`.
    counts: String,
    /// `Mar 2019 – Dec 2026`, or "" with no dated message.
    dates: String,
    preview: &'a [String],
    /// "signal", "local" or "skip".
    to: &'static str,
    /// The Signal chat it goes to, with "signal".
    target: &'a str,
    target_name: String,
    /// The suggested Signal chat, if any, and why.
    suggestion: &'a str,
    suggestion_name: String,
    suggested_by: &'static str,
}

/// A Signal chat it can go to, for the picker.
#[derive(Serialize)]
struct TargetJson<'a> {
    chat: &'a str,
    title: &'a str,
    /// "direct", "group" or "note": a person's chat goes to a direct chat or notes.
    kind: &'static str,
    /// A Lunfa-only chat an earlier import made: not a Signal chat to move into.
    local: bool,
}

/// Opens the screen: the staged import if there is one, else the folder picker asks.
pub(super) fn open_telegram(hub: &mut UiHub) {
    let Some(account) = hub.account.clone() else {
        return;
    };
    hub.telegram = Telegram {
        account: Some(account.clone()),
        ..Telegram::default()
    };
    let request_id = hub.request_id();
    hub.telegram.latest = Some(request_id);
    hub.pending.insert(request_id, Pending::TelegramGet);
    hub.submit(Command::GetTelegramStaged {
        request_id,
        account,
    });
    hub.telegram_state = String::from("opening");
    hub.telegram_problem.clear();
    hub.sync_telegram();
}

/// Reads the export in `folder` (a `file:` URL from the folder picker, or a path).
pub(super) fn stage_telegram(hub: &mut UiHub, folder: String) {
    let Some(account) = hub.telegram.account.clone().or_else(|| hub.account.clone()) else {
        return;
    };
    let path = if folder.starts_with("file:") {
        match crate::save::path_from_file_url(&folder) {
            Some(path) => path.to_string_lossy().into_owned(),
            None => return,
        }
    } else {
        folder
    };
    hub.telegram = Telegram {
        account: Some(account.clone()),
        ..Telegram::default()
    };
    let request_id = hub.request_id();
    hub.telegram.latest = Some(request_id);
    hub.pending.insert(request_id, Pending::TelegramStage);
    hub.submit(Command::StageTelegramImport {
        request_id,
        account,
        path,
    });
    hub.telegram_state = String::from("reading");
    hub.telegram_progress = -1.0;
    hub.telegram_problem.clear();
    hub.sync_telegram();
}

/// Where the staged chat `key` goes: `to` is "signal" (into `chat`), "local" or "skip".
pub(super) fn set_telegram_match(hub: &mut UiHub, key: String, to: String, chat: String) {
    let (Some(account), Some(batch)) = (hub.telegram.account.clone(), hub.telegram.batch.clone())
    else {
        return;
    };
    let choice = match to.as_str() {
        "signal" => match ChatId::try_from(chat) {
            Ok(chat) => TelegramChoice::Signal { chat },
            Err(_) => return,
        },
        "local" => TelegramChoice::Local,
        "skip" => TelegramChoice::Skip,
        _ => return,
    };
    send_match(hub, account, batch, key, choice);
}

/// One choice for many rows at once: `action` is "skip_groups" (groups and channels are
/// skipped), "skip_unmatched" (chats that would become read-only chats of their own are
/// skipped) or "accept_suggestions" (every suggested Signal chat is taken, name matches
/// too). Each changed row is one `SetTelegramMatch`, as if picked by hand.
pub(super) fn bulk_telegram(hub: &mut UiHub, action: String) {
    let (Some(account), Some(batch)) = (hub.telegram.account.clone(), hub.telegram.batch.clone())
    else {
        return;
    };
    let Some(changes) = bulk_choices(&hub.telegram.chats, &action) else {
        tracing::warn!("unknown Telegram bulk action; nothing changed");
        return;
    };
    for (key, choice) in changes {
        send_match(hub, account.clone(), batch.clone(), key, choice);
    }
}

/// The rows `action` changes, with their new choice; `None` for an unknown action.
fn bulk_choices(chats: &[StagedChat], action: &str) -> Option<Vec<(String, TelegramChoice)>> {
    let pick: fn(&StagedChat) -> Option<TelegramChoice> = match action {
        "skip_groups" => |c| {
            matches!(c.kind, TelegramChatKind::Group | TelegramChatKind::Channel)
                .then_some(TelegramChoice::Skip)
        },
        "skip_unmatched" => |c| (c.choice == TelegramChoice::Local).then_some(TelegramChoice::Skip),
        "accept_suggestions" => |c| {
            c.suggestion
                .clone()
                .map(|chat| TelegramChoice::Signal { chat })
        },
        _ => return None,
    };
    Some(
        chats
            .iter()
            .filter_map(|c| {
                pick(c)
                    .filter(|to| *to != c.choice)
                    .map(|to| (c.key.clone(), to))
            })
            .collect(),
    )
}

/// Asks core to put the staged chat `key` where `choice` says.
fn send_match(
    hub: &mut UiHub,
    account: AccountId,
    batch: String,
    key: String,
    choice: TelegramChoice,
) {
    let request_id = hub.request_id();
    hub.pending.insert(request_id, Pending::TelegramMatch);
    hub.submit(Command::SetTelegramMatch {
        request_id,
        account,
        batch,
        chat: key,
        choice,
    });
}

/// Drops the staged import; the screen goes back to picking a folder.
pub(super) fn discard_telegram(hub: &mut UiHub) {
    let (Some(account), Some(batch)) = (hub.telegram.account.clone(), hub.telegram.batch.take())
    else {
        return;
    };
    let request_id = hub.request_id();
    hub.pending.insert(request_id, Pending::TelegramDiscard);
    hub.submit(Command::DiscardTelegramImport {
        request_id,
        account,
        batch,
    });
    hub.telegram.chats.clear();
    hub.telegram_state = String::new();
    hub.sync_telegram();
}

/// Saves the staged import into the history. The screen shows the progress; closing it
/// lets the import go on.
pub(super) fn commit_telegram(hub: &mut UiHub) {
    let (Some(account), Some(batch)) = (hub.telegram.account.clone(), hub.telegram.batch.clone())
    else {
        return;
    };
    let request_id = hub.request_id();
    hub.pending.insert(request_id, Pending::TelegramCommit);
    hub.submit(Command::CommitTelegramImport {
        request_id,
        account,
        batch,
    });
    hub.telegram_state = String::from("importing");
    hub.telegram_import_done = 0;
    hub.telegram_import_total = 0;
    hub.telegram_problem.clear();
    hub.sync_telegram();
}

/// Stops the save that is running. The core undoes it, keeps the import staged, and
/// then answers the save with `cancelled`, which takes the screen back to the choices.
pub(super) fn cancel_telegram(hub: &mut UiHub) {
    if hub.telegram_state != "importing" {
        return;
    }
    let (Some(account), Some(batch)) = (hub.telegram.account.clone(), hub.telegram.batch.clone())
    else {
        return;
    };
    let request_id = hub.request_id();
    hub.pending.insert(request_id, Pending::TelegramCancel);
    hub.submit(Command::CancelTelegramImport {
        request_id,
        account,
        batch,
    });
    hub.telegram_state = String::from("cancelling");
    hub.sync_telegram();
}

/// Asks for the shown account's saved imports (Settings).
pub(super) fn list_telegram_imports(hub: &mut UiHub) {
    let Some(account) = hub.account.clone() else {
        return;
    };
    let request_id = hub.request_id();
    hub.pending.insert(request_id, Pending::TelegramList);
    hub.submit(Command::ListTelegramImports {
        request_id,
        account,
    });
}

/// Moves one chat of a saved import (Settings): `to` is "signal" (into `chat`), "local"
/// (a Lunfa-only chat of its own) or "skip" (its messages are removed).
pub(super) fn rematch_telegram_chat(
    hub: &mut UiHub,
    batch: String,
    key: String,
    to: String,
    chat: String,
) {
    let Some(account) = hub.account.clone() else {
        return;
    };
    let choice = match to.as_str() {
        "signal" => match ChatId::try_from(chat) {
            Ok(chat) => TelegramChoice::Signal { chat },
            Err(_) => return,
        },
        "local" => TelegramChoice::Local,
        "skip" => TelegramChoice::Skip,
        _ => return,
    };
    let request_id = hub.request_id();
    hub.pending.insert(request_id, Pending::TelegramRematch);
    hub.submit(Command::SetTelegramImportMatch {
        request_id,
        account,
        batch,
        chat: key,
        choice,
    });
}

/// Removes a saved import and what it brought; Settings' list follows.
pub(super) fn remove_telegram_import(hub: &mut UiHub, batch: String) {
    let Some(account) = hub.account.clone() else {
        return;
    };
    let request_id = hub.request_id();
    hub.pending.insert(request_id, Pending::TelegramRemove);
    hub.submit(Command::RemoveTelegramImport {
        request_id,
        account,
        batch,
    });
}

/// The screen closed: the staged import stays in the core, for next time. An import
/// that is being saved goes on; its end is told as a notice then.
pub(super) fn close_telegram(hub: &mut UiHub) {
    hub.telegram_closed_while_importing =
        hub.telegram_state == "importing" || hub.telegram_state == "cancelling";
    hub.telegram = Telegram::default();
    hub.telegram_state = String::new();
    hub.telegram_problem.clear();
    hub.sync_telegram();
}

impl UiHub {
    /// The core staged an import (or showed the staged one again).
    pub(super) fn telegram_staged(
        &mut self,
        request_id: RequestId,
        account: AccountId,
        batch: String,
        chats: Vec<StagedChat>,
        skipped: (u64, u64),
    ) {
        if self.telegram.latest != Some(request_id)
            || self.telegram.account.as_ref() != Some(&account)
        {
            return;
        }
        self.telegram.batch = Some(batch);
        self.telegram.chats = chats;
        (self.telegram.skipped_messages, self.telegram.skipped_chats) = skipped;
        self.telegram_state = String::from("ready");
        self.sync_telegram();
    }

    /// Reading the export: `done` of `total` bytes.
    pub(super) fn telegram_reading(&mut self, account: &AccountId, done: u64, total: u64) {
        if self.telegram_state != "reading" || self.telegram.account.as_ref() != Some(account) {
            return;
        }
        let progress = done
            .saturating_mul(1000)
            .checked_div(total)
            .and_then(|permille| u32::try_from(permille.min(1000)).ok())
            .map_or(-1.0, |permille| f64::from(permille) / 1000.0);
        update!(self.telegram_progress = progress, telegram_changed);
    }

    /// One chat's choice, as the core keeps it now.
    pub(super) fn telegram_match_set(
        &mut self,
        account: &AccountId,
        batch: &str,
        chat: StagedChat,
    ) {
        if self.telegram.account.as_ref() != Some(account)
            || self.telegram.batch.as_deref() != Some(batch)
        {
            return;
        }
        if let Some(row) = self.telegram.chats.iter_mut().find(|c| c.key == chat.key) {
            *row = chat;
            self.sync_telegram();
        }
    }

    /// Saving: `done` of `total` messages so far.
    pub(super) fn telegram_committing(
        &mut self,
        account: &AccountId,
        batch: &str,
        done: u64,
        total: u64,
    ) {
        if self.telegram_state != "importing"
            || self.telegram.account.as_ref() != Some(account)
            || self.telegram.batch.as_deref() != Some(batch)
        {
            return;
        }
        let count = |n: u64| i32::try_from(n).unwrap_or(i32::MAX);
        self.telegram_import_done = count(done.min(total));
        self.telegram_import_total = count(total);
        self.telegram_changed();
    }

    /// Saved: the screen (or, when it was closed, a notice) says what came in.
    pub(super) fn telegram_imported(
        &mut self,
        account: &AccountId,
        chats: u64,
        messages: u64,
        media: u64,
        left_out: LeftOut,
    ) {
        let text = imported_text(chats, messages, media, left_out);
        // A cancel that came too late (the save had ended) changes nothing: it's saved.
        let saving = self.telegram_state == "importing" || self.telegram_state == "cancelling";
        if self.telegram.account.as_ref() == Some(account) && saving {
            self.telegram.batch = None;
            self.telegram.chats.clear();
            self.telegram_state = String::from("done");
            self.telegram_done_text = text;
            self.sync_telegram();
        } else if std::mem::take(&mut self.telegram_closed_while_importing) {
            self.notice(format!("Telegram import done. {text}"));
        }
    }

    /// Settings' list of saved imports.
    pub(super) fn telegram_imports_listed(
        &mut self,
        account: &AccountId,
        imports: &[TelegramImportSummary],
    ) {
        if self.account.as_ref() != Some(account) {
            return;
        }
        #[derive(Serialize)]
        struct SavedJson<'a> {
            key: &'a str,
            /// `Martín · Person · 12 messages`.
            label: String,
            /// `In Martín` or `In a Lunfa-only chat`.
            place: String,
            /// The chat its messages are in now.
            chat: &'a str,
            /// That chat is a Lunfa-only one.
            local: bool,
            /// "Person", "Group"…: a person's chat can't go into a group.
            kind: &'static str,
        }
        #[derive(Serialize)]
        struct ImportJson<'a> {
            batch: &'a str,
            /// `24 Dec 2026 · 5 chats · 1,204 messages`.
            label: String,
            chats: Vec<SavedJson<'a>>,
        }
        let rows: Vec<ImportJson<'_>> = imports
            .iter()
            .map(|i| ImportJson {
                batch: &i.batch,
                label: format!(
                    "{} · {} · {}",
                    format::day_of(&*self.clock, i.imported_at_ms)
                        .map(|d| d.strftime("%-d %b %Y").to_string())
                        .unwrap_or_default(),
                    plural(i.chats, "chat", "chats"),
                    plural(i.messages, "message", "messages"),
                ),
                chats: i
                    .saved_chats
                    .iter()
                    .map(|c| {
                        let now = self.chats.get(&c.chat);
                        let local = now.is_none_or(|n| n.local_only);
                        SavedJson {
                            key: &c.key,
                            // Saved Messages has no name of its own.
                            label: [
                                c.name.trim().to_owned(),
                                kind_text(c.kind).to_owned(),
                                plural(c.messages, "message", "messages"),
                            ]
                            .into_iter()
                            .filter(|p| !p.is_empty())
                            .collect::<Vec<_>>()
                            .join(" · "),
                            place: match now {
                                Some(n) if !n.local_only => format!("In {}", n.title),
                                _ => String::from("In a Lunfa-only chat"),
                            },
                            chat: c.chat.as_str(),
                            local,
                            kind: kind_text(c.kind),
                        }
                    })
                    .collect(),
            })
            .collect();
        let json = serde_json::to_string(&rows).unwrap_or_else(|_| String::from("[]"));
        update!(self.telegram_imports = json, telegram_imports_changed);
        // The chats a saved one can move into, for Settings' picker.
        self.sync_telegram();
    }

    /// One saved import is gone: say so, and list again.
    /// A saved import's chat moved: Settings' list is read again, and a notice says so.
    pub(super) fn telegram_import_rematched(
        &mut self,
        account: &AccountId,
        moved_to: Option<&ChatId>,
        messages: u64,
        not_moved: u64,
    ) {
        if self.account.as_ref() != Some(account) {
            return;
        }
        let what = plural(messages, "message", "messages");
        let mut text = match moved_to.and_then(|id| self.chats.get(id)) {
            None if moved_to.is_none() => format!("Removed {what} imported from Telegram."),
            Some(chat) if !chat.local_only => format!("Moved {what} into {}.", chat.title),
            _ => format!("Moved {what} into a Lunfa-only chat."),
        };
        // Rare: their author had no free millisecond there, so they stayed.
        if not_moved > 0 {
            text.push_str(&format!(
                " {} stayed in the old chat.",
                plural(not_moved, "message", "messages")
            ));
        }
        self.notice(text);
        list_telegram_imports(self);
    }

    pub(super) fn telegram_import_removed(&mut self, account: &AccountId, messages: u64) {
        self.notice(format!(
            "Removed the Telegram import: {}.",
            plural(messages, "message", "messages")
        ));
        if self.account.as_ref() == Some(account) {
            list_telegram_imports(self);
        }
    }

    /// A Telegram command failed: the screen says why. Returns the error bar's text
    /// instead when the screen has nothing to show it on.
    pub(super) fn telegram_failed(&mut self, pending: &Pending, code: ErrorCode, message: &str) {
        match pending {
            // Nothing staged yet: the screen asks for a folder.
            Pending::TelegramGet if code == ErrorCode::NotFound => {
                if self.telegram_state == "opening" {
                    self.telegram_state = String::new();
                    self.sync_telegram();
                }
            }
            Pending::TelegramGet | Pending::TelegramStage => {
                self.telegram_state = String::new();
                self.telegram_problem = match code {
                    ErrorCode::NotFound => String::from(
                        "That folder has no result.json. Pick the folder Telegram Desktop exported to, with “Machine-readable JSON” chosen as the format.",
                    ),
                    ErrorCode::InvalidCommand => String::from(
                        "That isn't a Telegram Desktop export Lunfa can read. Export again as “Machine-readable JSON”.",
                    ),
                    ErrorCode::TooLarge => String::from(
                        "That export is too large for Lunfa to read. Export fewer chats at a time.",
                    ),
                    _ => format!("Couldn't read the export: {message}"),
                };
                self.sync_telegram();
            }
            Pending::TelegramMatch => {
                self.telegram_problem = if code == ErrorCode::NotFound {
                    String::from("That Signal chat is gone. Pick another one.")
                } else if code == ErrorCode::NotAllowed {
                    // Written for people: a group into a one-to-one chat, or a request.
                    message.to_owned()
                } else {
                    format!("Couldn't change where it goes: {message}")
                };
                self.sync_telegram();
            }
            // Cancelled: nothing was kept and it's still staged, so the choices show
            // again, as they were. Closed meanwhile: there is nothing to tell.
            Pending::TelegramCommit if code == ErrorCode::Cancelled => {
                self.telegram_closed_while_importing = false;
                if self.telegram_state == "cancelling" || self.telegram_state == "importing" {
                    self.telegram_state = String::from("ready");
                    self.telegram_import_done = 0;
                    self.telegram_import_total = 0;
                    self.sync_telegram();
                }
            }
            // The save had already ended: its own answer says how.
            Pending::TelegramCancel if code == ErrorCode::NotFound => {}
            Pending::TelegramCancel => {
                if self.telegram_state == "cancelling" {
                    self.telegram_state = String::from("importing");
                    self.telegram_problem = format!("Couldn't stop the import: {message}");
                    self.sync_telegram();
                }
            }
            Pending::TelegramCommit => {
                let why = match code {
                    ErrorCode::Busy => String::from(
                        "Another Telegram import is being saved: wait for it, then try again.",
                    ),
                    ErrorCode::TooLarge => String::from(
                        "There isn't room to save it all. Nothing was kept: free some disk space, then try again.",
                    ),
                    _ => format!(
                        "Couldn't import: {message}. Nothing was kept, so you can try again."
                    ),
                };
                if self.telegram_state == "importing" || self.telegram_state == "cancelling" {
                    self.telegram_state = String::from("ready");
                    self.telegram_problem = why;
                    self.sync_telegram();
                } else {
                    self.telegram_closed_while_importing = false;
                    self.report_error(None, why);
                }
            }
            Pending::TelegramRematch => {
                let why = if code == ErrorCode::NotFound {
                    String::from("Couldn't move it: that chat or import is gone.")
                } else if code == ErrorCode::NotAllowed {
                    message.to_owned()
                } else {
                    format!("Couldn't move the Telegram chat: {message}")
                };
                self.report_error(None, why);
            }
            Pending::TelegramRemove => {
                self.report_error(
                    None,
                    format!("Couldn't remove the Telegram import: {message}"),
                );
            }
            // Listing and discarding are quiet: Settings shows no list, the screen moved on.
            _ => tracing::debug!(?code, "a Telegram command failed"),
        }
    }

    /// Builds the screen's properties from `self.telegram`.
    pub(super) fn sync_telegram(&mut self) {
        let title = |chat: &ChatId| {
            self.chats
                .get(chat)
                .map(|c| c.title.clone())
                .unwrap_or_default()
        };
        let rows: Vec<ChatJson<'_>> = self
            .telegram
            .chats
            .iter()
            .map(|c| {
                let (to, target) = match &c.choice {
                    TelegramChoice::Signal { chat } => ("signal", chat.as_str()),
                    TelegramChoice::Local => ("local", ""),
                    TelegramChoice::Skip => ("skip", ""),
                };
                ChatJson {
                    key: &c.key,
                    name: &c.name,
                    kind: kind_text(c.kind),
                    counts: counts_text(c),
                    dates: dates_text(&*self.clock, c.first_ms, c.last_ms),
                    preview: &c.preview,
                    to,
                    target,
                    target_name: match &c.choice {
                        TelegramChoice::Signal { chat } => title(chat),
                        _ => String::new(),
                    },
                    suggestion: c.suggestion.as_ref().map_or("", ChatId::as_str),
                    suggestion_name: c.suggestion.as_ref().map(title).unwrap_or_default(),
                    suggested_by: match c.suggested_by {
                        Some(MatchReason::Phone) => "same phone number",
                        Some(MatchReason::Name) => "same name",
                        Some(MatchReason::NoteToSelf) => "your notes",
                        None => "",
                    },
                }
            })
            .collect();
        self.telegram_chats = serde_json::to_string(&rows).unwrap_or_else(|_| String::from("[]"));
        self.telegram_summary = summary_text(
            &self.telegram.chats,
            self.telegram.skipped_messages,
            self.telegram.skipped_chats,
        );
        let ids = self.chats.all_ids();
        let mut targets: Vec<TargetJson<'_>> = ids
            .iter()
            .filter_map(|id| self.chats.get(id))
            // The core refuses a message request or a blocked chat as a target.
            .filter(|c| !c.request && !c.blocked)
            .map(|c| TargetJson {
                chat: c.id.as_str(),
                title: &c.title,
                kind: match c.kind {
                    lunfa_core::ChatKind::Direct => "direct",
                    lunfa_core::ChatKind::Group => "group",
                    lunfa_core::ChatKind::NoteToSelf => "note",
                },
                local: c.local_only,
            })
            .collect();
        targets.sort_by_key(|t| crate::chats::fold(t.title));
        self.telegram_targets =
            serde_json::to_string(&targets).unwrap_or_else(|_| String::from("[]"));
        self.telegram_changed();
    }
}

fn kind_text(kind: TelegramChatKind) -> &'static str {
    match kind {
        TelegramChatKind::Personal => "Person",
        TelegramChatKind::Bot => "Bot",
        TelegramChatKind::Saved => "Saved Messages",
        TelegramChatKind::Group => "Group",
        TelegramChatKind::Channel => "Channel",
    }
}

/// `1 message`, `1,204 messages · 87 photos and files (45.2 MB)`.
fn counts_text(chat: &StagedChat) -> String {
    let messages = match chat.messages {
        1 => String::from("1 message"),
        n => format!("{} messages", thousands(n)),
    };
    match chat.media {
        0 => messages,
        1 => format!(
            "{messages} · 1 photo or file ({})",
            size_text(chat.media_bytes)
        ),
        n => format!(
            "{messages} · {} photos and files ({})",
            thousands(n),
            size_text(chat.media_bytes)
        ),
    }
}

/// `1 chat`, `1,204 messages`.
pub(super) fn plural(n: u64, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{} {many}", thousands(n))
    }
}

/// The files an import left out: all of them, and how many of those were too big.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct LeftOut {
    pub(super) all: u64,
    pub(super) too_large: u64,
}

/// `Imported 1,204 messages into 5 chats, with 87 photos and files. 2 files over 100 MB
/// were left out. 1 file wasn't in the export.`
fn imported_text(chats: u64, messages: u64, media: u64, left_out: LeftOut) -> String {
    let mut text = format!(
        "Imported {} into {}",
        plural(messages, "message", "messages"),
        plural(chats, "chat", "chats")
    );
    if media > 0 {
        text.push_str(&format!(
            ", with {}",
            plural(media, "photo or file", "photos and files")
        ));
    }
    text.push('.');
    let too_large = left_out.too_large.min(left_out.all);
    let missing = left_out.all - too_large;
    if too_large > 0 {
        text.push_str(&format!(
            " {} over 100 MB {} left out.",
            plural(too_large, "file", "files"),
            if too_large == 1 { "was" } else { "were" }
        ));
    }
    if missing > 0 {
        text.push_str(&format!(
            " {} {} in the export.",
            plural(missing, "file", "files"),
            if missing == 1 { "wasn't" } else { "weren't" }
        ));
    }
    text
}

/// `1204` as `1,204`.
pub(super) fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// `Mar 2019 – Dec 2026`, `Dec 2026` when both are that month, "" with no dates.
fn dates_text(clock: &dyn Clock, first: Option<u64>, last: Option<u64>) -> String {
    let month = |ms: u64| format::day_of(clock, ms).map(|d| d.strftime("%b %Y").to_string());
    match (first.and_then(month), last.and_then(month)) {
        (Some(a), Some(b)) if a == b => a,
        (Some(a), Some(b)) => format!("{a} – {b}"),
        (Some(a), None) | (None, Some(a)) => a,
        (None, None) => String::new(),
    }
}

/// `3 chats into Signal chats, 5 into Lunfa-only chats, 2 skipped.` plus what can't be
/// read.
fn summary_text(chats: &[StagedChat], skipped_messages: u64, skipped_chats: u64) -> String {
    if chats.is_empty() {
        return String::new();
    }
    let count = |want: &str| {
        chats
            .iter()
            .filter(|c| match &c.choice {
                TelegramChoice::Signal { .. } => want == "signal",
                TelegramChoice::Local => want == "local",
                TelegramChoice::Skip => want == "skip",
            })
            .count()
    };
    let plural = |n: usize, one: &str, many: &str| {
        if n == 1 {
            format!("1 {one}")
        } else {
            format!("{n} {many}")
        }
    };
    let mut parts = vec![
        format!(
            "{} into Signal chats",
            plural(count("signal"), "chat", "chats")
        ),
        format!("{} into Lunfa-only chats", count("local")),
        format!("{} not imported", count("skip")),
    ];
    if skipped_messages > 0 {
        parts.push(format!(
            "{} {} Lunfa can't show (polls, locations, games…)",
            thousands(skipped_messages),
            if skipped_messages == 1 {
                "message"
            } else {
                "messages"
            }
        ));
    }
    if skipped_chats > 0 {
        parts.push(plural(
            usize::try_from(skipped_chats).unwrap_or(usize::MAX),
            "chat couldn't be read",
            "chats couldn't be read",
        ));
    }
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::{LeftOut, imported_text};

    #[test]
    fn the_done_line_tells_too_big_files_from_ones_the_export_lacked() {
        let none = imported_text(2, 1204, 87, LeftOut::default());
        assert_eq!(
            none,
            "Imported 1,204 messages into 2 chats, with 87 photos and files."
        );
        let both = imported_text(
            1,
            3,
            0,
            LeftOut {
                all: 3,
                too_large: 2,
            },
        );
        assert_eq!(
            both,
            "Imported 3 messages into 1 chat. 2 files over 100 MB were left out. \
             1 file wasn't in the export."
        );
        let missing = imported_text(
            1,
            1,
            0,
            LeftOut {
                all: 2,
                too_large: 0,
            },
        );
        assert!(
            missing.ends_with(" 2 files weren't in the export."),
            "{missing}"
        );
    }
}
