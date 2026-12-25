use super::*;

#[test]
fn the_first_account_s_chats_fill_the_list() {
    let rig = Rig::demo();
    assert_eq!(
        rig.models.chat_titles(),
        [
            "Martín",
            "Ana",
            "Asado del domingo",
            "Note to Self",
            "Diego",
            "Sofía"
        ]
    );
    assert_eq!(rig.hub.chat_count, 6);
    let martin = rig.models.chats.borrow()[0].clone();
    assert_eq!(martin.unread, 2);
    assert_eq!(martin.preview, "Si hay, llevo el vino 🍷");
    assert!(rig.hub.current_chat_id.is_empty(), "nothing open yet");
    rig.finish();
}

#[test]
fn opening_a_chat_shows_its_header_and_newest_messages() {
    let mut rig = Rig::demo();
    rig.hub.open_chat(DEMO_EXAMPLE_CHAT.to_owned());
    assert_eq!(
        rig.hub.current_chat_title, "Ana",
        "the header shows at once"
    );
    rig.settle();
    assert_eq!(rig.models.message_count(), 50);
    assert!(rig.hub.has_older);
    assert!(rig.hub.at_latest);
    assert_eq!(rig.hub.current_chat_kind, "direct");
    assert_eq!(rig.hub.current_chat_initials, "A");
    rig.finish();
}

#[test]
fn open_on_start_opens_the_chat_once_the_list_arrives() {
    let mut rig = rig(FakeBackend::demo_static, Some("chat-martin"));
    rig.hub.refresh();
    rig.settle();
    assert_eq!(rig.hub.current_chat_title, "Martín");
    assert_eq!(rig.models.message_count(), 5);
    rig.finish();
}

#[test]
fn keyboard_chat_navigation_follows_the_list_and_recent_chats() {
    let mut rig = Rig::demo();
    let order = rig.hub.chats.ids();
    assert!(order.len() >= 3);
    let at = |i: usize| order.get(i).unwrap().as_str().to_owned();
    // Alt+Down with nothing open opens the first chat, then walks down; Alt+Up back.
    rig.hub.open_adjacent_chat(1);
    assert_eq!(rig.hub.current_chat_id, at(0));
    rig.hub.open_adjacent_chat(1);
    rig.hub.open_adjacent_chat(1);
    assert_eq!(rig.hub.current_chat_id, at(2));
    rig.hub.open_adjacent_chat(-1);
    assert_eq!(rig.hub.current_chat_id, at(1));
    // Ctrl+Tab: back to the chat before (the third), and again further back.
    rig.hub.walk_recent_chats(false);
    assert_eq!(rig.hub.current_chat_id, at(2));
    rig.hub.walk_recent_chats(false);
    assert_eq!(rig.hub.current_chat_id, at(0), "a quick second press");
    // Esc's last layer closes the chat.
    rig.hub.close_chat();
    assert_eq!(rig.hub.current_chat_id, "");
    rig.settle();
    rig.finish();
}

#[test]
fn type_to_search_filters_the_list_and_enter_opens_the_first() {
    let mut rig = Rig::demo();
    rig.hub.set_chat_filter("MAR".to_owned());
    assert_eq!(rig.models.chat_titles(), ["Martín"]);
    assert_eq!(rig.hub.chat_filter, "MAR");
    assert!(rig.hub.open_first_match());
    assert_eq!(rig.hub.current_chat_id, "chat-martin");
    rig.hub.set_chat_filter("nobody".to_owned());
    assert!(rig.models.chat_titles().is_empty());
    assert!(!rig.hub.open_first_match());
    rig.hub.set_chat_filter(String::new());
    assert_eq!(rig.models.chat_titles().len(), rig.hub.chats.len());
    rig.settle();
    rig.finish();
}

#[test]
fn chat_updates_reorder_the_list_and_refresh_the_header() {
    let mut rig = Rig::demo();
    rig.hub.open_chat("chat-sofia".to_owned());
    rig.settle();
    rig.hub.apply_events(vec![Event::ChatUpdated {
        account: Rig::account(),
        chat: ChatSummary {
            id: ChatId::try_from("chat-sofia").unwrap(),
            kind: ChatKind::Direct,
            title: "Sofía R.".into(),
            last_message_preview: Some("¡Hola!".into()),
            last_activity_ms: crate::format::tests::NOW + 1,
            unread_count: 1,
            muted_until_ms: None,
            draft: None,
            scroll_anchor: None,
            request: false,
            blocked: false,
            expire_timer_s: None,
            send_blocked: None,
            local_only: false,
        },
    }]);
    assert_eq!(rig.models.chat_titles()[0], "Sofía R.");
    assert_eq!(rig.hub.current_chat_title, "Sofía R.");
    assert_eq!(rig.hub.current_chat_initials, "SR");
    rig.finish();
}

#[test]
fn the_unread_total_follows_the_chat_list() {
    let mut rig = Rig::demo();
    let sum: i32 = rig.models.chats.borrow().iter().map(|r| r.unread).sum();
    assert!(sum > 0);
    assert_eq!(rig.hub.unread_total, sum);
    rig.hub.set_viewing(true);
    rig.hub.open_chat("chat-martin".to_owned());
    rig.settle();
    // It opens at the unread line; scrolled down to the newest, QML reports viewing.
    rig.hub.set_viewing(true);
    rig.settle();
    assert_eq!(rig.hub.unread_total, sum - 2, "Martín's 2 were read");
    let total = u32::try_from(sum - 2).unwrap();
    assert_eq!(rig.hub.tray_icon, crate::tray::icon_file(total));
    rig.finish();
}

#[test]
fn the_chat_list_holds_still_under_the_mouse() {
    let mut rig = Rig::demo();
    let before = rig.models.chat_titles();
    let last = before.last().cloned().unwrap();
    let id = rig.hub.chats.ids().last().cloned().unwrap();
    let mut chat = rig.hub.chats.get(&id).cloned().unwrap();
    chat.last_activity_ms = crate::format::tests::NOW + 60_000;
    rig.hub.set_chat_list_hovered(true);
    rig.hub.apply_events(vec![Event::ChatUpdated {
        account: Rig::account(),
        chat,
    }]);
    assert_eq!(
        rig.models.chat_titles(),
        before,
        "nothing moved under the mouse"
    );
    rig.hub.set_chat_list_hovered(false);
    assert_eq!(
        rig.models.chat_titles().first(),
        Some(&last),
        "it moves up once the mouse leaves"
    );
    rig.finish();
}
