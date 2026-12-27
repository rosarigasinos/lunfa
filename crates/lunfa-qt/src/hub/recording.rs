//! Recording a voice note from the composer. The core names a fresh file in its own
//! owner-only folder (`voice_note_path`), QML's recorder writes it (VoiceRecorder.qml), and
//! `send_files` with `voice` sends it; the core deletes it once sent. Thrown away, or when
//! the send fails, `discard_voice_note` deletes it. Leaving the chat, switching account or
//! locking the window throws a recording away. A send refused for good (not allowed, too
//! big) deletes it too; one that failed for now (busy, offline) keeps it, and Send tries
//! again.

use super::*;

/// The recording under way, if any.
#[derive(Debug, Default)]
pub(super) struct Recording {
    /// Whose chat it is for.
    pub(super) target: Option<(AccountId, ChatId)>,
    /// The `voice_note_path` request still waiting for its answer.
    pub(super) asking: Option<RequestId>,
    /// The file the recorder writes.
    pub(super) path: Option<String>,
    /// A recording whose send failed for now: Send tries it again.
    pub(super) kept: Option<Kept>,
}

/// A recorded voice note that wasn't sent yet.
#[derive(Debug)]
pub(super) struct Kept {
    pub(super) account: AccountId,
    pub(super) chat: ChatId,
    pub(super) path: String,
    pub(super) duration_ms: i32,
}

/// `file:///…` for the recorder's `outputLocation`, percent-encoded so a data folder with
/// a space, `#`, `%` or `?` in it stays one path, on Unix and Windows (`C:\…`).
pub(super) fn file_url(path: &str) -> String {
    let path = path.replace('\\', "/");
    let mut url = String::from("file:///");
    for byte in path.trim_start_matches('/').bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/:".contains(&byte) {
            url.push(char::from(byte));
        } else {
            url.push_str(&format!("%{byte:02X}"));
        }
    }
    url
}

/// The mic was clicked: ask the core for a file to record into.
pub(super) fn start(hub: &mut UiHub, extension: String) {
    if hub.recording.target.is_some() || hub.recording.kept.is_some() {
        return;
    }
    let (Some(account), Some(chat)) = (hub.account.clone(), hub.timeline.chat().cloned()) else {
        return;
    };
    let request_id = hub.request_id();
    hub.pending.insert(request_id, Pending::VoiceNotePath);
    hub.recording = Recording {
        target: Some((account.clone(), chat)),
        asking: Some(request_id),
        path: None,
        kept: None,
    };
    hub.submit(Command::VoiceNotePath {
        request_id,
        account,
        extension,
    });
}

/// The recorder finished the file: send it to the chat it was recorded for.
pub(super) fn send(hub: &mut UiHub, duration_ms: i32) {
    let (account, chat, path, duration_ms) = match std::mem::take(&mut hub.recording) {
        Recording {
            kept: Some(kept), ..
        } => (kept.account, kept.chat, kept.path, kept.duration_ms),
        Recording {
            target: Some((account, chat)),
            path: Some(path),
            ..
        } => (account, chat, path, duration_ms),
        other => {
            hub.recording = other;
            cancel(hub);
            return;
        }
    };
    hub.sync_recording();
    if !hub.timeline.at_latest() {
        hub.load_latest_of(chat.clone());
    }
    let request_id = hub.request_id();
    hub.pending.insert(
        request_id,
        Pending::SendVoice {
            account: account.clone(),
            chat: chat.clone(),
            path: path.clone(),
            duration_ms,
        },
    );
    hub.submit(Command::SendFiles {
        request_id,
        account,
        chat,
        files: vec![path],
        text: String::new(),
        quote: None,
        view_once: false,
        voice: true,
        duration_ms: u64::try_from(duration_ms).ok().filter(|ms| *ms > 0),
    });
}

/// Thrown away (the bin, Esc, or the person moved on): the file goes.
pub(super) fn cancel(hub: &mut UiHub) {
    let recording = std::mem::take(&mut hub.recording);
    if recording.target.is_none() && recording.kept.is_none() {
        return;
    }
    // A path still on its way is discarded when it lands ([`UiHub::voice_note_path`]).
    if let Some(path) = recording.path {
        discard(hub, path);
    }
    if let Some(kept) = recording.kept {
        discard(hub, kept.path);
    }
    hub.sync_recording();
}

/// The recorder stopped with an error: say so, and throw the file away.
pub(super) fn failed(hub: &mut UiHub, message: &str) {
    tracing::info!("voice recording failed");
    cancel(hub);
    hub.report_error(None, format!("Couldn't record: {message}"));
}

/// Whether a failed send would fail the same way again, so the recording can go.
fn lasting(code: ErrorCode) -> bool {
    matches!(
        code,
        ErrorCode::NotAllowed
            | ErrorCode::InvalidCommand
            | ErrorCode::TooLarge
            | ErrorCode::NotFound
            | ErrorCode::Unsupported
    )
}

fn discard(hub: &mut UiHub, path: String) {
    let request_id = hub.request_id();
    hub.pending.insert(request_id, Pending::DiscardVoiceNote);
    hub.submit(Command::DiscardVoiceNote { request_id, path });
}

impl UiHub {
    /// The core named the file: the recorder starts, unless the recording was thrown
    /// away meanwhile, and then the file goes at once.
    pub(super) fn voice_note_path(&mut self, request_id: RequestId, path: String) {
        if self.recording.asking == Some(request_id) {
            self.recording.asking = None;
            self.recording.path = Some(path);
            self.sync_recording();
        } else {
            discard(self, path);
        }
    }

    /// `voice_note_path` was refused (locked, say): no recording.
    pub(super) fn voice_note_path_failed(&mut self, request_id: RequestId) {
        if self.recording.asking == Some(request_id) {
            self.recording = Recording::default();
            self.sync_recording();
        }
    }

    /// The voice note didn't go. Refused for good, the file goes. Failed for now, it
    /// waits in the composer for Send to try again, if that chat is still open and
    /// nothing else is being recorded; otherwise it goes too.
    pub(super) fn voice_send_failed(&mut self, code: ErrorCode, kept: Kept) {
        let still_here = self.account.as_ref() == Some(&kept.account)
            && self.timeline.chat() == Some(&kept.chat);
        let idle = self.recording.target.is_none() && self.recording.kept.is_none();
        if lasting(code) || !still_here || !idle {
            discard(self, kept.path);
            return;
        }
        self.recording.kept = Some(kept);
        self.sync_recording();
    }

    /// Copies the recording into the properties QML reads.
    pub(super) fn sync_recording(&mut self) {
        let url = self
            .recording
            .path
            .as_deref()
            .map(file_url)
            .unwrap_or_default();
        let kept_ms = self
            .recording
            .kept
            .as_ref()
            .map_or(0, |k| k.duration_ms.max(1));
        if self.voice_url != url || self.voice_kept_ms != kept_ms {
            self.voice_url = url;
            self.voice_kept_ms = kept_ms;
            self.recording_changed();
        }
    }
}
