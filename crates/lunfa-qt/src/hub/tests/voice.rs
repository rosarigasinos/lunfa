use super::*;

/// The demo's attachment chat, open, and the key of its voice note's message.
fn sofia() -> (Rig, String) {
    let mut rig = Rig::demo();
    rig.hub.open_chat(DEMO_ATTACHMENT_CHAT.to_owned());
    rig.settle();
    let message = rig
        .models
        .messages
        .borrow()
        .iter()
        .find(|r| r.attachments.contains("sofia-voice"))
        .map(|r| r.key.clone())
        .unwrap();
    (rig, message)
}

const VOICE: &str = "sofia-voice";

/// The demo answers a first load after 400 ms.
const LOAD: Duration = Duration::from_millis(700);

#[test]
fn a_voice_note_loads_then_plays_and_pauses() {
    let (mut rig, m) = sofia();
    assert_eq!(rig.hub.voice_duration(m.clone(), VOICE.to_owned()), "");
    rig.hub.toggle_voice(m.clone(), VOICE.to_owned());
    assert_eq!(rig.hub.voice_state, "loading");
    assert_eq!(rig.hub.voice_key, format!("{m}\n{VOICE}"));
    rig.pump_for(LOAD);
    assert_eq!(rig.hub.voice_state, "playing");
    let started = rig.speaker.borrow().started.clone();
    assert_eq!(started.len(), 1);
    let ms = started[0].unwrap().as_millis();
    assert!((3_400..=3_600).contains(&ms), "{ms} ms");
    assert_eq!(rig.hub.voice_duration(m.clone(), VOICE.to_owned()), "0:03");

    rig.speaker.borrow_mut().at = Duration::from_millis(1_750);
    rig.hub.voice_tick();
    assert!((rig.hub.voice_progress - 0.5).abs() < 0.02);
    assert_eq!(rig.hub.voice_time, "0:01");

    rig.hub.toggle_voice(m.clone(), VOICE.to_owned());
    assert_eq!(rig.hub.voice_state, "paused");
    assert!(rig.speaker.borrow().paused);
    rig.hub.toggle_voice(m, VOICE.to_owned());
    assert_eq!(rig.hub.voice_state, "playing");
    assert!(!rig.speaker.borrow().paused);
    assert!(rig.hub.last_error.is_empty());
    rig.finish();
}

#[test]
fn a_voice_note_that_ends_goes_back_to_the_start() {
    let (mut rig, m) = sofia();
    rig.hub.toggle_voice(m, VOICE.to_owned());
    rig.pump_for(LOAD);
    rig.speaker.borrow_mut().done = true;
    rig.hub.voice_tick();
    assert_eq!(rig.hub.voice_state, "");
    assert_eq!(rig.hub.voice_key, "");
    assert!(rig.hub.voice_progress.abs() < f64::EPSILON);
    rig.finish();
}

#[test]
fn switching_chats_stops_the_voice_note() {
    let (mut rig, m) = sofia();
    rig.hub.toggle_voice(m, VOICE.to_owned());
    rig.pump_for(LOAD);
    rig.hub.open_chat(DEMO_EXAMPLE_CHAT.to_owned());
    assert_eq!(rig.hub.voice_state, "");
    assert!(rig.speaker.borrow().done);
    rig.settle();
    rig.finish();
}

#[test]
fn a_late_voice_note_for_a_closed_chat_is_not_played() {
    let (mut rig, m) = sofia();
    rig.hub.toggle_voice(m, VOICE.to_owned());
    rig.hub.open_chat(DEMO_EXAMPLE_CHAT.to_owned());
    rig.pump_for(LOAD);
    assert!(rig.speaker.borrow().started.is_empty());
    assert_eq!(rig.hub.voice_state, "");
    rig.finish();
}

#[test]
fn no_sound_output_says_so() {
    let (mut rig, m) = sofia();
    rig.speaker.borrow_mut().broken = true;
    rig.hub.toggle_voice(m, VOICE.to_owned());
    rig.pump_for(LOAD);
    assert_eq!(rig.hub.voice_state, "");
    assert!(
        rig.hub.last_error.contains("no sound output"),
        "{}",
        rig.hub.last_error
    );
    rig.finish();
}

#[test]
fn pictures_are_not_played() {
    let (mut rig, _) = sofia();
    rig.hub.toggle_voice(
        DEMO_ATTACHMENT_MESSAGE.to_owned(),
        DEMO_ATTACHMENT.to_owned(),
    );
    assert_eq!(rig.hub.voice_state, "");
    rig.finish();
}
