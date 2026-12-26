//! Videos inside Lunfa (#237): the player is Qt Multimedia's `MediaPlayer` (QML), which
//! only takes a URL. The core serves the decrypted video from memory on loopback
//! (`OpenVideo` answers `VideoReady` with the URL), so nothing decrypted touches the disk.
//! The viewer opens at once with a spinner; closing it sends `CloseVideo`. A video still
//! downloading plays as it arrives (#238): `VideoProgress` moves the seek bar's lighter
//! fill, the share that has arrived.

use super::*;

/// The video the viewer shows, if any.
#[derive(Debug, Default)]
pub(crate) struct Video {
    /// The `OpenVideo` in flight: its answer is the one to show.
    waiting: Option<RequestId>,
    /// The URL being played, to close when the viewer closes.
    url: Option<String>,
}

/// Opens attachment `attachment` of message `message` (in the open chat) in the viewer.
pub(super) fn open_video(hub: &mut UiHub, message: String, attachment: String) {
    let (Some(account), Some(chat)) = (hub.account.clone(), hub.timeline.chat().cloned()) else {
        return;
    };
    let (Ok(message), Ok(attachment)) = (
        MessageId::try_from(message),
        AttachmentId::try_from(attachment),
    ) else {
        return;
    };
    close_video(hub);
    let request_id = hub.request_id();
    hub.pending.insert(request_id, Pending::OpenVideo);
    hub.video.waiting = Some(request_id);
    hub.video_open = true;
    hub.video_source = String::new();
    hub.video_problem = String::new();
    hub.video_arrived = 1.0;
    hub.video_changed();
    hub.submit(Command::OpenVideo {
        request_id,
        account,
        chat,
        message,
        attachment,
    });
}

/// Closes the viewer, and tells the core to stop serving its video.
pub(super) fn close_video(hub: &mut UiHub) {
    hub.video.waiting = None;
    if let Some(url) = hub.video.url.take() {
        hub.send_close_video(url);
    }
    if hub.video_open || !hub.video_source.is_empty() || !hub.video_problem.is_empty() {
        hub.video_open = false;
        hub.video_source = String::new();
        hub.video_problem = String::new();
        hub.video_changed();
    }
}

impl UiHub {
    fn send_close_video(&mut self, url: String) {
        let request_id = self.request_id();
        self.pending.insert(request_id, Pending::CloseVideo);
        self.submit(Command::CloseVideo { request_id, url });
    }

    /// `OpenVideo` answered: play it, unless the viewer closed or moved on meanwhile.
    pub(super) fn video_ready(&mut self, request_id: RequestId, url: String, streaming: bool) {
        if self.video.waiting != Some(request_id) {
            self.send_close_video(url);
            return;
        }
        self.video.waiting = None;
        self.video.url = Some(url.clone());
        self.video_source = url;
        self.video_problem = String::new();
        self.video_arrived = if streaming { 0.0 } else { 1.0 };
        self.video_changed();
    }

    /// A streamed video's download moved on: only the shown one counts, and the fill
    /// never goes back.
    pub(super) fn video_progressed(&mut self, url: &str, have_bytes: u64, size_bytes: u64) {
        if self.video.url.as_deref() != Some(url) || size_bytes == 0 {
            return;
        }
        // In thousandths: exact integers, then one lossless step to f64.
        let permille = u128::from(have_bytes.min(size_bytes)) * 1000 / u128::from(size_bytes);
        let share = f64::from(u32::try_from(permille).unwrap_or(1000)) / 1000.0;
        if share > self.video_arrived {
            self.video_arrived = share;
            self.video_changed();
        }
    }

    /// `OpenVideo` failed: the viewer says why, in plain words.
    pub(super) fn video_failed(&mut self, request_id: RequestId, code: ErrorCode) {
        if self.video.waiting != Some(request_id) {
            return;
        }
        self.video.waiting = None;
        self.video_problem = video_problem_text(code).to_owned();
        self.video_changed();
    }
}

/// What the viewer says when the core can't open a video.
fn video_problem_text(code: ErrorCode) -> &'static str {
    match code {
        ErrorCode::TooLarge => "This video is too large to play in Lunfa (over 128 MB).",
        ErrorCode::Busy => "Close another video first: Lunfa plays a few at a time.",
        ErrorCode::NotAllowed => "Unlock Lunfa to play videos.",
        ErrorCode::Unsupported => "This file isn't a video Lunfa can play.",
        ErrorCode::NotFound => "This video isn't on this device any more.",
        _ => "Lunfa couldn't get this video. Check the connection and try again.",
    }
}
