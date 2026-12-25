//! Videos inside Lunfa (#237): the player is Qt Multimedia's `MediaPlayer` (QML), which
//! only takes a URL, so the decrypted bytes are served from memory on loopback
//! (`lunfa_core::media_server`). Nothing decrypted is written to disk.
//!
//! Step 1 plays the demo's built-in clip, so CI proves Qt Multimedia and its FFmpeg
//! backend play H.264 and AAC on all three OSes. Real attachments come next: they need
//! core to load a video past the 16 MiB attachment cap.

use std::sync::Arc;

use lunfa_core::media_server::MediaServer;

use super::*;

/// The demo's clip: 3 s of a test pattern and a 440 Hz tone, H.264 (baseline) and AAC in
/// MP4, made with `ffmpeg -f lavfi -i testsrc2=size=320x240:rate=25 -f lavfi -i
/// sine=frequency=440 -t 3 -c:v libx264 -profile:v baseline -crf 35 -c:a aac -b:a 32k
/// -movflags +faststart`. What phones send, in small.
const DEMO_CLIP: &[u8] = include_bytes!("../../tests/data/demo-clip.mp4");

/// The open video, if any, and the server that hands it to the player.
#[derive(Debug, Default)]
pub(crate) struct Video {
    /// Started the first time a video opens; kept while the app runs.
    server: Option<MediaServer>,
    /// The URL being played, to forget when the viewer closes.
    url: Option<String>,
}

/// Opens the demo's clip in the video viewer. Only with the demo backend.
pub(super) fn open_demo_video(hub: &mut UiHub) {
    if !hub.backend.starts_with("demo") {
        tracing::warn!("the demo clip is only for the demo backend");
        return;
    }
    hub.show_video(Arc::from(DEMO_CLIP), "video/mp4");
}

/// Closes the viewer and stops serving its video.
pub(super) fn close_video(hub: &mut UiHub) {
    if let (Some(server), Some(url)) = (&hub.video.server, hub.video.url.take()) {
        server.forget(&url);
    }
    hub.video_open = false;
    hub.video_source = String::new();
    hub.video_problem = String::new();
    hub.video_changed();
}

impl UiHub {
    /// Serves `bytes` and opens the viewer on them; a problem shows in the viewer.
    pub(super) fn show_video(&mut self, bytes: Arc<[u8]>, content_type: &str) {
        close_video(self);
        if self.video.server.is_none() {
            match MediaServer::start() {
                Ok(server) => self.video.server = Some(server),
                Err(error) => {
                    tracing::warn!(%error, "could not start the media server");
                    self.video_failed("Lunfa couldn't get the video ready to play.");
                    return;
                }
            }
        }
        let served = self
            .video
            .server
            .as_ref()
            .map(|server| server.serve(bytes, content_type));
        match served {
            Some(Ok(url)) => {
                self.video.url = Some(url.clone());
                self.video_open = true;
                self.video_source = url;
                self.video_problem = String::new();
                self.video_changed();
            }
            Some(Err(error)) => {
                tracing::warn!(%error, "could not serve the video");
                self.video_failed("Lunfa couldn't get the video ready to play.");
            }
            None => self.video_failed("Lunfa couldn't get the video ready to play."),
        }
    }

    fn video_failed(&mut self, problem: &str) {
        self.video_open = true;
        self.video_source = String::new();
        self.video_problem = problem.to_owned();
        self.video_changed();
    }

    /// How many videos are being served (tests).
    #[cfg(test)]
    pub(super) fn videos_served(&self) -> usize {
        self.video.server.as_ref().map_or(0, MediaServer::len)
    }
}
