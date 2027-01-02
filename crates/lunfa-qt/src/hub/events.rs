//! The core's events: each one lands in the property or model it changes.

use super::*;

/// What the window says when a send fails. A send the allow-list refused never left the
/// computer, and the core's own text names `lunfa-cli`'s flag, so the window says it in
/// its own words.
pub(super) fn send_failure_text(code: ErrorCode, message: String) -> String {
    match code {
        // The core refuses for three reasons: unlinked (#50), a chat closed to sends
        // (#208), and the testing guard. Only the guard's gets the guard's words.
        ErrorCode::NotAllowed if message == lunfa_core::UNLINKED => String::from(
            "Not sent: this computer was unlinked from your phone. Link it again to send.",
        ),
        ErrorCode::NotAllowed if message.contains("send allow-list") => {
            format!("Not sent: this chat isn't on the send allow-list ({SEND_ALLOW_LIST_ENV}).")
        }
        ErrorCode::NotAllowed => format!("Not sent: {message}"),
        // The core keeps it failed, with Retry: a retry goes at its own time, which
        // their apps read as the same message, never twice.
        ErrorCode::MaybeSent => String::from("This may have arrived. It's safe to send it again."),
        _ => message,
    }
}

impl UiHub {
    /// Applies a batch of core events. Runs on the Qt thread.
    pub(crate) fn apply_events(&mut self, events: Vec<Event>) {
        for event in events {
            self.apply(event);
        }
    }

    pub(super) fn apply(&mut self, event: Event) {
        // A send answered: forget the copy kept for "Send anyway", unless this answer
        // holds it (the Error arm takes it then).
        let holds = matches!(
            &event,
            Event::Error {
                code: ErrorCode::UntrustedIdentity,
                ..
            }
        );
        if let (false, Some(id)) = (holds, event.request_id()) {
            safety::answered(self, id);
        }
        match event {
            Event::Pong { request_id } => {
                if let Some(Pending::Ping(sent)) = self.pending.remove(&request_id) {
                    let micros = sent.elapsed().as_micros();
                    self.last_ping = format!("answered in {micros} µs");
                    self.last_ping_changed();
                }
            }
            Event::Info {
                backend,
                server,
                production_link,
                ..
            } => {
                update!(self.backend = backend, backend_changed);
                let server = server.map(|s| s.as_str().to_owned()).unwrap_or_default();
                self.production_link_shown = production_link.is_some();
                self.production_link = production_link.unwrap_or(false);
                // server_changed also tells QML about the switch.
                self.server = server;
                self.server_changed();
            }
            Event::LinkUrl {
                for_request,
                url,
                expires_in_secs,
            } => self.link_url(for_request, &url, expires_in_secs),
            Event::Linked {
                request_id,
                account,
            } => self.linked(request_id, account),
            Event::LinkCancelled { request_id } => {
                self.pending.remove(&request_id);
            }
            Event::VideoReady {
                request_id,
                url,
                streaming,
                ..
            } => {
                let gif = matches!(self.pending.remove(&request_id), Some(Pending::OpenGif));
                if !self.gif_ready(request_id, &url, gif) {
                    self.video_ready(request_id, url, streaming);
                }
            }
            Event::VideoClosed { request_id } => {
                self.pending.remove(&request_id);
            }
            // Recording a voice note (hub/recording.rs).
            Event::VoiceNotePath { request_id, path } => {
                if matches!(
                    self.pending.remove(&request_id),
                    Some(Pending::VoiceNotePath)
                ) {
                    self.voice_note_path(request_id, path);
                }
            }
            Event::VoiceNoteDiscarded { request_id } => {
                self.pending.remove(&request_id);
            }
            Event::AttachmentData {
                request_id,
                account,
                variant,
                content_type,
                data,
                ..
            } => {
                let key = match self.pending.remove(&request_id) {
                    Some(Pending::Attachment { key, .. }) => key,
                    Some(Pending::Save { path, name }) => {
                        self.write_saved(request_id, &path, &name, &data);
                        return;
                    }
                    Some(Pending::Voice(key)) => {
                        if self.account.as_ref() == Some(&account) {
                            self.voice_arrived(key, &content_type, &data);
                        }
                        return;
                    }
                    _ => return,
                };
                if self.account.as_ref() != Some(&account) {
                    return;
                }
                let url = crate::attachments::picture_url(&content_type, &data);
                self.attachment_arrived(key, variant, url);
            }
            Event::ConnectionState {
                request_id,
                account,
                state,
            } => {
                if let Some(id) = request_id {
                    self.pending.remove(&id);
                }
                let unlinked = state == ConnectionState::Unlinked;
                let changed = if unlinked {
                    self.unlinked.insert(account.clone())
                } else {
                    self.unlinked.remove(&account)
                };
                if changed {
                    self.sync_accounts();
                }
                if self.account.as_ref() == Some(&account) {
                    self.account_connection = Some(state);
                    self.notifications.connection_changed(state);
                    self.sync_startup();
                    if changed {
                        self.sync_header();
                        self.sync_scheduled();
                    }
                }
            }
            // Show log, on the startup screen.
            Event::Log { request_id, lines } => {
                if matches!(self.pending.remove(&request_id), Some(Pending::Log)) {
                    let text = if lines.is_empty() {
                        String::from("This run has logged nothing yet.")
                    } else {
                        lines.join("\n")
                    };
                    update!(self.startup_log = text, startup_log_changed);
                }
            }
            // The history banner, for the account on screen.
            Event::HistoryImport { account, progress } => {
                if self.account.as_ref() != Some(&account) {
                    return;
                }
                if self.history.update(progress) {
                    // The imported chats aren't pushed one by one: read the list again.
                    self.list_chats(account);
                }
                self.sync_history();
            }
            // Only the account count shows yet; the account rail (#112) draws names.
            Event::AccountUpdated { account } => self.account_updated(account),
            // `old_key_copies` is UI's to draw (#307).
            Event::AppLock {
                request_id,
                enabled,
                locked,
                old_key_copies,
            } => self.app_lock_reported(request_id, enabled, locked, old_key_copies),
            // Drafts and scroll anchors are saved as they change; nothing to do (#41).
            Event::ChatStateSaved { request_id, .. } => {
                self.pending.remove(&request_id);
            }
            // The backup import screen (#45).
            Event::BackupImportStarted {
                request_id,
                account,
                snapshot,
            } => {
                self.pending.remove(&request_id);
                self.backup_started(&account, &snapshot);
            }
            Event::BackupImport { account, progress } => {
                self.backup_progressed(account, progress);
            }
            Event::BackupInspected {
                request_id,
                media_files,
                media_bytes,
                missing_files,
                ..
            } => {
                self.pending.remove(&request_id);
                self.backup_inspected(request_id, media_files, media_bytes, missing_files);
            }
            // Making a Signal backup (#284).
            Event::BackupCreateStarted {
                request_id,
                account,
            } => {
                self.pending.remove(&request_id);
                self.backup_make_started(&account);
            }
            Event::BackupCreate { account, progress } => {
                self.backup_make_progressed(&account, progress);
            }
            Event::BackupImportCancelled {
                request_id,
                account,
                stopped,
            } => {
                self.pending.remove(&request_id);
                self.backup_cancelled(&account, stopped);
            }
            // Message requests (#208): the chat_updated or chat_removed push before each
            // answer redraws the chat.
            // Blocking takes the person off the read-receipt list (#85): ask for it again.
            Event::ChatBlocked {
                request_id,
                account,
                ..
            } => {
                self.pending.remove(&request_id);
                self.forget_receipts(&account);
            }
            Event::Forwarded {
                request_id,
                sent,
                failed,
                ..
            } => {
                if matches!(self.pending.remove(&request_id), Some(Pending::Forward)) {
                    self.forwarded(request_id, &sent, failed);
                }
            }
            // Safety numbers (hub/safety.rs).
            Event::SafetyNumber {
                request_id,
                account,
                chat,
                digits,
                scannable,
                verified,
                changed,
            } => {
                if matches!(
                    self.pending.remove(&request_id),
                    Some(Pending::SafetyNumber)
                ) {
                    self.safety_number_shown(
                        &account, &chat, &digits, &scannable, verified, changed,
                    );
                }
            }
            Event::HeldPeople {
                request_id,
                account,
                chat,
                people,
            } => {
                if matches!(self.pending.remove(&request_id), Some(Pending::HeldPeople)) {
                    self.held_people(request_id, &account, &chat, people);
                }
            }
            Event::SafetyNumberAccepted { request_id, .. } => {
                if matches!(
                    self.pending.remove(&request_id),
                    Some(Pending::AcceptSafetyNumber)
                ) {
                    self.safety_number_accepted(request_id);
                }
            }
            Event::ChatAccepted { request_id, .. }
            | Event::ChatUnblocked { request_id, .. }
            | Event::ChatDeleted { request_id, .. } => {
                self.pending.remove(&request_id);
            }
            Event::ChatRemoved { account, chat } => self.chat_removed(&account, &chat),
            Event::ViewOnceOpened {
                request_id,
                content_type,
                data,
                ..
            } => self.view_once_opened(request_id, &content_type, &data),
            // The header follows the chat_updated that came first.
            Event::ChatTimerSet { request_id, .. } => {
                self.pending.remove(&request_id);
            }
            Event::ReadReceipts {
                request_id,
                account,
                signal,
                people,
            } => self.receipts_listed(request_id, account, signal, people),
            Event::ReadReceiptsSet {
                request_id,
                account,
                chat,
                on,
            } => self.receipts_set(request_id, account, chat, on),
            Event::Scheduled {
                request_id,
                account,
                scheduled,
            } => {
                self.pending.remove(&request_id);
                self.schedule_upserted(account, scheduled, false);
            }
            Event::ScheduledSends {
                request_id,
                account,
                scheduled,
            } => {
                self.pending.remove(&request_id);
                self.scheduled_listed(account, scheduled);
            }
            Event::ScheduleCancelled {
                request_id,
                account,
                id,
            } => {
                self.pending.remove(&request_id);
                self.scheduled_gone(&account, &id);
            }
            // The message itself came as message_added.
            Event::ScheduledSent { account, id, .. } => self.scheduled_gone(&account, &id),
            Event::ScheduledUpdated { account, scheduled } => {
                self.schedule_upserted(account, scheduled, true);
            }
            Event::UploadProgress {
                account,
                message,
                sent_bytes,
                total_bytes,
                ..
            } => self.upload_progressed(&account, &message, sent_bytes, total_bytes),
            // A buffered bar is the UI's follow-up to #238.
            Event::VideoProgress {
                url,
                have_bytes,
                size_bytes,
            } => self.video_progressed(&url, have_bytes, size_bytes),
            Event::TypingSent { request_id, .. } => {
                self.pending.remove(&request_id);
            }
            // The window doesn't ask to reconnect yet; the states follow as pushes.
            Event::ReconnectStarted { request_id } => {
                self.pending.remove(&request_id);
            }
            // The new-chat dialog (hub/new_chat.rs).
            Event::Contacts {
                request_id,
                account,
                contacts,
            } => {
                if matches!(self.pending.remove(&request_id), Some(Pending::Contacts)) {
                    self.contacts_listed(request_id, &account, contacts);
                }
            }
            Event::DirectChatOpened {
                request_id,
                account,
                chat,
            } => {
                if matches!(self.pending.remove(&request_id), Some(Pending::OpenDirect)) {
                    self.direct_chat_opened(&account, chat);
                }
            }
            // Settings' real-account switch.
            Event::ProductionLinkSet { request_id, on } => {
                if matches!(
                    self.pending.remove(&request_id),
                    Some(Pending::ProductionLink)
                ) {
                    self.production_link = on;
                    self.server_changed();
                }
            }
            // The Telegram import screen (#87).
            Event::TelegramStaged {
                request_id,
                account,
                batch,
                chats,
                skipped_messages,
                skipped_chats,
            } => {
                self.pending.remove(&request_id);
                self.telegram_staged(
                    request_id,
                    account,
                    batch,
                    chats,
                    (skipped_messages, skipped_chats),
                );
            }
            Event::TelegramMatchSet {
                request_id,
                account,
                batch,
                chat,
            } => {
                self.pending.remove(&request_id);
                self.telegram_match_set(&account, &batch, chat);
            }
            Event::TelegramImportDiscarded { request_id, .. } => {
                self.pending.remove(&request_id);
            }
            Event::TelegramImportCancelled { request_id } => {
                self.pending.remove(&request_id);
            }
            Event::TelegramImportMatchSet {
                request_id,
                account,
                moved_to,
                messages,
                not_moved,
                ..
            } => {
                self.pending.remove(&request_id);
                self.telegram_import_rematched(&account, moved_to.as_ref(), messages, not_moved);
            }
            Event::TelegramCommitting {
                account,
                batch,
                done_messages,
                total_messages,
            } => self.telegram_committing(&account, &batch, done_messages, total_messages),
            Event::TelegramImported {
                request_id,
                account,
                chats,
                messages,
                media,
                skipped_media,
                too_large_media,
                ..
            } => {
                self.pending.remove(&request_id);
                let left_out = super::telegram::LeftOut {
                    all: skipped_media,
                    too_large: too_large_media,
                };
                self.telegram_imported(&account, chats, messages, media, left_out);
            }
            Event::TelegramImports {
                request_id,
                account,
                imports,
            } => {
                self.pending.remove(&request_id);
                self.telegram_imports_listed(&account, &imports);
            }
            Event::TelegramImportRemoved {
                request_id,
                account,
                messages,
                ..
            } => {
                self.pending.remove(&request_id);
                self.telegram_import_removed(&account, messages);
            }
            Event::TelegramStaging {
                account,
                done_bytes,
                total_bytes,
            } => self.telegram_reading(&account, done_bytes, total_bytes),
            Event::SearchResults {
                request_id,
                messages,
                next,
                ..
            } => {
                if matches!(self.pending.get(&request_id), Some(Pending::Find)) {
                    self.find_results(request_id, messages, next);
                } else {
                    self.search_results(request_id, messages, next);
                }
            }
            Event::Typing {
                account,
                chat,
                person,
                name,
                typing,
            } => self.someone_typing(account, chat, person, name, typing),
            // The new unread count arrives as chat_updated: the badge changes only then.
            Event::MarkedRead { request_id, .. } => {
                if let Some(Pending::MarkRead { .. }) = self.pending.get(&request_id) {
                    self.pending.remove(&request_id);
                }
            }
            Event::StartupState {
                request_id,
                state,
                elapsed_ms,
                failure,
                ..
            } => {
                // "Passphrase needed" shows the lock screen, not a startup failure.
                let failure = self.startup_lock(state, request_id, failure);
                if state == StartupState::Ready {
                    self.notifications.queue_drained();
                }
                update!(
                    self.startup_state = state.as_str().to_owned(),
                    startup_state_changed
                );
                let failure = failure.map(|f| match f.account {
                    Some(account) => format!("Account {account}: {}", f.reason),
                    None => f.reason,
                });
                let waiting = failure.is_some();
                if self
                    .startup
                    .enter(state, elapsed_ms, failure, Instant::now())
                {
                    self.sync_startup();
                }
                // The other Lunfa quit: what the core refused meanwhile is asked again.
                if !waiting && self.refused_while_waiting {
                    self.refused_while_waiting = false;
                    self.refresh();
                }
            }
            Event::Accounts { accounts, .. } => {
                let text = match accounts.len() {
                    0 => String::from("none linked"),
                    n => n.to_string(),
                };
                update!(self.accounts = text, accounts_changed);
                self.account_names = accounts
                    .iter()
                    .filter_map(|a| Some((a.id.clone(), a.name.clone()?)))
                    .filter(|(_, name)| !name.trim().is_empty())
                    .collect();
                self.account_problems = accounts
                    .iter()
                    .filter_map(|a| Some((a.id.clone(), a.problem.clone()?)))
                    .collect();
                self.accounts_listed(accounts.into_iter().map(|a| a.id).collect());
            }
            Event::Chats {
                request_id,
                account,
                chats,
            } => {
                let asked = matches!(self.pending.remove(&request_id), Some(Pending::ListChats));
                if !asked {
                    return;
                }
                // Asked once the chats are known, so a missed one can name its chat.
                self.list_scheduled(account.clone());
                self.load_chat_state(&account, &chats);
                if self.account.as_ref() != Some(&account) {
                    if let Some(list) = self.others.get_mut(&account) {
                        // Not shown: only its counts matter.
                        let _ = list.replace(&*self.clock, chats);
                        let wanted = self
                            .open_on_start
                            .as_ref()
                            .is_some_and(|c| list.get(c).is_some());
                        self.sync_chat_count();
                        if wanted {
                            // `--open-chat` names a chat of this account: show it. The
                            // chat opens when this account's list arrives again.
                            self.use_account(Some(account));
                        }
                    }
                    return;
                }
                let ops = self.chats.replace(&*self.clock, chats);
                self.sink.chats(ops);
                self.sync_chat_count();
                self.sync_header();
                if let Some(chat) = self.open_on_start.clone() {
                    if self.chats.get(&chat).is_some() {
                        self.open_on_start = None;
                        self.open_chat(chat.as_str().to_owned());
                    } else if self.account_ids.len() < 2 {
                        // With more accounts, another one may have it.
                        self.open_on_start = None;
                        tracing::warn!("--open-chat: no such chat");
                    }
                }
            }
            Event::Messages {
                request_id,
                messages,
                has_more,
                has_newer,
                ..
            } => match self.pending.remove(&request_id) {
                Some(Pending::LoadLatest(chat)) if self.timeline.chat() == Some(&chat) => {
                    let ops = self.timeline.show_latest(&*self.clock, messages, has_more);
                    self.sink.messages(ops);
                    self.sync_window();
                    // Back to where the person left this chat, if it's in the page. Not
                    // marked read here: QML reports what's on screen once it has scrolled.
                    let place = self.restore_scroll.take().and_then(|(id, offset)| {
                        let row = self.timeline.position(&id)?;
                        Some((i32::try_from(row).ok()?, offset))
                    });
                    // Otherwise at the "unread messages" line, if there is one: marked read
                    // once the person scrolls down to the newest.
                    let unread = self
                        .timeline
                        .unread_row()
                        .and_then(|row| i32::try_from(row).ok());
                    // Opened from a search hit (#42): at that message, wherever it is.
                    let at = self.open_at.take().filter(|(c, _)| c == &chat);
                    match (at, place, unread) {
                        // At a hit the chat is seen: marked read, as when opened.
                        (Some((_, at)), _, _) => {
                            self.jump_to_message(at.as_str().to_owned());
                            self.maybe_mark_read();
                        }
                        (None, Some((row, offset)), _) => self.scroll_restore(row, offset),
                        (None, None, Some(row)) => self.scroll_to_unread(row),
                        (None, None, None) => self.maybe_mark_read(),
                    }
                }
                Some(Pending::LoadOlder(chat)) => {
                    update!(self.loading_older = false, loading_older_changed);
                    if self.timeline.chat() == Some(&chat) {
                        let ops = self.timeline.add_older(&*self.clock, messages, has_more);
                        self.sink.messages(ops);
                        self.sync_window();
                    }
                }
                Some(Pending::LoadNewer(chat)) => {
                    self.loading_newer = false;
                    if self.timeline.chat() == Some(&chat) {
                        let ops = self.timeline.add_newer(&*self.clock, messages, has_newer);
                        self.sink.messages(ops);
                        self.sync_window();
                        self.maybe_mark_read();
                    }
                }
                Some(Pending::LoadAround { chat, target })
                    if self.timeline.chat() == Some(&chat) =>
                {
                    self.loading_newer = false;
                    let ops =
                        self.timeline
                            .show_around(&*self.clock, messages, has_more, has_newer);
                    self.sink.messages(ops);
                    self.sync_window();
                    match self.timeline.position(&target) {
                        Some(row) => self.message_jump(i32::try_from(row).unwrap_or(i32::MAX)),
                        None => self.report_error(
                            Some(request_id),
                            String::from("That message is no longer in this chat."),
                        ),
                    }
                }
                // An answer for a chat that is no longer open.
                _ => {}
            },
            Event::MessageSent {
                request_id,
                account,
                message,
            } => match self.pending.remove(&request_id) {
                Some(Pending::Send { local, .. }) if self.account.as_ref() == Some(&account) => {
                    let ops = self.timeline.replace(&*self.clock, &local, message);
                    self.sink.messages(ops);
                }
                Some(Pending::SendFiles | Pending::SendVoice { .. })
                    if self.account.as_ref() == Some(&account) =>
                {
                    let ops = self.timeline.add_newest(&*self.clock, message);
                    self.sink.messages(ops);
                }
                // The message itself is pushed as MessageAdded.
                Some(Pending::SendScheduledNow(id)) => self.scheduled_gone(&account, &id),
                _ => {}
            },
            Event::MessageAdded { account, message } => {
                if self.account.as_ref() != Some(&account) {
                    // Another account: a notification, if it's someone else's message.
                    if self.others.contains_key(&account) {
                        self.maybe_notify(&account, &message);
                    }
                } else {
                    let incoming = !message.from_me && self.timeline.chat() == Some(&message.chat);
                    self.maybe_notify(&account, &message);
                    let ops = self.timeline.add_newest(&*self.clock, message);
                    self.sink.messages(ops);
                    if incoming {
                        self.unseen = true;
                        self.maybe_mark_read();
                    }
                }
            }
            // The UI doesn't send edits yet (#41); the pushed MessageUpdated redraws it.
            Event::GroupMembers {
                request_id,
                chat,
                members,
                ..
            } => {
                self.pending.remove(&request_id);
                super::mentions::members_listed(self, chat, members);
            }
            Event::MessageEdited {
                request_id,
                account,
                message,
            }
            | Event::SendRetried {
                request_id,
                account,
                message,
            } => {
                self.pending.remove(&request_id);
                if self.account.as_ref() == Some(&account) {
                    let ops = self.timeline.update(&*self.clock, message);
                    self.sink.messages(ops);
                }
            }
            // Our reaction: the pushed MessageUpdated draws it too, from any device.
            Event::Reacted {
                request_id,
                account,
                message,
            } => {
                self.pending.remove(&request_id);
                if self.account.as_ref() == Some(&account) {
                    let ops = self.timeline.update(&*self.clock, message);
                    self.sink.messages(ops);
                }
            }
            // Drawn from the push that follows: MessageUpdated (deleted for everyone) or
            // MessageRemoved (only for us).
            Event::MessageDeleted { request_id, .. } => {
                self.pending.remove(&request_id);
            }
            Event::MessageRemoved {
                account,
                chat,
                message,
            } => {
                self.upload_ended(&account, &message);
                if self.account.as_ref() == Some(&account) && self.timeline.chat() == Some(&chat) {
                    if self.editing.as_ref() == Some(&message) {
                        self.cancel_edit();
                    }
                    if self.replying.as_ref() == Some(&message) {
                        self.cancel_reply();
                    }
                    let ops = self.timeline.remove(&*self.clock, &message);
                    self.sink.messages(ops);
                }
            }
            Event::MessageUpdated { account, message } => {
                if message.status != Some(lunfa_core::MessageStatus::Sending) {
                    self.upload_ended(&account, &message.id);
                }
                // A reaction to one of ours, in any account.
                if self.account.as_ref() == Some(&account) || self.others.contains_key(&account) {
                    self.maybe_notify_reactions(&account, &message);
                }
                if self.account.as_ref() == Some(&account) {
                    // Our text whose send failed, now kept by the core: it takes its
                    // echo's place (hub/resend.rs).
                    let message = match self.adopt_failed(message) {
                        Some(message) => message,
                        None => return,
                    };
                    let ops = self.timeline.update(&*self.clock, message.clone());
                    self.sink.messages(ops);
                    self.attachments_send_changed(&message);
                }
            }
            Event::ChatUpdated { account, chat } => {
                if self.account.as_ref() != Some(&account) {
                    if self.others.contains_key(&account) {
                        if let Some(op) =
                            self.notifications
                                .unread_changed(&account, &chat.id, chat.unread_count)
                        {
                            self.notifier.apply(vec![op]);
                        }
                        if let Some(list) = self.others.get_mut(&account) {
                            let _ = list.upsert(&*self.clock, chat);
                        }
                        self.sync_chat_count();
                    }
                } else {
                    let open = self.timeline.chat() == Some(&chat.id);
                    if let Some(op) =
                        self.notifications
                            .unread_changed(&account, &chat.id, chat.unread_count)
                    {
                        self.notifier.apply(vec![op]);
                    }
                    let ops = self.chats.upsert(&*self.clock, chat);
                    self.sink.chats(ops);
                    self.sync_chat_count();
                    self.sync_header();
                    if open {
                        self.maybe_mark_read();
                    }
                }
            }
            Event::Error {
                request_id,
                code,
                message,
            } => {
                // Pushed with no request id while starting: an account that didn't open.
                if request_id.is_none() && self.startup.in_progress() {
                    tracing::warn!("startup failed for an account");
                    self.startup.fail(message);
                    self.sync_startup();
                    return;
                }
                // Another Lunfa has this data: the startup screen says so, and what was
                // refused is asked again once this one goes on.
                if code == ErrorCode::AlreadyRunning {
                    if let Some(id) = request_id {
                        self.pending.remove(&id);
                    }
                    self.refused_while_waiting = true;
                    return;
                }
                if code == ErrorCode::UntrustedIdentity
                    && let Some(id) = request_id
                    && let Some(pending) = self.pending.remove(&id)
                {
                    match self.send_held(id, pending, &message) {
                        Ok(()) => return,
                        Err(pending) => {
                            safety::answered(self, id);
                            self.pending.insert(id, pending);
                        }
                    }
                }
                let message = match request_id.and_then(|id| self.pending.remove(&id)) {
                    Some(Pending::LoadOlder(_)) => {
                        update!(self.loading_older = false, loading_older_changed);
                        message
                    }
                    Some(Pending::LoadNewer(_)) => {
                        self.loading_newer = false;
                        message
                    }
                    Some(Pending::LoadAround { .. }) if code == ErrorCode::NotFound => {
                        String::from("That message is no longer in this chat.")
                    }
                    Some(Pending::ChatAction(action)) => action.failed(&message),
                    // A backend with no schedules: nothing to show, nothing to say.
                    Some(Pending::Schedule) if code == ErrorCode::Unsupported => return,
                    Some(Pending::Schedule) => format!("Scheduling: {message}"),
                    // The core keeps it, failed, and pushes that: told there.
                    Some(Pending::SendScheduledNow(_)) => return,
                    // Typing is a courtesy: never an error bar for it.
                    Some(Pending::Typing) => {
                        tracing::debug!(?code, "set_typing failed");
                        return;
                    }
                    Some(Pending::Edit) if code == ErrorCode::NotAllowed => {
                        format!("Couldn't edit the message: {message}")
                    }
                    Some(Pending::SendFiles) => send_failure_text(code, message),
                    Some(Pending::SendVoice {
                        account,
                        chat,
                        path,
                        duration_ms,
                    }) => {
                        let kept = recording::Kept {
                            account,
                            chat,
                            path,
                            duration_ms,
                        };
                        self.voice_send_failed(code, kept);
                        let again = if self.voice_kept_ms > 0 {
                            " Send it again when you're ready."
                        } else {
                            ""
                        };
                        format!(
                            "The voice message wasn't sent. {}{again}",
                            send_failure_text(code, message)
                        )
                    }
                    Some(Pending::VoiceNotePath) => {
                        if let Some(id) = request_id {
                            self.voice_note_path_failed(id);
                        }
                        if code == ErrorCode::NotAllowed {
                            return;
                        }
                        format!("Couldn't start recording: {message}")
                    }
                    Some(Pending::DiscardVoiceNote) => {
                        tracing::warn!(?code, "a recording couldn't be thrown away");
                        return;
                    }
                    Some(Pending::React) => format!("Couldn't react: {message}"),
                    Some(Pending::Forward) => {
                        self.forward_failed(request_id, code, message);
                        return;
                    }
                    Some(Pending::SafetyNumber) => {
                        self.safety_number_failed(code, &message);
                        return;
                    }
                    Some(Pending::HeldPeople) => {
                        self.held_people_failed();
                        format!("Couldn't find whose safety number changed: {message}")
                    }
                    Some(Pending::AcceptSafetyNumber) => {
                        self.safety_accept_failed();
                        format!("Couldn't accept the new safety number: {message}")
                    }
                    Some(Pending::ChatState {
                        account,
                        chat,
                        draft,
                    }) => {
                        self.chat_state_failed(code, account, chat, draft);
                        return;
                    }
                    Some(Pending::Retry) => format!("Couldn't send it again: {message}"),
                    Some(Pending::Delete { for_everyone: true })
                        if code == ErrorCode::NotAllowed =>
                    {
                        String::from(
                            "Couldn't delete it for everyone: Signal only allows that for a day after sending.",
                        )
                    }
                    Some(Pending::Delete { .. }) => {
                        format!("Couldn't delete the message: {message}")
                    }
                    Some(Pending::Send { local, stored }) => {
                        match stored {
                            // Paired already (a held send that didn't wait).
                            Some(id) => {
                                let ops = self.timeline.fail(&*self.clock, &id);
                                self.sink.messages(ops);
                            }
                            None => self.send_failed(&local),
                        }
                        send_failure_text(code, message)
                    }
                    Some(Pending::Resend(id)) => {
                        let ops = self.timeline.fail(&*self.clock, &id);
                        self.sink.messages(ops);
                        send_failure_text(code, message)
                    }
                    // A backend with no connection to report (a test one): startup's
                    // steps go on telling.
                    Some(Pending::ConnectionState) if code == ErrorCode::Unsupported => return,
                    Some(Pending::MarkRead { chat, up_to }) => {
                        if self.mark_read_failed(code, chat, &up_to) {
                            return;
                        }
                        message
                    }
                    Some(Pending::ChatTimer) => timer::timer_failure_text(code, &message),
                    Some(Pending::ViewOnce) => view_once::failure_text(code, &message),
                    Some(Pending::Save { name, .. }) => match code {
                        ErrorCode::TooLarge => format!(
                            "Can't save {name} yet: Lunfa saves files of up to 16 MB for now."
                        ),
                        _ => format!("Couldn't save {name}: {message}"),
                    },
                    Some(Pending::Voice(key)) => {
                        self.voice_failed(&key, code);
                        return;
                    }
                    // The video viewer says so.
                    Some(Pending::OpenVideo) => {
                        if let Some(request_id) = request_id {
                            self.video_failed(request_id, code);
                        }
                        return;
                    }
                    // The GIF keeps its still placeholder; the viewer says why.
                    Some(Pending::OpenGif) => {
                        if let Some(request_id) = request_id {
                            self.gif_failed(request_id);
                        }
                        return;
                    }
                    // Already gone, or the core forgot it on its own (lock, stop).
                    Some(Pending::CloseVideo) => return,
                    // The lock screen or the settings dialog says so, where it happened.
                    Some(Pending::Unlock) => {
                        self.lock_failed(false, code, &message);
                        return;
                    }
                    Some(Pending::LockSetting(enabling)) => {
                        if code == ErrorCode::OldKeyCopies && enabling {
                            self.old_key_copies_found();
                        } else {
                            self.lock_failed(true, code, &message);
                        }
                        return;
                    }
                    // The list says "no messages found"; a bad query isn't worth a bar.
                    Some(Pending::Search) => {
                        tracing::debug!(?code, "search failed");
                        self.search_failed(request_id);
                        return;
                    }
                    Some(Pending::Contacts | Pending::OpenDirect) => {
                        self.new_chat_failed(code, &message);
                        return;
                    }
                    Some(Pending::ProductionLink) => {
                        // The switch goes back to what it was.
                        self.server_changed();
                        format!("Couldn't change real-account linking: {message}")
                    }
                    Some(Pending::Find) => {
                        tracing::debug!(?code, "find failed");
                        self.find_failed(request_id);
                        return;
                    }
                    // The link dialog says so, with Try again.
                    Some(Pending::Link) => {
                        self.link_failed(code, &message);
                        return;
                    }
                    // The person cancelled it: the dialog is already closed.
                    Some(Pending::LinkCancelling | Pending::CancelLink) => {
                        tracing::debug!(?code, "cancelled link answered");
                        return;
                    }
                    Some(Pending::SetReceipts) => super::receipts::failure_text(code, &message),
                    // No list from this backend: the switch and note stay hidden.
                    Some(Pending::GetReceipts) => {
                        tracing::debug!(?code, "get_read_receipts failed");
                        return;
                    }
                    Some(Pending::LockNow) => {
                        self.lock_now_failed();
                        message
                    }
                    // The backup screen says why, beside the key.
                    Some(Pending::BackupInspect) => {
                        self.backup_inspect_failed(request_id, code, &message);
                        return;
                    }
                    Some(Pending::BackupImport) => {
                        self.backup_failed(code, &message);
                        return;
                    }
                    Some(Pending::BackupMake) => {
                        self.backup_make_failed(code, &message);
                        return;
                    }
                    Some(
                        pending @ (Pending::TelegramStage
                        | Pending::TelegramGet
                        | Pending::TelegramMatch
                        | Pending::TelegramDiscard
                        | Pending::TelegramCommit
                        | Pending::TelegramCancel
                        | Pending::TelegramList
                        | Pending::TelegramRemove
                        | Pending::TelegramRematch),
                    ) => {
                        self.telegram_failed(&pending, code, &message);
                        return;
                    }
                    // The tile or the viewer says so, where it happened: no error bar.
                    Some(Pending::Attachment { key, variant }) => {
                        tracing::debug!(?code, ?variant, "an attachment could not be loaded");
                        self.attachment_failed(
                            key,
                            variant,
                            attachments::attachment_problem_text(code),
                        );
                        return;
                    }
                    _ => message,
                };
                self.report_error(request_id, message);
            }
        }
    }
}
