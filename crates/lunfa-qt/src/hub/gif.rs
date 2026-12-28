//! GIFs in the bubble: Signal sends a GIF as a short silent MP4 (the attachment's `gif`
//! flag), and the bubble plays it muted and looped, as Signal's apps do. Each one is a
//! video the core serves on loopback, like the viewer's (hub/video.rs): a GIF tile asks
//! for its URL when it is made (`showGif`) and lets go of it when it goes (`hideGif`), so
//! only the GIFs on screen, and a few around them, are served.
//!
//! The core serves a few videos at once (`VIDEOS_AT_ONCE`, 3), and the viewer needs one,
//! so at most [`GIFS_AT_ONCE`] play here: a new one closes the oldest, which shows its
//! still placeholder again. A GIF that fails isn't asked for again until its chat opens
//! anew; its tile still opens the viewer, which says why.

use std::collections::{HashSet, VecDeque};

use super::*;

/// How many GIFs play in the timeline at once.
pub(super) const GIFS_AT_ONCE: usize = 2;

/// The GIFs of the open chat that have a tile, newest last.
#[derive(Debug, Default)]
pub(crate) struct Gifs {
    /// Each tile that wants to play, oldest first, with the `OpenVideo` in flight or the
    /// URL it plays.
    shown: VecDeque<Shown>,
    /// Tiles that are made but wait for room (pushed out by newer ones), oldest first.
    waiting: VecDeque<String>,
    /// GIFs whose `OpenVideo` failed: not asked for again in this chat.
    failed: HashSet<String>,
}

#[derive(Debug)]
struct Shown {
    /// `<message>\n<attachment>`, as QML names it.
    key: String,
    request: Option<RequestId>,
    url: Option<String>,
}

fn gif_key(message: &str, attachment: &str) -> String {
    format!("{message}\n{attachment}")
}

/// A GIF tile was made: play it, closing the oldest if there are too many.
pub(super) fn show_gif(hub: &mut UiHub, message: String, attachment: String) {
    let key = gif_key(&message, &attachment);
    if hub.gifs.failed.contains(&key) || hub.gifs.shown.iter().any(|s| s.key == key) {
        return;
    }
    hub.gifs.waiting.retain(|k| *k != key);
    if hub.gifs.shown.len() >= GIFS_AT_ONCE
        && let Some(oldest) = hub.gifs.shown.pop_front()
    {
        hub.gifs.waiting.push_back(oldest.key.clone());
        let had_url = oldest.url.is_some();
        hub.close_gif(oldest);
        if had_url {
            hub.sync_gifs();
        }
    }
    open(hub, key);
}

/// Sends `OpenVideo` for `key`, if the open chat still has a place for it.
fn open(hub: &mut UiHub, key: String) {
    let (Some(account), Some(chat)) = (hub.account.clone(), hub.timeline.chat().cloned()) else {
        return;
    };
    let Some((message, attachment)) = key.split_once('\n') else {
        return;
    };
    let (Ok(message), Ok(attachment)) = (
        MessageId::try_from(message.to_owned()),
        AttachmentId::try_from(attachment.to_owned()),
    ) else {
        return;
    };
    let request_id = hub.request_id();
    hub.pending.insert(request_id, Pending::OpenGif);
    hub.gifs.shown.push_back(Shown {
        key,
        request: Some(request_id),
        url: None,
    });
    hub.submit(Command::OpenVideo {
        request_id,
        account,
        chat,
        message,
        attachment,
    });
}

/// A GIF tile went (scrolled far away, or its message went): stop serving it, and let a
/// waiting one play.
pub(super) fn hide_gif(hub: &mut UiHub, message: &str, attachment: &str) {
    let key = gif_key(message, attachment);
    hub.gifs.waiting.retain(|k| *k != key);
    let Some(at) = hub.gifs.shown.iter().position(|s| s.key == key) else {
        return;
    };
    if let Some(gone) = hub.gifs.shown.remove(at) {
        let had_url = gone.url.is_some();
        hub.close_gif(gone);
        if had_url {
            hub.sync_gifs();
        }
    }
    if let Some(next) = hub.gifs.waiting.pop_back() {
        open(hub, next);
    }
}

/// Lets go of every GIF: the chat or the account changed, so their tiles are going.
pub(super) fn drop_gifs(hub: &mut UiHub) {
    hub.gifs.waiting.clear();
    hub.gifs.failed.clear();
    let had_url = close_all(hub);
    if had_url {
        hub.sync_gifs();
    }
}

/// The window was covered: stop serving them, but keep which tiles want to play, so they
/// play again once it's uncovered ([`reopen_gifs`]).
pub(super) fn pause_gifs(hub: &mut UiHub) {
    let keys: Vec<String> = hub.gifs.shown.iter().map(|s| s.key.clone()).collect();
    let had_url = close_all(hub);
    // The ones that played go first again, before any that waited.
    for key in keys.into_iter().rev() {
        hub.gifs.waiting.push_front(key);
    }
    if had_url {
        hub.sync_gifs();
    }
}

/// The window was uncovered: the newest tiles that want to play, play.
pub(super) fn reopen_gifs(hub: &mut UiHub) {
    while hub.gifs.shown.len() < GIFS_AT_ONCE {
        let Some(key) = hub.gifs.waiting.pop_back() else {
            break;
        };
        open(hub, key);
    }
}

fn close_all(hub: &mut UiHub) -> bool {
    let mut had_url = false;
    while let Some(shown) = hub.gifs.shown.pop_front() {
        had_url |= shown.url.is_some();
        hub.close_gif(shown);
    }
    had_url
}

impl UiHub {
    /// Stops serving a GIF. One still being opened closes when its answer finds no tile
    /// ([`UiHub::gif_ready`]).
    fn close_gif(&mut self, shown: Shown) {
        if let Some(url) = shown.url {
            let request_id = self.request_id();
            self.pending.insert(request_id, Pending::CloseVideo);
            self.submit(Command::CloseVideo { request_id, url });
        }
    }

    /// `VideoReady` for a GIF: play it, or close it when its tile went meanwhile. False
    /// when the answer isn't a GIF's (the viewer's, hub/video.rs).
    pub(super) fn gif_ready(&mut self, request_id: RequestId, url: &str, was_gif: bool) -> bool {
        if let Some(shown) = self
            .gifs
            .shown
            .iter_mut()
            .find(|s| s.request == Some(request_id))
        {
            shown.request = None;
            shown.url = Some(url.to_owned());
            self.sync_gifs();
            return true;
        }
        if was_gif {
            let close = self.request_id();
            self.pending.insert(close, Pending::CloseVideo);
            self.submit(Command::CloseVideo {
                request_id: close,
                url: url.to_owned(),
            });
        }
        was_gif
    }

    /// `OpenVideo` for a GIF failed: its tile keeps the still placeholder.
    pub(super) fn gif_failed(&mut self, request_id: RequestId) {
        let Some(at) = self
            .gifs
            .shown
            .iter()
            .position(|s| s.request == Some(request_id))
        else {
            return;
        };
        if let Some(gone) = self.gifs.shown.remove(at) {
            self.gifs.failed.insert(gone.key);
        }
        if let Some(next) = self.gifs.waiting.pop_back() {
            open(self, next);
        }
    }

    /// `gifUrls`: `{"<message>\n<attachment>": url}` for the GIFs playing now.
    fn sync_gifs(&mut self) {
        let urls: serde_json::Map<String, serde_json::Value> = self
            .gifs
            .shown
            .iter()
            .filter_map(|s| {
                s.url
                    .as_ref()
                    .map(|u| (s.key.clone(), serde_json::Value::from(u.as_str())))
            })
            .collect();
        let text = serde_json::Value::Object(urls).to_string();
        if text != self.gif_urls {
            self.gif_urls = text;
            self.gifs_changed();
        }
    }
}
