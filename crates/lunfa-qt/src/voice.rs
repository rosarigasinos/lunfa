//! Voice notes: decoded and played from memory (#33).
//!
//! A voice note's bytes come from the core like any attachment (`LoadAttachment`, full
//! variant) and never touch the disk (SPEC.md, Storage and secrets). `rodio` decodes them
//! with `symphonia` (AAC-LC in ADTS or MP4, as Signal's phones record them, and WAV for
//! the demo backend) and plays them on the default output through `cpal`.
//!
//! [`Speaker`] is the sound output, so the hub's tests can run without a sound card:
//! [`DeviceSpeaker`] is the real one, opened on the first play.

use std::io::Cursor;
use std::time::Duration;

use rodio::Source;

/// One decoded voice note, ready to play.
pub(crate) struct Clip {
    source: rodio::Decoder<Cursor<Vec<u8>>>,
    /// How long it lasts, when the file says.
    pub(crate) duration: Option<Duration>,
}

impl std::fmt::Debug for Clip {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Clip")
            .field("duration", &self.duration)
            .finish_non_exhaustive()
    }
}

/// Decodes `bytes` of type `content_type`. The error says why, for the person.
pub(crate) fn decode(bytes: Vec<u8>, content_type: &str) -> Result<Clip, String> {
    let byte_len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    let mime = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let mut builder = rodio::Decoder::builder()
        .with_data(Cursor::new(bytes))
        .with_byte_len(byte_len)
        .with_seekable(true);
    if !mime.is_empty() {
        builder = builder.with_mime_type(&mime);
    }
    let source = builder.build().map_err(|error| {
        tracing::info!(%error, content_type, "could not decode a voice note");
        String::from("Can't play this voice message: its format isn't supported.")
    })?;
    let duration = source.total_duration();
    Ok(Clip { source, duration })
}

/// Where voice notes play.
pub(crate) trait Speaker: std::fmt::Debug {
    /// Plays `clip` from the start, instead of whatever was playing.
    fn start(&mut self, clip: Clip) -> Result<(), String>;
    fn pause(&mut self);
    fn resume(&mut self);
    fn stop(&mut self);
    /// How far into the clip it is.
    fn position(&self) -> Duration;
    /// The clip played to its end (or nothing was started).
    fn finished(&self) -> bool;
}

/// The default sound output, opened on the first play and kept open after.
#[derive(Default)]
pub(crate) struct DeviceSpeaker {
    device: Option<rodio::MixerDeviceSink>,
    player: Option<rodio::Player>,
}

impl std::fmt::Debug for DeviceSpeaker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceSpeaker")
            .field("open", &self.device.is_some())
            .field("playing", &self.player.is_some())
            .finish()
    }
}

impl Speaker for DeviceSpeaker {
    fn start(&mut self, clip: Clip) -> Result<(), String> {
        self.stop();
        if self.device.is_none() {
            let mut device = rodio::DeviceSinkBuilder::open_default_sink().map_err(|error| {
                tracing::warn!(%error, "no sound output for voice messages");
                String::from("Can't play voice messages: no sound output was found.")
            })?;
            device.log_on_drop(false);
            self.device = Some(device);
        }
        let Some(device) = self.device.as_ref() else {
            return Err(String::from(
                "Can't play voice messages: no sound output was found.",
            ));
        };
        let player = rodio::Player::connect_new(device.mixer());
        player.append(clip.source);
        player.play();
        self.player = Some(player);
        Ok(())
    }

    fn pause(&mut self) {
        if let Some(player) = &self.player {
            player.pause();
        }
    }

    fn resume(&mut self) {
        if let Some(player) = &self.player {
            player.play();
        }
    }

    fn stop(&mut self) {
        if let Some(player) = self.player.take() {
            player.stop();
        }
    }

    fn position(&self) -> Duration {
        self.player
            .as_ref()
            .map_or(Duration::ZERO, rodio::Player::get_pos)
    }

    fn finished(&self) -> bool {
        self.player.as_ref().is_none_or(rodio::Player::empty)
    }
}

/// `m:ss` for a voice note's time.
pub(crate) fn clock_text(time: Duration) -> String {
    let seconds = time.as_secs();
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// One second of a 440 Hz tone, AAC-LC in ADTS, 16 kHz mono, made with
    /// `ffmpeg -f lavfi -i sine=frequency=440:duration=1 -ac 1 -ar 16000 -c:a aac
    /// -profile:a aac_low -b:a 24k -f adts`.
    const ADTS: &[u8] = include_bytes!("../tests/data/voice-1s.aac");
    /// The same tone in an MP4 (`.m4a`) container, as iPhones record voice notes.
    const M4A: &[u8] = include_bytes!("../tests/data/voice-1s.m4a");

    /// A speaker that only remembers what it was asked.
    #[derive(Debug, Default)]
    pub(crate) struct FakeSpeaker {
        pub(crate) started: Vec<Option<Duration>>,
        pub(crate) paused: bool,
        pub(crate) at: Duration,
        pub(crate) done: bool,
        pub(crate) broken: bool,
    }

    impl Speaker for FakeSpeaker {
        fn start(&mut self, clip: Clip) -> Result<(), String> {
            if self.broken {
                return Err(String::from(
                    "Can't play voice messages: no sound output was found.",
                ));
            }
            self.started.push(clip.duration);
            self.paused = false;
            self.done = false;
            self.at = Duration::ZERO;
            Ok(())
        }
        fn pause(&mut self) {
            self.paused = true;
        }
        fn resume(&mut self) {
            self.paused = false;
        }
        fn stop(&mut self) {
            self.done = true;
        }
        fn position(&self) -> Duration {
            self.at
        }
        fn finished(&self) -> bool {
            self.done
        }
    }

    /// Lets a test keep a handle on the fake the hub plays to.
    impl Speaker for std::rc::Rc<std::cell::RefCell<FakeSpeaker>> {
        fn start(&mut self, clip: Clip) -> Result<(), String> {
            self.borrow_mut().start(clip)
        }
        fn pause(&mut self) {
            self.borrow_mut().pause();
        }
        fn resume(&mut self) {
            self.borrow_mut().resume();
        }
        fn stop(&mut self) {
            self.borrow_mut().stop();
        }
        fn position(&self) -> Duration {
            self.borrow().position()
        }
        fn finished(&self) -> bool {
            self.borrow().finished()
        }
    }

    fn about_one_second(clip: &Clip) {
        let ms = clip.duration.unwrap().as_millis();
        assert!((900..=1_200).contains(&ms), "{ms} ms");
    }

    #[test]
    fn aac_lc_voice_notes_decode_from_memory_in_adts_and_mp4() {
        about_one_second(&decode(ADTS.to_vec(), "audio/aac").unwrap());
        about_one_second(&decode(M4A.to_vec(), "audio/mp4").unwrap());
        // Phones label them loosely: the bytes decide.
        about_one_second(&decode(M4A.to_vec(), "audio/x-m4a; codecs=mp4a").unwrap());
        about_one_second(&decode(ADTS.to_vec(), "").unwrap());
    }

    #[test]
    fn the_samples_are_really_decoded() {
        let clip = decode(ADTS.to_vec(), "audio/aac").unwrap();
        let peak = clip
            .source
            .take(16_000)
            .fold(0.0_f32, |p, s| p.max(s.abs()));
        assert!(peak > 0.05, "a tone, not silence: {peak}");
    }

    #[test]
    fn what_is_not_audio_says_so() {
        let error = decode(b"not a voice note".to_vec(), "audio/aac").unwrap_err();
        assert!(error.contains("isn't supported"), "{error}");
    }

    #[test]
    fn times_read_as_minutes_and_seconds() {
        assert_eq!(clock_text(Duration::ZERO), "0:00");
        assert_eq!(clock_text(Duration::from_millis(9_999)), "0:09");
        assert_eq!(clock_text(Duration::from_secs(75)), "1:15");
        assert_eq!(clock_text(Duration::from_secs(3_600)), "60:00");
    }
}
