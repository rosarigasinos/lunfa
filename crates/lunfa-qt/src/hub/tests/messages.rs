use super::*;

#[test]
fn a_jump_to_an_old_message_loads_around_it_then_pages_down_to_the_newest() {
    let mut rig = Rig::demo();
    rig.hub.open_chat(DEMO_EXAMPLE_CHAT.to_owned());
    rig.settle();
    let target = format!("{DEMO_EXAMPLE_CHAT}-0100");
    rig.hub.jump_to_message(target.clone());
    rig.settle();
    let keys = |rig: &Rig| -> Vec<String> {
        rig.models
            .messages
            .borrow()
            .iter()
            .map(|r| r.key.clone())
            .collect()
    };
    assert!(keys(&rig).contains(&target), "the quoted message is loaded");
    assert!(!rig.hub.at_latest);
    assert!(rig.hub.has_older);
    let mut pages = 0;
    while !rig.hub.at_latest {
        rig.hub.load_newer();
        let before = rig.hub.next_request;
        rig.hub.load_newer();
        assert_eq!(
            rig.hub.next_request, before,
            "no second request while loading"
        );
        rig.settle();
        pages += 1;
        assert!(pages < 10, "paging down never ends");
    }
    let keys = keys(&rig);
    let unique: std::collections::HashSet<&String> = keys.iter().collect();
    assert_eq!(unique.len(), keys.len(), "no message shows twice");
    assert_eq!(keys.first(), Some(&format!("{DEMO_EXAMPLE_CHAT}-0299")));
    rig.finish();
}

#[test]
fn the_down_button_goes_back_to_the_reply_we_jumped_from() {
    let mut rig = Rig::demo();
    rig.hub.open_chat(String::from("group-asado"));
    rig.settle();
    let (reply, quoted) = rig
        .models
        .messages
        .borrow()
        .iter()
        .find_map(|r| {
            let extras: serde_json::Value = serde_json::from_str(&r.extras).ok()?;
            let key = extras["quote"]["key"].as_str()?.to_owned();
            (!key.is_empty()).then(|| (r.key.clone(), key))
        })
        .expect("the demo group has a reply");
    assert!(!rig.hub.can_jump_back);
    rig.hub.jump_to_quote(quoted, reply);
    assert!(rig.hub.can_jump_back);
    assert!(rig.hub.jump_back());
    assert!(!rig.hub.can_jump_back);
    assert!(!rig.hub.jump_back(), "then the button goes to the bottom");
    rig.hub
        .jump_to_quote(String::from("x"), String::from("not-loaded"));
    assert!(!rig.hub.can_jump_back, "only a reply on screen is kept");
    rig.finish();
}

#[test]
fn a_jump_to_a_message_not_in_the_chat_says_so() {
    let mut rig = Rig::demo();
    rig.hub.open_chat(DEMO_EXAMPLE_CHAT.to_owned());
    rig.settle();
    rig.hub.jump_to_message(String::from("no-such-message"));
    rig.settle();
    assert_eq!(
        rig.hub.last_error,
        "That message is no longer in this chat."
    );
    assert!(rig.hub.at_latest, "the view stays where it was");
    rig.finish();
}

#[test]
fn up_edits_our_last_message_and_enter_saves_it() {
    let mut rig = Rig::demo();
    rig.hub.open_chat(String::from("group-asado"));
    rig.settle();
    let text = rig.hub.edit_last();
    assert_eq!(text, "Yo voy");
    assert_eq!(rig.hub.editing_text, "Yo voy");
    // Saved unchanged: nothing to send.
    let before = rig.hub.next_request;
    assert!(rig.hub.send_text(String::from("Yo voy ")));
    assert_eq!(rig.hub.next_request, before);
    assert_eq!(rig.hub.editing_text, "");
    let count = rig.models.message_count();
    rig.hub.edit_last();
    assert!(rig.hub.send_text(String::from("Yo voy, llevo hielo")));
    assert_eq!(
        rig.hub.editing_text, "",
        "the composer is free again at once"
    );
    rig.settle();
    assert_eq!(rig.models.message_count(), count, "an edit adds no message");
    let row = rig
        .models
        .messages
        .borrow()
        .iter()
        .find(|r| r.text == "Yo voy, llevo hielo")
        .cloned()
        .expect("the row shows the new text");
    assert!(row.time.starts_with("edited"), "{}", row.time);
    assert!(rig.hub.pending.is_empty(), "the answer cleared the request");
    rig.finish();
}

#[test]
fn switching_chats_or_esc_ends_an_edit() {
    let mut rig = Rig::demo();
    rig.hub.open_chat(String::from("group-asado"));
    rig.settle();
    rig.hub.edit_last();
    rig.hub.cancel_edit();
    assert_eq!(rig.hub.editing_text, "");
    rig.hub.edit_last();
    rig.hub.open_chat(DEMO_EXAMPLE_CHAT.to_owned());
    assert_eq!(
        rig.hub.editing_text, "",
        "the edit stays behind with its chat"
    );
    rig.settle();
    assert!(rig.hub.editing.is_none());
    rig.finish();
}

#[test]
fn scrolling_up_pages_through_all_300_messages_one_request_at_a_time() {
    let mut rig = Rig::demo();
    rig.hub.open_chat(DEMO_EXAMPLE_CHAT.to_owned());
    rig.settle();
    let mut pages = 0;
    while rig.hub.has_older {
        rig.hub.load_older();
        assert!(rig.hub.loading_older);
        let before = rig.hub.next_request;
        rig.hub.load_older();
        assert_eq!(
            rig.hub.next_request, before,
            "no second request while loading"
        );
        rig.settle();
        assert!(!rig.hub.loading_older);
        pages += 1;
        assert!(pages < 10, "paging never ends");
    }
    assert_eq!(pages, 5);
    assert_eq!(rig.models.message_count(), 300);
    let ids: std::collections::HashSet<String> = rig
        .models
        .messages
        .borrow()
        .iter()
        .map(|r| r.key.clone())
        .collect();
    assert_eq!(ids.len(), 300, "no duplicates");
    rig.finish();
}

#[test]
fn group_chats_name_their_senders() {
    let mut rig = Rig::demo();
    rig.hub.open_chat("group-asado".to_owned());
    rig.settle();
    assert_eq!(rig.hub.current_chat_kind, "group");
    let rows = rig.models.messages.borrow().clone();
    let newest = rows.first().unwrap();
    assert_eq!(
        (newest.sender.as_str(), newest.show_sender),
        ("Lucía", true)
    );
    assert!(rows.iter().filter(|r| r.mine).all(|r| !r.show_sender));
    rig.finish();
}

#[test]
fn a_stale_answer_for_the_previous_chat_is_dropped() {
    let mut rig = Rig::demo();
    rig.hub.open_chat(DEMO_EXAMPLE_CHAT.to_owned());
    rig.hub.open_chat("chat-martin".to_owned());
    rig.settle();
    assert_eq!(rig.hub.current_chat_title, "Martín");
    assert_eq!(
        rig.models.message_count(),
        5,
        "Martín's five, not Ana's fifty"
    );
    rig.finish();
}

#[test]
fn a_sent_message_shows_at_once_then_as_stored() {
    let mut rig = Rig::demo();
    rig.hub.open_chat("chat-martin".to_owned());
    rig.settle();
    assert!(rig.hub.send_text("  Dale, nos vemos\n".to_owned()));
    let echo = rig.models.newest();
    assert_eq!(
        (echo.text.as_str(), echo.status.as_str()),
        ("Dale, nos vemos", "sending")
    );
    assert!(echo.mine);
    rig.settle();
    let stored = rig.models.newest();
    assert_eq!(stored.status, "sent");
    assert!(!stored.key.starts_with("local-"), "{}", stored.key);
    assert_eq!(rig.models.message_count(), 6);
    // The chat list row follows (Martín was already on top).
    let row = rig.models.chats.borrow()[0].clone();
    assert_eq!(
        (row.title.as_str(), row.preview.as_str()),
        ("Martín", "Dale, nos vemos")
    );
    rig.finish();
}

#[test]
fn send_text_refuses_what_it_cannot_send() {
    let mut rig = Rig::demo();
    assert!(!rig.hub.send_text("hola".to_owned()), "no chat open");
    rig.hub.open_chat("chat-martin".to_owned());
    rig.settle();
    assert!(!rig.hub.send_text(" \n\t".to_owned()));
    assert!(!rig.hub.send_text("a".repeat(TEXT_MAX_CHARS + 1)));
    assert!(
        rig.hub.last_error.contains("too long"),
        "{}",
        rig.hub.last_error
    );
    assert_eq!(rig.models.message_count(), 5);
    rig.finish();
}

#[test]
fn a_failed_send_is_marked_failed() {
    let mut rig = Rig::demo();
    rig.hub.open_chat("chat-martin".to_owned());
    rig.settle();
    assert!(rig.hub.send_text("hola".to_owned()));
    let request = RequestId(rig.hub.next_request - 1);
    // Drop the real answer and fail the request instead.
    rig.hub.pending.retain(|id, _| *id == request);
    rig.hub.apply_events(vec![Event::Error {
        request_id: Some(request),
        code: ErrorCode::Backend,
        message: "no network".into(),
    }]);
    assert_eq!(rig.models.newest().status, "failed");
    assert_eq!(rig.hub.last_error, "no network");
    rig.finish();
}

#[test]
fn opening_a_chat_marks_it_read_and_the_badge_follows_chat_updated() {
    let mut rig = Rig::demo();
    assert_eq!(rig.badge("chat-martin"), (2, "2".into()));
    rig.hub.set_viewing(false);
    rig.hub.open_chat("chat-martin".to_owned());
    rig.settle();
    assert!(rig.marks_pending().is_empty(), "not on screen: not marked");
    assert_eq!(rig.marked("chat-martin"), None);

    rig.hub.set_viewing(true);
    assert_eq!(
        rig.marks_pending(),
        [("chat-martin".into(), "chat-martin-0004".into())],
        "marked up to the newest message"
    );
    assert_eq!(
        rig.badge("chat-martin"),
        (2, "2".into()),
        "never cleared before the core says so"
    );
    rig.settle();
    assert_eq!(rig.badge("chat-martin"), (0, String::new()));
    assert!(rig.hub.pending.is_empty(), "marked_read clears it");
    assert_eq!(rig.hub.last_error, "");

    // Nothing new: the same mark is not sent again.
    rig.hub.set_viewing(false);
    rig.hub.set_viewing(true);
    assert!(rig.marks_pending().is_empty());
    rig.finish();
}

#[test]
fn opening_a_chat_while_viewing_marks_it_once_its_newest_are_on_screen() {
    let mut rig = Rig::demo();
    rig.hub.set_viewing(true);
    rig.hub.open_chat("group-asado".to_owned());
    assert!(rig.marks_pending().is_empty(), "no messages loaded yet");
    rig.settle();
    assert!(
        rig.marks_pending().is_empty(),
        "it opens at the unread line, not at the newest"
    );
    // QML reports the newest on screen once it has scrolled there.
    rig.hub.set_viewing(true);
    rig.settle();
    assert_eq!(rig.badge("group-asado"), (0, String::new()));
    assert!(rig.marked("group-asado").is_some());
    rig.finish();
}

#[test]
fn a_chat_with_nothing_unread_is_not_marked() {
    let mut rig = Rig::demo();
    rig.hub.set_viewing(true);
    rig.hub.open_chat("chat-sofia".to_owned());
    rig.settle();
    assert_eq!(rig.marked("chat-sofia"), None);
    rig.finish();
}

#[test]
fn a_reply_is_marked_read_only_while_the_newest_messages_are_on_screen() {
    // The live demo: Martín replies 3 s after each send.
    let mut rig = rig(FakeBackend::demo, None);
    rig.hub.refresh();
    rig.settle();
    rig.hub.set_viewing(true);
    rig.hub.open_chat("chat-martin".to_owned());
    rig.settle();
    // Opened at the unread line; then scrolled down to the newest.
    rig.hub.set_viewing(true);
    rig.settle();
    assert_eq!(rig.badge("chat-martin").0, 0);

    // Scrolled up, or the window inactive: QML reports both as not viewing.
    rig.hub.set_viewing(false);
    assert!(rig.hub.send_text("¿venís?".to_owned()));
    rig.pump_for(Duration::from_millis(3_500));
    let reply = rig.models.newest();
    assert!(!reply.mine, "Martín replied");
    assert_eq!(rig.badge("chat-martin"), (1, "1".into()), "left unread");
    assert_ne!(
        rig.marked("chat-martin").as_deref(),
        Some(reply.key.as_str())
    );

    // Back at the bottom of the active window: marked.
    rig.hub.set_viewing(true);
    rig.settle();
    assert_eq!(rig.badge("chat-martin").0, 0);
    assert_eq!(rig.marked("chat-martin"), Some(reply.key));

    // Viewing while the reply comes in: marked as it arrives.
    assert!(rig.hub.send_text("dale".to_owned()));
    rig.pump_for(Duration::from_millis(3_500));
    let reply = rig.models.newest();
    assert!(!reply.mine);
    assert_eq!(rig.marked("chat-martin"), Some(reply.key));
    assert_eq!(rig.badge("chat-martin").0, 0);
    assert_eq!(rig.hub.last_error, "");
    rig.finish();
}

#[test]
fn not_found_is_quiet() {
    let mut rig = Rig::demo();
    rig.hub.set_viewing(true);
    rig.hub.open_chat("chat-martin".to_owned());
    rig.settle();
    // A message the demo backend does not know: the core answers not_found.
    rig.hub.apply_events(vec![Event::MessageAdded {
        account: Rig::account(),
        message: incoming("x-1", "chat-martin"),
    }]);
    assert_eq!(rig.marks_pending(), [("chat-martin".into(), "x-1".into())]);
    rig.settle();
    assert!(rig.hub.pending.is_empty(), "not_found clears it");
    assert_eq!(rig.hub.last_error, "", "no toast");
    rig.finish();
}

#[test]
fn unsupported_is_quiet_and_not_asked_again() {
    let mut rig = Rig::demo();
    rig.hub.open_chat("chat-martin".to_owned());
    rig.settle();
    rig.hub.set_viewing(true);
    let request = rig.mark_request();
    // Answer as presage did before it could mark chats read.
    rig.hub.pending.retain(|id, _| *id == request);
    rig.hub.apply_events(vec![Event::Error {
        request_id: Some(request),
        code: ErrorCode::Unsupported,
        message: "not yet".into(),
    }]);
    assert!(rig.hub.pending.is_empty());
    assert_eq!(rig.hub.last_error, "", "no toast");
    rig.hub.apply_events(vec![Event::MessageAdded {
        account: Rig::account(),
        message: incoming("x-1", "chat-martin"),
    }]);
    assert!(rig.marks_pending().is_empty(), "not asked again");
    rig.finish();
}

#[test]
fn other_mark_read_failures_show_and_are_tried_again() {
    let mut rig = Rig::demo();
    rig.hub.open_chat("chat-martin".to_owned());
    rig.settle();
    rig.hub.set_viewing(true);
    let request = rig.mark_request();
    rig.hub.pending.retain(|id, _| *id == request);
    rig.hub.apply_events(vec![Event::Error {
        request_id: Some(request),
        code: ErrorCode::Backend,
        message: "no network".into(),
    }]);
    assert_eq!(rig.hub.last_error, "no network");
    assert_eq!(rig.marked("chat-martin"), None, "forgotten, to try again");
    rig.hub.set_viewing(false);
    rig.hub.set_viewing(true);
    assert_eq!(rig.marks_pending().len(), 1, "tried again");
    rig.finish();
}

#[test]
fn a_send_the_allow_list_refuses_says_so_and_is_marked_not_sent() {
    let mut rig = Rig::on_staging("");
    assert_eq!(rig.hub.server, "staging");
    rig.hub.open_chat("chat-martin".to_owned());
    rig.settle();
    assert!(rig.hub.send_text("hola".to_owned()));
    rig.settle();
    let refused = rig.models.newest();
    assert!(refused.mine);
    assert_eq!(refused.status, "failed", "the bubble shows it was not sent");
    assert!(
        refused.key.starts_with("local-"),
        "never stored: {}",
        refused.key
    );
    assert_eq!(
        rig.hub.last_error,
        "Not sent: this chat isn't on the send allow-list (LUNFA_SEND_ALLOW_LIST)."
    );
    assert!(rig.hub.pending.is_empty());
    // The chat list did not move: nothing was sent.
    let row = rig.models.chats.borrow()[0].clone();
    assert_eq!(row.preview, "Si hay, llevo el vino 🍷");
    rig.finish();
}

#[test]
fn a_chat_on_the_allow_list_sends_as_usual() {
    let mut rig = Rig::on_staging("note-to-self, chat-martin");
    rig.hub.open_chat("chat-martin".to_owned());
    rig.settle();
    assert!(rig.hub.send_text("hola".to_owned()));
    rig.settle();
    assert_eq!(rig.models.newest().status, "sent");
    assert_eq!(rig.hub.last_error, "");
    rig.finish();
}

#[test]
fn other_send_failures_keep_the_core_s_words() {
    assert_eq!(
        events::send_failure_text(ErrorCode::Backend, "no network".into()),
        "no network"
    );
    assert_eq!(
        events::send_failure_text(
            ErrorCode::NotAllowed,
            "x is not on the send allow-list; add it with --allow-send".into()
        ),
        "Not sent: this chat isn't on the send allow-list (LUNFA_SEND_ALLOW_LIST)."
    );
    assert_eq!(
        events::send_failure_text(ErrorCode::NotAllowed, lunfa_core::UNLINKED.into()),
        "Not sent: this computer was unlinked from your phone. Link it again to send."
    );
    assert_eq!(
        events::send_failure_text(ErrorCode::NotAllowed, "they blocked you".into()),
        "Not sent: they blocked you",
        "a chat closed to sends keeps the core's reason"
    );
}

#[test]
fn a_chat_reopens_where_it_was_left() {
    let mut rig = Rig::demo();
    rig.hub.open_chat("chat-ana".to_owned());
    rig.settle();
    rig.hub.set_scroll_anchor("chat-ana-0275".to_owned(), 12);
    rig.hub.open_chat("chat-martin".to_owned());
    rig.hub.set_scroll_anchor(String::new(), 0);
    rig.settle();
    rig.hub.open_chat("chat-ana".to_owned());
    assert_eq!(
        rig.hub.restore_scroll,
        Some((MessageId::try_from("chat-ana-0275").unwrap(), 12)),
        "waits for the page"
    );
    rig.settle();
    assert_eq!(rig.hub.restore_scroll, None, "used once the page arrived");
    // At the bottom: nothing to go back to.
    rig.hub.set_scroll_anchor(String::new(), 0);
    rig.hub.open_chat("chat-martin".to_owned());
    rig.hub.open_chat("chat-ana".to_owned());
    assert_eq!(rig.hub.restore_scroll, None);
    rig.settle();
    rig.finish();
}

#[test]
fn each_chat_keeps_its_draft() {
    let mut rig = Rig::demo();
    rig.hub.open_chat("chat-martin".to_owned());
    rig.hub.set_draft("hola, llev".to_owned(), 7);
    rig.hub.open_chat("chat-sofia".to_owned());
    // QML clears the field on a switch; that's no draft for the new chat.
    rig.hub.set_draft(String::new(), 0);
    rig.hub.open_chat("chat-martin".to_owned());
    assert_eq!(
        rig.hub
            .drafts
            .get(&ChatId::try_from("chat-martin").unwrap()),
        Some(&("hola, llev".to_owned(), 7))
    );
    assert!(
        !rig.hub
            .drafts
            .contains_key(&ChatId::try_from("chat-sofia").unwrap())
    );
    rig.settle();
    rig.finish();
}

#[test]
fn pushed_messages_reach_only_the_open_chat() {
    let mut rig = Rig::demo();
    rig.hub.open_chat("chat-martin".to_owned());
    rig.settle();
    let incoming = |id: &str, chat: &str| Message {
        id: MessageId::try_from(id).unwrap(),
        chat: ChatId::try_from(chat).unwrap(),
        from_me: false,
        sender_name: Some("Martín".into()),
        text: "¿y?".into(),
        sent_at_ms: crate::format::tests::NOW,
        status: None,
        attachments: Vec::new(),
        extras: lunfa_core::MessageExtras::default(),
    };
    rig.hub.apply_events(vec![
        Event::MessageAdded {
            account: Rig::account(),
            message: incoming("x-1", "chat-martin"),
        },
        Event::MessageAdded {
            account: Rig::account(),
            message: incoming("x-2", DEMO_EXAMPLE_CHAT),
        },
    ]);
    assert_eq!(rig.models.message_count(), 6);
    assert_eq!(rig.models.newest().key, "x-1");
    rig.finish();
}

#[test]
fn a_chat_with_unread_messages_opens_at_the_unread_line_and_waits_to_be_read() {
    let mut rig = Rig::demo();
    rig.hub.set_viewing(true);
    assert_eq!(rig.badge("chat-martin").0, 2);
    rig.hub.open_chat("chat-martin".to_owned());
    rig.settle();
    let lines: Vec<(usize, String)> = rig
        .models
        .messages
        .borrow()
        .iter()
        .enumerate()
        .filter(|(_, r)| !r.unread.is_empty())
        .map(|(i, r)| (i, r.unread.clone()))
        .collect();
    assert_eq!(lines, [(1, String::from("2 unread messages"))]);
    assert_eq!(rig.hub.timeline.unread_row(), Some(1));
    assert!(
        rig.marks_pending().is_empty() && rig.marked("chat-martin").is_none(),
        "not read until the person scrolls down"
    );
    // QML reports the bottom on screen: now it's read.
    rig.hub.set_viewing(true);
    rig.settle();
    assert_eq!(rig.badge("chat-martin").0, 0);
    rig.finish();
}

#[test]
fn drafts_and_places_are_saved_on_a_switch_and_read_back_on_the_next_start() {
    let mut rig = Rig::demo();
    let martin = ChatId::try_from("chat-martin").unwrap();
    let ana = ChatId::try_from("chat-ana").unwrap();
    rig.hub.open_chat("chat-ana".to_owned());
    rig.settle();
    rig.hub.set_scroll_anchor("chat-ana-0275".to_owned(), -40);
    rig.hub.open_chat("chat-martin".to_owned());
    rig.hub.set_draft("hola, llev".to_owned(), 7);
    rig.hub.set_draft("hola, llevo".to_owned(), 8);
    rig.settle();
    // Typing alone doesn't write to the database...
    rig.hub.list_chats(Rig::account());
    rig.settle();
    assert_eq!(
        rig.hub.chats.get(&martin).and_then(|c| c.draft.clone()),
        None
    );
    // ...leaving the chat (or the window) does, with the latest text.
    rig.hub.set_viewing(false);
    rig.settle();
    rig.hub.list_chats(Rig::account());
    rig.settle();
    assert_eq!(
        rig.hub.chats.get(&martin).and_then(|c| c.draft.clone()),
        Some("hola, llevo".to_owned())
    );
    assert_eq!(
        rig.hub
            .chats
            .get(&ana)
            .and_then(|c| c.scroll_anchor.clone()),
        Some((MessageId::try_from("chat-ana-0275").unwrap(), -40))
    );
    // The next start: the saved draft and place come back with the chat list.
    let summaries: Vec<_> = [&martin, &ana]
        .iter()
        .filter_map(|c| rig.hub.chats.get(c).cloned())
        .collect();
    rig.hub.drafts.clear();
    rig.hub.scroll_anchors.clear();
    rig.hub.chat_state_loaded.clear();
    rig.hub.load_chat_state(&Rig::account(), &summaries);
    assert_eq!(
        rig.hub.drafts.get(&martin),
        Some(&("hola, llevo".to_owned(), 11)),
        "the cursor goes to the end"
    );
    rig.hub.open_chat("chat-ana".to_owned());
    assert_eq!(
        rig.hub.restore_scroll,
        Some((MessageId::try_from("chat-ana-0275").unwrap(), -40))
    );
    // A cleared draft is saved as cleared.
    rig.hub.open_chat("chat-martin".to_owned());
    rig.hub.set_draft(String::new(), 0);
    rig.hub.open_chat("chat-ana".to_owned());
    rig.settle();
    rig.hub.list_chats(Rig::account());
    rig.settle();
    assert_eq!(
        rig.hub.chats.get(&martin).and_then(|c| c.draft.clone()),
        None
    );
    rig.finish();
}

#[test]
fn the_down_button_shows_the_open_chats_unread_count_until_it_is_read() {
    let mut rig = Rig::demo();
    rig.hub.open_chat("chat-martin".to_owned());
    rig.settle();
    assert_eq!(rig.hub.current_chat_badge, "2");
    assert!(!rig.hub.current_chat_muted);
    // Scrolled down to the newest: read, and the badge goes.
    rig.hub.set_viewing(true);
    rig.settle();
    assert_eq!(rig.hub.current_chat_badge, "");
    // No chat open: nothing.
    rig.hub.close_chat();
    assert_eq!(rig.hub.current_chat_badge, "");
    rig.finish();
}

/// A backend that can't keep drafts or scroll places says so on every save: nothing the
/// person can act on, so the error bar stays clear.
#[test]
fn a_draft_or_scroll_place_that_isnt_saved_stays_out_of_the_error_bar() {
    let mut rig = Rig::on_staging("");
    rig.hub.open_chat(DEMO_EXAMPLE_CHAT.to_owned());
    rig.settle();
    rig.hub.set_draft("hola, llev".to_owned(), 7);
    rig.hub
        .set_scroll_anchor(lunfa_core::DEMO_EXAMPLE_MESSAGE.to_owned(), 12);
    rig.hub.set_viewing(false);
    rig.settle();
    assert_eq!(rig.hub.last_error, "");
    assert!(
        !rig.hub
            .pending
            .values()
            .any(|p| matches!(p, Pending::ChatState { .. })),
        "answered"
    );
    rig.finish();
}
