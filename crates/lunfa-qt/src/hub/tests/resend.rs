//! Our texts whose send failed (hub/resend.rs): the core keeps them, failed, under their
//! own id, and Retry sends them again.

use super::*;

const KEPT: &str = "m-kept-failed";

fn open_example() -> Rig {
    let mut rig = Rig::demo();
    rig.hub.open_chat(DEMO_EXAMPLE_CHAT.to_owned());
    rig.settle();
    rig
}

/// The request id of the one send still waiting for its answer.
fn waiting_send(rig: &Rig) -> RequestId {
    let ids: Vec<RequestId> = rig
        .hub
        .pending
        .iter()
        .filter(|(_, p)| matches!(p, Pending::Send { .. }))
        .map(|(id, _)| *id)
        .collect();
    assert_eq!(ids.len(), 1, "one send on its way");
    ids[0]
}

fn kept(text: &str, status: MessageStatus) -> Message {
    kept_as(KEPT, text, status)
}

fn kept_as(id: &str, text: &str, status: MessageStatus) -> Message {
    Message {
        id: MessageId::try_from(id).unwrap(),
        chat: ChatId::try_from(DEMO_EXAMPLE_CHAT).unwrap(),
        from_me: true,
        sender_name: None,
        text: text.into(),
        sent_at_ms: crate::format::tests::NOW,
        status: Some(status),
        attachments: Vec::new(),
        extras: lunfa_core::MessageExtras::default(),
    }
}

fn account() -> AccountId {
    AccountId::try_from(DEMO_ACCOUNT).unwrap()
}

fn rows_with(rig: &Rig, text: &str) -> Vec<MessageRow> {
    rig.models
        .messages
        .borrow()
        .iter()
        .filter(|r| r.text == text)
        .cloned()
        .collect()
}

fn resend_offered(row: &MessageRow) -> bool {
    !row.extras.is_empty()
        && serde_json::from_str::<serde_json::Value>(&row.extras).expect("JSON")["resend"] == true
}

/// The core pushes the kept text, then the error: one row, under the core's id, failed,
/// with Retry, and the error bar says it may have arrived.
fn failed_send(rig: &mut Rig, text: &str, error_first: bool) {
    assert!(rig.hub.send_text(text.to_owned()));
    let request_id = waiting_send(rig);
    let pushed = Event::MessageUpdated {
        account: account(),
        message: kept(text, MessageStatus::Failed),
    };
    let error = Event::Error {
        request_id: Some(request_id),
        code: ErrorCode::MaybeSent,
        message: String::from("the connection dropped while sending"),
    };
    let events = if error_first {
        vec![error, pushed]
    } else {
        vec![pushed, error]
    };
    rig.hub.apply_events(events);
}

#[test]
fn a_failed_text_takes_the_cores_id_and_offers_retry() {
    for error_first in [false, true] {
        let mut rig = open_example();
        failed_send(&mut rig, "¿llegó?", error_first);
        let rows = rows_with(&rig, "¿llegó?");
        assert_eq!(rows.len(), 1, "shown once ({error_first})");
        assert_eq!(rows[0].key, KEPT);
        assert_eq!(rows[0].status, "failed");
        assert!(resend_offered(&rows[0]), "{}", rows[0].extras);
        assert_eq!(
            rig.hub.last_error,
            "This may have arrived. It's safe to send it again."
        );
        rig.finish();
    }
}

/// Two sends of the same text on their way: the kept one pairs with the send that
/// failed, never the other, which then shows sent.
#[test]
fn the_same_text_twice_pairs_with_the_send_that_failed() {
    let mut rig = open_example();
    assert!(rig.hub.send_text(String::from("ok")));
    assert!(rig.hub.send_text(String::from("ok")));
    let mut sends: Vec<(String, RequestId)> = rig
        .hub
        .pending
        .iter()
        .filter_map(|(id, p)| match p {
            Pending::Send { local, .. } => Some((local.as_str().to_owned(), *id)),
            _ => None,
        })
        .collect();
    sends.sort_by_key(|(_, id)| id.0);
    assert_eq!(sends.len(), 2);
    let (first, second) = (sends[0].1, sends[1].1);
    // The second fails first, while the first is still on its way.
    rig.hub.apply_events(vec![
        Event::MessageUpdated {
            account: account(),
            message: kept("ok", MessageStatus::Failed),
        },
        Event::Error {
            request_id: Some(second),
            code: ErrorCode::MaybeSent,
            message: String::from("dropped"),
        },
        Event::MessageSent {
            request_id: first,
            account: account(),
            message: kept_as("m-first-sent", "ok", MessageStatus::Sent),
        },
    ]);
    let mut rows: Vec<(String, String)> = rows_with(&rig, "ok")
        .into_iter()
        .map(|r| (r.key, r.status))
        .collect();
    rows.sort();
    assert_eq!(
        rows,
        [
            (String::from("m-first-sent"), String::from("sent")),
            (String::from(KEPT), String::from("failed")),
        ]
    );
    rig.finish();
}

/// A mention goes as a placeholder in the text, in the echo and in the kept text alike.
#[test]
fn a_text_with_a_mention_pairs_too() {
    let mut rig = Rig::demo();
    rig.hub.open_chat(String::from("group-asado"));
    rig.settle();
    assert_eq!(rig.hub.pick_mention(String::from("chat-ana")), "Ana");
    assert!(rig.hub.send_text(String::from("@Ana ¿llegó?")));
    let request_id = waiting_send(&rig);
    let mut message = kept("\u{FFFC} ¿llegó?", MessageStatus::Failed);
    message.chat = ChatId::try_from("group-asado").unwrap();
    rig.hub.apply_events(vec![
        Event::MessageUpdated {
            account: account(),
            message,
        },
        Event::Error {
            request_id: Some(request_id),
            code: ErrorCode::MaybeSent,
            message: String::from("dropped"),
        },
    ]);
    let rows = rows_with(&rig, "\u{FFFC} ¿llegó?");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].key, KEPT);
    assert_eq!(rows[0].status, "failed");
    rig.finish();
}

#[test]
fn retry_sends_the_kept_text_again_and_shows_it_sent() {
    let mut rig = open_example();
    failed_send(&mut rig, "otra vez", false);
    rig.hub.retry_send(KEPT.to_owned());
    let row = rows_with(&rig, "otra vez").remove(0);
    assert_eq!(row.status, "sending", "on its way again");
    assert!(!resend_offered(&row));
    let ids: Vec<RequestId> = rig
        .hub
        .pending
        .iter()
        .filter(|(_, p)| matches!(p, Pending::Resend(id) if id.as_str() == KEPT))
        .map(|(id, _)| *id)
        .collect();
    assert_eq!(ids.len(), 1, "one retry asked");
    rig.hub.retry_send(KEPT.to_owned());
    assert_eq!(
        rig.hub
            .pending
            .values()
            .filter(|p| matches!(p, Pending::Resend(_)))
            .count(),
        1,
        "a second click asks nothing more"
    );
    rig.hub.apply_events(vec![Event::SendRetried {
        request_id: ids[0],
        account: account(),
        message: kept("otra vez", MessageStatus::Sent),
    }]);
    let rows = rows_with(&rig, "otra vez");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].status, "sent");
    assert!(!resend_offered(&rows[0]));
    rig.finish();
}

#[test]
fn a_retry_that_fails_leaves_it_failed_with_retry() {
    let mut rig = open_example();
    failed_send(&mut rig, "sin suerte", false);
    // The fake core doesn't have it: it answers not_found.
    rig.hub.retry_send(KEPT.to_owned());
    rig.settle();
    let rows = rows_with(&rig, "sin suerte");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].status, "failed");
    assert!(resend_offered(&rows[0]));
    assert!(!rig.hub.last_error.is_empty());
    rig.finish();
}

#[test]
fn someone_elses_message_or_another_chat_takes_no_echos_place() {
    let mut rig = open_example();
    assert!(rig.hub.send_text(String::from("hola")));
    let mut theirs = kept("hola", MessageStatus::Failed);
    theirs.from_me = false;
    let mut elsewhere = kept("hola", MessageStatus::Failed);
    elsewhere.chat = ChatId::try_from("chat-somewhere-else").unwrap();
    rig.hub.apply_events(vec![
        Event::MessageUpdated {
            account: account(),
            message: theirs,
        },
        Event::MessageUpdated {
            account: account(),
            message: elsewhere,
        },
    ]);
    let rows = rows_with(&rig, "hola");
    assert!(
        rows.iter().all(|r| r.key != KEPT),
        "{:?}",
        rows.iter().map(|r| &r.key).collect::<Vec<_>>()
    );
    rig.finish();
}

/// A send held for a changed safety number that the core kept failed goes again as
/// itself after "Send anyway", not as a new message that would show twice.
#[test]
fn send_anyway_sends_the_kept_text_itself() {
    let mut rig = rig(FakeBackend::demo_changed_safety_number, None);
    rig.hub.refresh();
    rig.settle();
    rig.hub.open_chat(String::from("chat-ana"));
    rig.settle();
    assert!(rig.hub.send_text(String::from("hola Ana")));
    let mut message = kept("hola Ana", MessageStatus::Failed);
    message.chat = ChatId::try_from("chat-ana").unwrap();
    rig.hub.apply_events(vec![Event::MessageUpdated {
        account: account(),
        message,
    }]);
    rig.settle();
    assert!(rig.hub.safety_held, "the send is held");
    rig.hub.send_anyway();
    // Accepted: the core is asked to send the kept one again (the fake doesn't have it,
    // so it answers not_found), never a second send_text.
    rig.pump_until(Duration::from_secs(5), |hub| {
        !hub.safety_held
            && !hub
                .pending
                .values()
                .any(|p| matches!(p, Pending::Resend(_)))
    });
    let rows = rows_with(&rig, "hola Ana");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].key, KEPT);
    rig.finish();
}

fn waiting_photo(status: MessageStatus) -> Message {
    let mut photo = kept_as("m-photo-waiting", "", status);
    photo.attachments = vec![lunfa_core::AttachmentSummary {
        id: lunfa_core::AttachmentId::try_from("att-photo").unwrap(),
        content_type: String::from("image/jpeg"),
        size_bytes: 1000,
        width: Some(40),
        height: Some(30),
        blurhash: None,
        file_name: None,
        voice_note: false,
        gif: false,
        state: lunfa_core::AttachmentState::Ready,
    }];
    photo
}

/// The tile's answer can come back while its chat isn't open (the person switched
/// chats): once the chat is back, our failed photo still says to attach it again, not
/// that it is gone.
#[test]
fn a_failed_photo_says_attach_again_after_switching_chats() {
    let mut rig = open_example();
    let photo = waiting_photo(MessageStatus::Failed);
    rig.hub.apply_events(vec![Event::MessageAdded {
        account: account(),
        message: photo.clone(),
    }]);
    let _ = rig
        .hub
        .attachment_thumbnail("m-photo-waiting".into(), "att-photo".into());
    // Away before the core answers (not_found: the fake has no such photo).
    rig.hub.open_chat(String::from("chat-martin"));
    rig.settle();
    rig.hub.open_chat(DEMO_EXAMPLE_CHAT.to_owned());
    rig.settle();
    rig.hub.apply_events(vec![Event::MessageAdded {
        account: account(),
        message: photo,
    }]);
    assert_eq!(
        rig.hub
            .attachment_problem("m-photo-waiting".into(), "att-photo".into()),
        "Not sent. Attach it again."
    );
    rig.finish();
}

/// Our photo still waiting to send has no bytes to show yet: its tile says it waits, not
/// that it is gone; once its send failed, that it must be attached again; once it went,
/// it loads.
#[test]
fn a_photo_waiting_to_send_says_so_not_that_it_is_gone() {
    let mut rig = open_example();
    let mut photo = kept_as("m-photo-waiting", "", MessageStatus::Sending);
    photo.attachments = vec![lunfa_core::AttachmentSummary {
        id: lunfa_core::AttachmentId::try_from("att-photo").unwrap(),
        content_type: String::from("image/jpeg"),
        size_bytes: 1000,
        width: Some(40),
        height: Some(30),
        blurhash: None,
        file_name: None,
        voice_note: false,
        gif: false,
        state: lunfa_core::AttachmentState::Ready,
    }];
    rig.hub.apply_events(vec![Event::MessageAdded {
        account: account(),
        message: photo.clone(),
    }]);
    let problem = |rig: &mut Rig| {
        rig.hub
            .attachment_problem("m-photo-waiting".into(), "att-photo".into())
    };
    // The fake core has no such photo: it answers not_found, as the real one does for a
    // file still waiting its turn.
    let _ = rig
        .hub
        .attachment_thumbnail("m-photo-waiting".into(), "att-photo".into());
    rig.settle();
    assert_eq!(problem(&mut rig), "Waiting to send");
    photo.status = Some(MessageStatus::Failed);
    rig.hub.apply_events(vec![Event::MessageUpdated {
        account: account(),
        message: photo.clone(),
    }]);
    assert_eq!(problem(&mut rig), "Not sent. Attach it again.");
    photo.status = Some(MessageStatus::Sent);
    rig.hub.apply_events(vec![Event::MessageUpdated {
        account: account(),
        message: photo,
    }]);
    assert_eq!(problem(&mut rig), "", "asked for again");
    rig.settle();
    assert_eq!(
        problem(&mut rig),
        "No longer available",
        "sent and still missing: gone"
    );
    rig.finish();
}

/// After a kill and a restart, our photo whose send was cut off loads failed: its tile
/// says to attach it again, not that it is gone.
#[test]
fn a_photo_cut_off_by_a_restart_says_attach_again() {
    let mut rig = open_example();
    rig.hub.apply_events(vec![Event::MessageAdded {
        account: account(),
        message: waiting_photo(MessageStatus::Failed),
    }]);
    let _ = rig
        .hub
        .attachment_thumbnail("m-photo-waiting".into(), "att-photo".into());
    rig.settle();
    assert_eq!(
        rig.hub
            .attachment_problem("m-photo-waiting".into(), "att-photo".into()),
        "Not sent. Attach it again."
    );
    rig.finish();
}
