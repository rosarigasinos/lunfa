//! Read receipts for a few people (#85).

use super::*;

fn receipts_off() -> FakeBackend {
    FakeBackend::demo_static().with_read_receipts_off()
}

#[test]
fn with_signals_setting_on_there_is_no_list_to_pick() {
    let mut rig = Rig::demo();
    rig.hub.open_chat(String::from("chat-ana"));
    rig.settle();
    assert_eq!(rig.hub.current_chat_receipts, "", "no ✓✓ switch");
    assert!(
        rig.hub.read_receipts_note.contains("setting is on"),
        "{}",
        rig.hub.read_receipts_note
    );
    rig.finish();
}

#[test]
fn with_it_off_a_person_can_be_put_on_the_list_and_taken_off() {
    let mut rig = rig(receipts_off, None);
    rig.hub.refresh();
    rig.settle();
    assert!(
        rig.hub
            .read_receipts_note
            .contains("nobody gets read receipts"),
        "{}",
        rig.hub.read_receipts_note
    );
    rig.hub.open_chat(String::from("chat-ana"));
    rig.settle();
    assert_eq!(rig.hub.current_chat_receipts, "off");
    rig.hub.set_chat_receipts(true);
    rig.settle();
    assert_eq!(rig.hub.current_chat_receipts, "on");
    assert!(
        rig.hub.read_receipts_note.contains("to Ana"),
        "{}",
        rig.hub.read_receipts_note
    );
    rig.hub.open_chat(String::from("group-asado"));
    rig.settle();
    assert_eq!(rig.hub.current_chat_receipts, "", "not for groups");
    rig.hub.set_chat_receipts(true);
    rig.settle();
    assert_eq!(
        rig.hub.last_error, "",
        "the switch isn't there: nothing sent"
    );
    rig.hub.open_chat(String::from("chat-ana"));
    rig.settle();
    assert_eq!(rig.hub.current_chat_receipts, "on", "kept");
    rig.hub.set_chat_receipts(false);
    rig.settle();
    assert_eq!(rig.hub.current_chat_receipts, "off");
    assert!(rig.hub.pending.is_empty(), "{:?}", rig.hub.pending);
    rig.finish();
}

#[test]
fn blocking_a_person_takes_them_off_the_list() {
    let mut rig = rig(receipts_off, None);
    rig.hub.refresh();
    rig.settle();
    rig.hub.open_chat(String::from("chat-ana"));
    rig.settle();
    rig.hub.set_chat_receipts(true);
    rig.settle();
    assert!(rig.hub.read_receipts_note.contains("to Ana"));
    let account = rig.hub.current_account.clone();
    rig.hub.block_chat(account, String::from("chat-ana"));
    rig.settle();
    assert!(
        rig.hub
            .read_receipts_note
            .contains("nobody gets read receipts"),
        "re-read after the block: {}",
        rig.hub.read_receipts_note
    );
    rig.finish();
}
