use super::*;

#[test]
fn nothing_notifies_before_the_queue_is_drained() {
    let mut rig = rig(FakeBackend::demo_static, None);
    // By hand, before the core's own events: the account is known, `ready` is not.
    rig.hub.apply_events(vec![Event::Accounts {
        request_id: RequestId(999),
        accounts: vec![AccountSummary {
            id: Rig::account(),
            name: None,
            problem: None,
        }],
    }]);
    rig.arrive(from("n-1", "chat-martin", "Martín", "backlog"));
    assert_eq!(rig.take_notes(), Vec::new(), "still draining");
    rig.hub.apply_events(vec![Event::StartupState {
        request_id: None,
        state: StartupState::DrainQueue,
        account: None,
        elapsed_ms: 0,
        failure: None,
    }]);
    rig.arrive(from("n-2", "chat-martin", "Martín", "backlog"));
    assert_eq!(rig.take_notes(), Vec::new(), "still draining");
    rig.hub.apply_events(vec![Event::StartupState {
        request_id: None,
        state: StartupState::Ready,
        account: None,
        elapsed_ms: 0,
        failure: None,
    }]);
    rig.arrive(from("n-3", "chat-martin", "Martín", "¿venís?"));
    assert_eq!(rig.take_shown(), [("Martín".into(), "¿venís?".into())]);
    rig.finish();
}

#[test]
fn a_reconnect_shows_in_the_header_and_its_backlog_does_not_notify() {
    let mut rig = rig(FakeBackend::demo_static, None);
    rig.hub.apply_events(vec![
        Event::Accounts {
            request_id: RequestId(999),
            accounts: vec![AccountSummary {
                id: Rig::account(),
                name: None,
                problem: None,
            }],
        },
        Event::StartupState {
            request_id: None,
            state: StartupState::Ready,
            account: None,
            elapsed_ms: 0,
            failure: None,
        },
    ]);
    assert_eq!(rig.hub.connection, "");
    let connection = |state| Event::ConnectionState {
        request_id: None,
        account: Rig::account(),
        state,
    };
    rig.hub
        .apply_events(vec![connection(ConnectionState::Offline)]);
    assert_eq!(rig.hub.connection, "offline");
    rig.hub
        .apply_events(vec![connection(ConnectionState::Connecting)]);
    assert_eq!(rig.hub.connection, "connecting");
    rig.hub
        .apply_events(vec![connection(ConnectionState::CatchingUp)]);
    assert_eq!(rig.hub.connection, "catching_up");
    rig.arrive(from("r-1", "chat-martin", "Martín", "backlog"));
    assert_eq!(rig.take_notes(), Vec::new(), "the reconnect's backlog");
    rig.hub
        .apply_events(vec![connection(ConnectionState::Connected)]);
    assert_eq!(rig.hub.connection, "");
    rig.arrive(from("r-2", "chat-martin", "Martín", "¿venís?"));
    assert_eq!(rig.take_shown(), [("Martín".into(), "¿venís?".into())]);
    // Another account's connection isn't this window's.
    rig.hub.apply_events(vec![Event::ConnectionState {
        request_id: None,
        account: AccountId::try_from("someone-else").unwrap(),
        state: ConnectionState::Offline,
    }]);
    assert_eq!(rig.hub.connection, "");
    rig.finish();
}

#[test]
fn messages_notify_unless_ours_or_on_screen() {
    let mut rig = Rig::demo();
    assert!(rig.hub.notifications.live(), "the demo core reported ready");
    rig.hub.open_chat("chat-martin".to_owned());
    rig.settle();
    rig.take_notes();

    // Ours (sent from the phone, say): never.
    let mine = Message {
        from_me: true,
        sender_name: None,
        ..incoming("n-1", "group-asado")
    };
    rig.arrive(mine);
    assert_eq!(rig.take_notes(), Vec::new());

    // The open chat while it's on screen: no; scrolled up or the window inactive: yes.
    rig.hub.set_viewing(true);
    rig.arrive(from("n-2", "chat-martin", "Martín", "uno"));
    assert_eq!(rig.take_shown(), Vec::<(String, String)>::new());
    rig.hub.set_viewing(false);
    rig.arrive(from("n-3", "chat-martin", "Martín", "dos"));
    assert_eq!(rig.take_shown(), [("Martín".into(), "dos".into())]);

    // Another chat: yes, titled from the chat list, with the sender in groups.
    rig.hub.set_viewing(true);
    rig.arrive(from("n-4", "group-asado", "Lucía", "Llevo el vino"));
    assert_eq!(
        rig.take_shown(),
        [("Asado del domingo".into(), "Lucía: Llevo el vino".into())]
    );
    rig.finish();
}

#[test]
fn reading_the_chat_closes_its_notification() {
    let mut rig = Rig::demo();
    rig.arrive(from("n-1", "chat-martin", "Martín", "uno"));
    rig.arrive(from("n-2", "chat-martin", "Martín", "dos"));
    assert_eq!(
        rig.take_shown(),
        [
            ("Martín".into(), "uno".into()),
            ("Martín (2)".into(), "dos".into())
        ]
    );
    // Read here: open it on screen; the core marks it read and sends unread 0.
    rig.hub.set_viewing(true);
    rig.hub.open_chat("chat-martin".to_owned());
    rig.settle();
    // It opens at the unread line; scrolled down to the newest, QML reports viewing.
    rig.hub.set_viewing(true);
    rig.settle();
    assert_eq!(rig.badge("chat-martin"), (0, String::new()));
    let martin = ChatId::try_from("chat-martin").unwrap();
    assert_eq!(
        rig.take_notes(),
        [NotifyOp::Close(Group::Chat(Rig::account(), martin))]
    );
    rig.finish();
}

#[test]
fn clicking_a_notification_opens_its_chat_and_restarts_the_count() {
    let mut rig = Rig::demo();
    rig.arrive(from("n-1", "group-asado", "Lucía", "uno"));
    let asado = Group::Chat(Rig::account(), ChatId::try_from("group-asado").unwrap());
    rig.take_notes();
    rig.hub.notification_activated(&asado);
    assert_eq!(rig.hub.current_chat_title, "Asado del domingo");
    assert_eq!(rig.take_notes(), [NotifyOp::Close(asado.clone())]);
    rig.settle();
    rig.take_notes();
    rig.arrive(from("n-2", "group-asado", "Lucía", "dos"));
    assert_eq!(
        rig.take_shown(),
        [("Asado del domingo".into(), "Lucía: dos".into())],
        "not (2): the clicked one is gone"
    );
    rig.finish();
}

#[test]
fn the_privacy_level_changes_the_text_and_is_saved() {
    let mut rig = Rig::demo();
    let saved = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::clone(&saved);
    rig.hub.on_settings_changed(Box::new(move |change| {
        if let Change::Prefs(p) = change {
            log.borrow_mut().push(p.privacy);
        }
    }));
    assert_eq!(rig.hub.notification_privacy, "name_and_message");
    rig.arrive(from("n-1", "chat-martin", "Martín", "secreto"));
    rig.take_notes();

    rig.hub.set_notification_privacy("name_only".into());
    assert_eq!(rig.hub.notification_privacy, "name_only");
    let martin = ChatId::try_from("chat-martin").unwrap();
    assert_eq!(
        rig.take_notes(),
        [NotifyOp::Close(Group::Chat(Rig::account(), martin))],
        "the old text goes"
    );
    rig.arrive(from("n-2", "chat-martin", "Martín", "secreto"));
    assert_eq!(rig.take_shown(), [("Martín".into(), "New message".into())]);

    rig.hub.set_notification_privacy("nothing".into());
    rig.take_notes();
    rig.arrive(from("n-3", "chat-martin", "Martín", "secreto"));
    assert_eq!(rig.take_shown(), [("Lunfa".into(), "New message".into())]);

    rig.hub.set_notification_privacy("loud".into());
    rig.hub.set_notification_privacy("nothing".into());
    assert_eq!(rig.hub.notification_privacy, "nothing");
    assert_eq!(
        *saved.borrow(),
        [Privacy::NameOnly, Privacy::Nothing],
        "saved once per real change"
    );
    rig.finish();
}

#[test]
fn notifications_can_be_turned_off_and_the_switches_are_saved() {
    let mut rig = Rig::demo();
    let saved = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::clone(&saved);
    rig.hub.on_settings_changed(Box::new(move |change| {
        if let Change::Prefs(p) = change {
            log.borrow_mut().push(p);
        }
    }));
    assert!(rig.hub.notifications_enabled);
    assert!(
        !rig.hub.draw_attention,
        "off by default, as in Signal Desktop"
    );
    rig.arrive(from("n-1", "chat-martin", "Martín", "uno"));
    rig.take_notes();

    rig.hub.set_notifications_enabled(false);
    rig.hub.set_notifications_enabled(false);
    assert!(!rig.hub.notifications_enabled);
    let martin = ChatId::try_from("chat-martin").unwrap();
    assert_eq!(
        rig.take_notes(),
        [NotifyOp::Close(Group::Chat(Rig::account(), martin))],
        "what was shown goes"
    );
    rig.arrive(from("n-2", "chat-martin", "Martín", "dos"));
    assert_eq!(rig.take_notes(), [], "nothing new shows");

    rig.hub.set_draw_attention(true);
    rig.arrive(from("n-2b", "chat-martin", "Martín", "dos y medio"));
    assert_eq!(
        rig.take_notes(),
        [],
        "attention alone shows no notification"
    );
    rig.hub.set_notifications_enabled(true);
    rig.arrive(from("n-3", "chat-martin", "Martín", "tres"));
    assert_eq!(rig.take_shown(), [("Martín".into(), "tres".into())]);
    let on = Prefs {
        draw_attention: true,
        ..Prefs::default()
    };
    assert_eq!(
        *saved.borrow(),
        [
            Prefs {
                enabled: false,
                ..Prefs::default()
            },
            Prefs {
                enabled: false,
                ..on
            },
            on
        ],
        "saved once per real change"
    );
    rig.finish();
}

#[test]
fn the_badge_can_count_chats_and_the_choice_is_saved() {
    let mut rig = Rig::demo();
    let saved = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::clone(&saved);
    rig.hub.on_settings_changed(Box::new(move |change| {
        if let Change::Prefs(p) = change {
            log.borrow_mut().push(p.badge);
        }
    }));
    assert_eq!(rig.hub.badge_count, "messages", "Signal Desktop's default");
    let rows = rig.models.chats.borrow().clone();
    let messages: i32 = rows.iter().map(|r| r.unread).sum();
    let chats = i32::try_from(rows.iter().filter(|r| r.unread > 0).count()).unwrap();
    assert!(messages > chats, "the demo has a chat with several unread");
    rig.hub.set_badge_count("chats".into());
    assert_eq!(rig.hub.badge_count, "chats");
    assert_eq!(rig.hub.unread_total, chats);
    assert_eq!(
        rig.hub.tray_icon,
        crate::tray::icon_file(u32::try_from(chats).unwrap())
    );
    rig.hub.set_badge_count("muted".into());
    rig.hub.set_badge_count("chats".into());
    rig.hub.set_badge_count("messages".into());
    assert_eq!(rig.hub.unread_total, messages);
    assert_eq!(
        *saved.borrow(),
        [BadgeCount::Chats, BadgeCount::Messages],
        "saved once per real change"
    );
    rig.finish();
}

#[test]
fn the_sound_switch_reaches_the_notifications_and_is_saved() {
    let mut rig = Rig::demo();
    let saved = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::clone(&saved);
    rig.hub.on_settings_changed(Box::new(move |change| {
        if let Change::Prefs(p) = change {
            log.borrow_mut().push(p.sound);
        }
    }));
    assert!(!rig.hub.notification_sound, "off, as in Signal Desktop");
    assert!(
        !rig.hub.sound_available,
        "the test notifier can't play sounds"
    );
    let sounds = |rig: &Rig| -> Vec<bool> {
        rig.take_notes()
            .into_iter()
            .filter_map(|op| match op {
                NotifyOp::Show(t) => Some(t.sound),
                NotifyOp::Close(_) => None,
            })
            .collect()
    };
    rig.arrive(from("n-1", "chat-martin", "Martín", "uno"));
    assert_eq!(sounds(&rig), [false]);
    rig.hub.set_notification_sound(true);
    rig.hub.set_notification_sound(true);
    rig.arrive(from("n-2", "chat-martin", "Martín", "dos"));
    assert_eq!(sounds(&rig), [true]);
    assert_eq!(*saved.borrow(), [true]);
    rig.finish();
}

#[test]
fn the_sound_switch_shows_only_with_a_notifier_that_controls_sound() {
    #[derive(Debug)]
    struct Loud;
    impl Notifier for Loud {
        fn apply(&self, _ops: Vec<NotifyOp>) {}
        fn controls_sound(&self) -> bool {
            true
        }
    }
    let mut rig = Rig::demo();
    rig.hub.set_notifier(Box::new(Loud));
    assert!(rig.hub.sound_available);
    rig.hub.set_notifier(Box::new(NoNotifier));
    assert!(!rig.hub.sound_available);
    rig.finish();
}

/// One of our messages in `chat`, with these reactions: (who, emoji, minutes after start).
fn ours_with(chat: &str, text: &str, reactions: &[(Option<&str>, &str, u64)]) -> Message {
    let mut message = Message {
        from_me: true,
        sender_name: None,
        text: text.into(),
        ..incoming("r-1", chat)
    };
    message.extras.reactions = reactions
        .iter()
        .map(|(who, emoji, minutes)| lunfa_core::Reaction {
            emoji: (*emoji).to_owned(),
            from_me: who.is_none(),
            sender_name: who.map(str::to_owned),
            sent_at_ms: crate::format::tests::NOW + minutes * 60_000,
        })
        .collect();
    message
}

fn update(rig: &mut Rig, message: Message) {
    rig.hub.apply_events(vec![Event::MessageUpdated {
        account: Rig::account(),
        message,
    }]);
}

#[test]
fn a_reaction_to_our_message_notifies_once() {
    let mut rig = Rig::demo();
    rig.take_notes();
    let heart = ours_with("chat-martin", "hola", &[(Some("Martín"), "❤️", 1)]);
    update(&mut rig, heart.clone());
    assert_eq!(
        rig.take_shown(),
        [("Martín".into(), "Reacted ❤️ to: hola".into())]
    );
    // The same reaction in the message's next update (a receipt, say): not again.
    update(&mut rig, heart);
    assert_eq!(rig.take_shown(), Vec::<(String, String)>::new());
    // In a group, the sender's name leads.
    update(
        &mut rig,
        ours_with("group-asado", "", &[(Some("Lucía"), "👍", 2)]),
    );
    assert_eq!(
        rig.take_shown(),
        [(
            "Asado del domingo".into(),
            "Lucía: Reacted 👍 to your message".into()
        )]
    );
    rig.finish();
}

#[test]
fn only_new_reactions_from_others_to_our_messages_notify() {
    let mut rig = Rig::demo();
    rig.take_notes();
    // Ours, from the phone.
    update(&mut rig, ours_with("chat-martin", "a", &[(None, "😂", 1)]));
    // From before this run started: the phone showed it already.
    let mut old = ours_with("chat-martin", "b", &[(Some("Martín"), "😮", 0)]);
    old.extras.reactions[0].sent_at_ms = crate::format::tests::NOW - 60_000;
    update(&mut rig, old);
    // On someone else's message.
    let mut theirs = incoming("t-1", "chat-martin");
    theirs.extras = ours_with("chat-martin", "", &[(Some("Ana"), "🔥", 1)]).extras;
    update(&mut rig, theirs);
    assert_eq!(rig.take_shown(), Vec::<(String, String)>::new());
    // While the chat is on screen: seen there, and not notified later either.
    rig.hub.open_chat("chat-martin".to_owned());
    rig.settle();
    rig.hub.set_viewing(true);
    rig.take_notes();
    let seen = ours_with("chat-martin", "c", &[(Some("Martín"), "🙏", 3)]);
    update(&mut rig, seen.clone());
    rig.hub.set_viewing(false);
    update(&mut rig, seen);
    assert_eq!(rig.take_shown(), Vec::<(String, String)>::new());
    rig.finish();
}

#[test]
fn reaction_notifications_can_be_turned_off_and_the_switch_is_saved() {
    let mut rig = Rig::demo();
    let saved = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::clone(&saved);
    rig.hub.on_settings_changed(Box::new(move |change| {
        if let Change::Prefs(p) = change {
            log.borrow_mut().push(p.reactions);
        }
    }));
    assert!(rig.hub.reaction_notifications, "on by default");
    rig.hub.set_reaction_notifications(false);
    rig.hub.set_reaction_notifications(false);
    rig.take_notes();
    update(
        &mut rig,
        ours_with("chat-martin", "hola", &[(Some("Martín"), "❤️", 1)]),
    );
    assert_eq!(rig.take_shown(), Vec::<(String, String)>::new());
    assert!(!rig.hub.reaction_notifications);
    assert_eq!(*saved.borrow(), [false]);
    // Messages still notify.
    rig.arrive(from("n-1", "chat-martin", "Martín", "uno"));
    assert_eq!(rig.take_shown(), [("Martín".into(), "uno".into())]);
    rig.finish();
}

/// Mutes `chat` of the shown account, as if from the phone.
fn mute(rig: &mut Rig, chat: &str) {
    let mut summary = rig
        .hub
        .chats
        .get(&ChatId::try_from(chat).unwrap())
        .cloned()
        .unwrap();
    summary.muted_until_ms = Some(u64::MAX);
    rig.hub.apply_events(vec![Event::ChatUpdated {
        account: Rig::account(),
        chat: summary,
    }]);
}

#[test]
fn a_muted_chat_notifies_only_mentions_and_replies_to_us() {
    let mut rig = Rig::demo();
    mute(&mut rig, "group-asado");
    rig.take_notes();
    rig.arrive(from("m-1", "group-asado", "Lucía", "¿quién trae hielo?"));
    assert_eq!(rig.take_shown(), Vec::<(String, String)>::new());
    // A mention of us breaks through (Signal Desktop's default); one of someone else doesn't.
    let mut mention = from("m-2", "group-asado", "Lucía", "\u{fffc} traé hielo");
    mention.extras.mentions = vec![lunfa_core::Mention {
        start: 0,
        length: 1,
        name: "Vos".into(),
        is_me: true,
        recipient: None,
    }];
    let mut other = mention.clone();
    other.id = MessageId::try_from("m-3").unwrap();
    other.extras.mentions[0].is_me = false;
    rig.arrive(other);
    rig.arrive(mention);
    assert_eq!(
        rig.take_shown(),
        [(
            "Asado del domingo".into(),
            "Lucía: \u{fffc} traé hielo".into()
        )]
    );
    // So does a reply to one of our messages.
    let mut reply = from("m-4", "group-asado", "Lucía", "dale");
    reply.extras.quote = Some(lunfa_core::Quote {
        message: None,
        from_me: true,
        sender_name: None,
        text: "llevo carbón".into(),
        has_attachments: false,
    });
    rig.arrive(reply);
    assert_eq!(rig.take_shown().len(), 1);
    // Reactions in a muted chat stay quiet.
    update(
        &mut rig,
        ours_with("group-asado", "hola", &[(Some("Lucía"), "❤️", 1)]),
    );
    assert_eq!(rig.take_shown(), Vec::<(String, String)>::new());
    // Other chats notify as before.
    rig.arrive(from("n-1", "chat-martin", "Martín", "uno"));
    assert_eq!(rig.take_shown(), [("Martín".into(), "uno".into())]);
    rig.finish();
}

#[test]
fn the_muted_chat_switches_change_what_notifies_and_counts_and_are_saved() {
    let mut rig = Rig::demo();
    let saved = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::clone(&saved);
    rig.hub.on_settings_changed(Box::new(move |change| {
        if let Change::Prefs(p) = change {
            log.borrow_mut()
                .push((p.muted_in_badge, p.muted_mentions, p.muted_replies));
        }
    }));
    assert!(!rig.hub.muted_in_badge && rig.hub.muted_mentions && rig.hub.muted_replies);
    let before = rig.hub.unread_total;
    let asado = rig
        .hub
        .chats
        .get(&ChatId::try_from("group-asado").unwrap())
        .map(|c| i32::try_from(c.unread_count).unwrap())
        .unwrap();
    assert!(asado > 0, "the demo group has unread messages");
    mute(&mut rig, "group-asado");
    assert_eq!(
        rig.hub.unread_total,
        before - asado,
        "muted: out of the badge"
    );
    rig.hub.set_muted_pref("badge".into(), true);
    assert_eq!(
        rig.hub.unread_total, before,
        "unless the person counts them"
    );
    rig.hub.set_muted_pref("mentions".into(), false);
    rig.hub.set_muted_pref("mentions".into(), false);
    rig.take_notes();
    let mut mention = from("m-1", "group-asado", "Lucía", "\u{fffc} hola");
    mention.extras.mentions = vec![lunfa_core::Mention {
        start: 0,
        length: 1,
        name: "Vos".into(),
        is_me: true,
        recipient: None,
    }];
    rig.arrive(mention);
    assert_eq!(rig.take_shown(), Vec::<(String, String)>::new());
    rig.hub.set_muted_pref("nonsense".into(), true);
    assert_eq!(*saved.borrow(), [(true, true, true), (true, false, true)]);
    rig.finish();
}
