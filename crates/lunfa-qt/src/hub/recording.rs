//! Recording a voice note from the composer. The core names a fresh file in its own
//! owner-only folder (`voice_note_path`), QML's recorder writes it (VoiceRecorder.qml), and
//! `send_files` with `voice` sends it; the core deletes it once sent. Thrown away, or when
//! the send fails, `discard_voice_note` deletes it. Leaving the chat, switching account or
//! locking the window throws a recording away.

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
}

/// The mic was clicked: ask the core for a file to record into.
pub(super) fn start(hub: &mut UiHub, extension: String) {
    if hub.recording.target.is_some() {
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
    };
    hub.submit(Command::VoiceNotePath {
        request_id,
        account,
        extension,
    });
}

/// The recorder finished the file: send it to the chat it was recorded for.
pub(super) fn send(hub: &mut UiHub, duration_ms: i32) {
    let Recording {
        target: Some((account, chat)),
        path: Some(path),
        ..
    } = std::mem::take(&mut hub.recording)
    else {
        cancel(hub);
        return;
    };
    hub.sync_recording();
    if !hub.timeline.at_latest() {
        hub.load_latest_of(chat.clone());
    }
    let request_id = hub.request_id();
    hub.pending
        .insert(request_id, Pending::SendVoice { path: path.clone() });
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
    if recording.target.is_none() {
        return;
    }
    // A path still on its way is discarded when it lands ([`UiHub::voice_note_path`]).
    if let Some(path) = recording.path {
        discard(hub, path);
    }
    hub.sync_recording();
}

/// The recorder stopped with an error: say so, and throw the file away.
pub(super) fn failed(hub: &mut UiHub, message: &str) {
    tracing::info!("voice recording failed");
    cancel(hub);
    hub.report_error(None, format!("Couldn't record: {message}"));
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

    /// The voice note didn't go: the recording is thrown away (there's no retry for it).
    pub(super) fn voice_send_failed(&mut self, path: String) {
        discard(self, path);
    }

    /// Copies the recording into the property QML reads.
    pub(super) fn sync_recording(&mut self) {
        let path = self.recording.path.clone().unwrap_or_default();
        if self.voice_path != path {
            self.voice_path = path;
            self.recording_changed();
        }
    }
}
