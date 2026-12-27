//! Recording a voice note from the composer (hub/recording.rs).

use super::*;

fn open_ana() -> Rig {
    let mut rig = Rig::demo();
    rig.hub.open_chat(String::from("chat-ana"));
    rig.settle();
    rig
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
        rig.hub.voice_path.ends_with(".m4a"),
        "{}",
        rig.hub.voice_path
    );
    // The recorder wrote it (an MP4 ftyp box, as the core checks).
    let mut bytes = vec![0, 0, 0, 24];
    bytes.extend_from_slice(b"ftypM4A \0\0\0\0M4A mp42isom");
    std::fs::write(&rig.hub.voice_path, &bytes).unwrap();
    let path = rig.hub.voice_path.clone();
    rig.hub.send_voice_note(3_200);
    assert_eq!(rig.hub.voice_path, "", "the composer is back");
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
    let path = rig.hub.voice_path.clone();
    assert!(path.ends_with(".ogg"), "{path}");
    rig.hub.cancel_voice_note();
    assert_eq!(rig.hub.voice_path, "");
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
    assert_eq!(rig.hub.voice_path, "", "no recorder starts");
    assert!(rig.hub.pending.is_empty(), "{:?}", rig.hub.pending);
    rig.finish();
}

#[test]
fn leaving_the_chat_throws_the_recording_away() {
    let mut rig = open_ana();
    rig.hub.start_voice_note(String::from("m4a"));
    rig.settle();
    assert_ne!(rig.hub.voice_path, "");
    rig.hub.open_chat(String::from("chat-sofia"));
    assert_eq!(rig.hub.voice_path, "");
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
    assert_eq!(rig.hub.voice_path, "");
    assert_eq!(rig.hub.last_error, "Couldn't record: Audio device is null");
    rig.settle();
    rig.finish();
}
