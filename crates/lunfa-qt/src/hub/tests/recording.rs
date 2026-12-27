//! Recording a voice note from the composer (hub/recording.rs).

use super::*;

fn open_ana() -> Rig {
    let mut rig = Rig::demo();
    rig.hub.open_chat(String::from("chat-ana"));
    rig.settle();
    rig
}

/// The file the recorder writes (the hub hands QML its URL).
fn recording_path(rig: &Rig) -> String {
    rig.hub.recording.path.clone().unwrap_or_default()
}

fn pending_of(rig: &Rig, pick: impl Fn(&Pending) -> bool) -> usize {
    rig.hub.pending.values().filter(|p| pick(p)).count()
}

#[test]
fn a_recording_gets_a_file_and_is_sent_as_a_voice_note() {
    let mut rig = open_ana();
    rig.hub.start_voice_note(String::from("m4a"));
    rig.settle();
    assert!(
        rig.hub.voice_url.starts_with("file:///"),
        "{}",
        rig.hub.voice_url
    );
    assert!(
        recording_path(&rig).ends_with(".m4a"),
        "{}",
        recording_path(&rig)
    );
    // The recorder wrote it (an MP4 ftyp box, as the core checks).
    let mut bytes = vec![0, 0, 0, 24];
    bytes.extend_from_slice(b"ftypM4A \0\0\0\0M4A mp42isom");
    std::fs::write(recording_path(&rig), &bytes).unwrap();
    let path = recording_path(&rig);
    rig.hub.send_voice_note(3_200);
    assert_eq!(rig.hub.voice_url, "", "the composer is back");
    assert_eq!(
        pending_of(&rig, |p| matches!(p, Pending::SendVoice { .. })),
        1
    );
    rig.settle();
    assert_eq!(rig.hub.last_error, "");
    assert!(
        !std::path::Path::new(&path).exists(),
        "the core deleted it once sent"
    );
    rig.finish();
}

#[test]
fn a_thrown_away_recording_is_deleted() {
    let mut rig = open_ana();
    rig.hub.start_voice_note(String::from("ogg"));
    rig.settle();
    let path = recording_path(&rig);
    assert!(path.ends_with(".ogg"), "{path}");
    rig.hub.cancel_voice_note();
    assert_eq!(rig.hub.voice_url, "");
    assert_eq!(
        pending_of(&rig, |p| matches!(p, Pending::DiscardVoiceNote)),
        1
    );
    rig.settle();
    assert!(!std::path::Path::new(&path).exists());
    rig.finish();
}

#[test]
fn cancelled_before_the_file_arrives_it_is_still_deleted() {
    let mut rig = open_ana();
    rig.hub.start_voice_note(String::from("m4a"));
    rig.hub.cancel_voice_note();
    rig.settle();
    assert_eq!(rig.hub.voice_url, "", "no recorder starts");
    assert!(rig.hub.pending.is_empty(), "{:?}", rig.hub.pending);
    rig.finish();
}

#[test]
fn leaving_the_chat_throws_the_recording_away() {
    let mut rig = open_ana();
    rig.hub.start_voice_note(String::from("m4a"));
    rig.settle();
    assert_ne!(rig.hub.voice_url, "");
    rig.hub.open_chat(String::from("chat-sofia"));
    assert_eq!(rig.hub.voice_url, "");
    rig.settle();
    rig.finish();
}

#[test]
fn a_recorder_error_says_so() {
    let mut rig = open_ana();
    rig.hub.start_voice_note(String::from("m4a"));
    rig.settle();
    rig.hub
        .voice_note_failed(String::from("Audio device is null"));
    assert_eq!(rig.hub.voice_url, "");
    assert_eq!(rig.hub.last_error, "Couldn't record: Audio device is null");
    rig.settle();
    rig.finish();
}

#[test]
fn the_recorder_gets_an_encoded_file_url() {
    use crate::hub::recording::file_url;
    assert_eq!(
        file_url("/tmp/a #b%c?/voice-1.m4a"),
        "file:///tmp/a%20%23b%25c%3F/voice-1.m4a"
    );
    assert_eq!(
        file_url("C:\\Users\\Ana María\\voice.ogg"),
        "file:///C:/Users/Ana%20Mar%C3%ADa/voice.ogg"
    );
}

/// Sends the recording and fails the send with `code` instead of the core's answer.
fn send_and_fail(rig: &mut Rig, code: ErrorCode) -> String {
    rig.hub.start_voice_note(String::from("m4a"));
    rig.settle();
    let path = recording_path(rig);
    rig.hub.send_voice_note(2_400);
    let request = RequestId(rig.hub.next_request - 1);
    rig.hub.apply_events(vec![Event::Error {
        request_id: Some(request),
        code,
        message: "no network".into(),
    }]);
    path
}

#[test]
fn a_send_that_failed_for_now_keeps_the_recording_for_another_try() {
    let mut rig = open_ana();
    let path = send_and_fail(&mut rig, ErrorCode::Busy);
    assert_eq!(rig.hub.voice_kept_ms, 2_400);
    assert_eq!(rig.hub.voice_url, "", "the recorder doesn't start again");
    assert_eq!(
        pending_of(&rig, |p| matches!(p, Pending::DiscardVoiceNote)),
        0
    );
    assert!(
        rig.hub.last_error.contains("Send it again"),
        "{}",
        rig.hub.last_error
    );
    // Send again: the same file, the same length.
    rig.hub.send_voice_note(0);
    assert_eq!(rig.hub.voice_kept_ms, 0);
    let again = rig.hub.pending.values().find_map(|p| match p {
        Pending::SendVoice {
            path, duration_ms, ..
        } => Some((path.clone(), *duration_ms)),
        _ => None,
    });
    assert_eq!(again, Some((path, 2_400)));
    rig.settle();
    rig.finish();
}

#[test]
fn a_send_refused_for_good_throws_the_recording_away() {
    let mut rig = open_ana();
    send_and_fail(&mut rig, ErrorCode::NotAllowed);
    assert_eq!(rig.hub.voice_kept_ms, 0);
    assert_eq!(
        pending_of(&rig, |p| matches!(p, Pending::DiscardVoiceNote)),
        1
    );
    rig.settle();
    rig.finish();
}

#[test]
fn a_kept_recording_goes_with_the_bin() {
    let mut rig = open_ana();
    send_and_fail(&mut rig, ErrorCode::Timeout);
    assert_ne!(rig.hub.voice_kept_ms, 0);
    rig.hub.cancel_voice_note();
    assert_eq!(rig.hub.voice_kept_ms, 0);
    assert_eq!(
        pending_of(&rig, |p| matches!(p, Pending::DiscardVoiceNote)),
        1
    );
    rig.settle();
    rig.finish();
}
