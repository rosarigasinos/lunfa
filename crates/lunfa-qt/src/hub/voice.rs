//! Voice notes (#33): play, pause and progress. The bytes come like any attachment's and
//! stay in memory; `crate::voice` decodes and plays them.

use std::time::Duration;

use super::*;

/// The voice note loading or playing.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Playing {
    key: ThumbnailKey,
    /// False while its bytes load.
    started: bool,
    paused: bool,
    duration: Option<Duration>,
}

pub(super) fn toggle_voice(hub: &mut UiHub, message: String, attachment: String) {
    let Some(key) = hub.voice_note_key(&message, &attachment) else {
        return;
    };
    if let Some(now) = hub.voice.as_mut().filter(|now| now.key == key) {
        if now.started {
            if now.paused {
                hub.speaker.resume();
            } else {
                hub.speaker.pause();
            }
            now.paused = !now.paused;
        }
        hub.sync_voice();
        return;
    }
    hub.stop_voice();
    hub.voice = Some(Playing {
        key: key.clone(),
        started: false,
        paused: false,
        duration: None,
    });
    hub.sync_voice();
    let Some(account) = hub.account.clone() else {
        return;
    };
    let request_id = hub.request_id();
    let (chat, message, attachment) = key.clone();
    hub.pending.insert(request_id, Pending::Voice(key));
    hub.submit(Command::LoadAttachment {
        request_id,
        account,
        chat,
        message,
        attachment,
        variant: AttachmentVariant::Full,
    });
}

pub(super) fn voice_duration(hub: &mut UiHub, message: String, attachment: String) -> String {
    hub.voice_note_key(&message, &attachment)
        .and_then(|key| hub.voice_durations.get(&key))
        .map(|d| crate::voice::clock_text(*d))
        .unwrap_or_default()
}

pub(super) fn voice_tick(hub: &mut UiHub) {
    let playing = hub
        .voice
        .as_ref()
        .is_some_and(|now| now.started && !now.paused);
    if playing && hub.speaker.finished() {
        // Played to the end: back to the start, as Telegram and Signal do.
        hub.voice = None;
    }
    hub.sync_voice();
}

impl UiHub {
    /// The key of a voice note or audio file of a loaded message of the open chat.
    fn voice_note_key(&self, message: &str, attachment: &str) -> Option<ThumbnailKey> {
        let message = MessageId::try_from(message).ok()?;
        let attachment = AttachmentId::try_from(attachment).ok()?;
        let found = self.timeline.find(&message)?;
        let summary = found.attachments.iter().find(|a| a.id == attachment)?;
        let audio = summary.voice_note
            || summary
                .content_type
                .to_ascii_lowercase()
                .starts_with("audio/");
        audio.then(|| (found.chat.clone(), message, attachment))
    }

    /// Stops whatever voice note is playing or loading: another chat or account opened.
    pub(super) fn stop_voice(&mut self) {
        if self.voice.take().is_some() {
            self.speaker.stop();
            self.sync_voice();
        }
    }

    /// A voice note's bytes arrived: play them, unless the person moved on.
    pub(super) fn voice_arrived(&mut self, key: ThumbnailKey, content_type: &str, data: &str) {
        if self
            .voice
            .as_ref()
            .is_none_or(|now| now.key != key || now.started)
        {
            return;
        }
        let clip = crate::save::decode_base64(data)
            .ok_or_else(|| String::from("Can't play this voice message: it came in damaged."))
            .and_then(|bytes| crate::voice::decode(bytes, content_type));
        let started = clip.and_then(|clip| {
            let duration = clip.duration;
            self.speaker.start(clip).map(|()| duration)
        });
        match started {
            Ok(duration) => {
                if let Some(d) = duration {
                    self.voice_durations.insert(key, d);
                }
                if let Some(now) = self.voice.as_mut() {
                    now.started = true;
                    now.duration = duration;
                }
                self.sync_voice();
            }
            Err(problem) => {
                self.voice = None;
                self.sync_voice();
                self.report_error(None, problem);
            }
        }
    }

    /// A voice note's bytes could not be loaded.
    pub(super) fn voice_failed(&mut self, key: &ThumbnailKey, code: ErrorCode) {
        if self.voice.as_ref().is_some_and(|now| &now.key == key) {
            self.voice = None;
            self.sync_voice();
        }
        self.report_error(
            None,
            format!(
                "Couldn't load this voice message: {}",
                attachments::attachment_problem_text(code)
            ),
        );
    }

    /// Sets the voice properties from `voice` and the speaker.
    fn sync_voice(&mut self) {
        let (key, state, progress, time) = match &self.voice {
            None => (String::new(), "", 0.0, String::new()),
            Some(now) => {
                let (_, message, attachment) = &now.key;
                let key = format!("{}\n{}", message.as_str(), attachment.as_str());
                if !now.started {
                    (key, "loading", 0.0, String::new())
                } else {
                    let at = self.speaker.position();
                    let progress = now.duration.filter(|d| !d.is_zero()).map_or(0.0, |d| {
                        (at.as_secs_f64() / d.as_secs_f64()).clamp(0.0, 1.0)
                    });
                    let state = if now.paused { "paused" } else { "playing" };
                    (key, state, progress, crate::voice::clock_text(at))
                }
            }
        };
        let changed = self.voice_key != key
            || self.voice_state != state
            || (self.voice_progress - progress).abs() > f64::EPSILON
            || self.voice_time != time;
        if changed {
            self.voice_key = key;
            self.voice_state = state.to_owned();
            self.voice_progress = progress;
            self.voice_time = time;
            self.voice_changed();
        }
    }

    /// Plays voice notes on `speaker` instead of the sound card (tests).
    #[cfg(test)]
    pub(crate) fn set_speaker(&mut self, speaker: Box<dyn crate::voice::Speaker>) {
        self.speaker = speaker;
    }
}
