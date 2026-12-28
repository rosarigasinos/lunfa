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
    Message {
        id: MessageId::try_from(KEPT).unwrap(),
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
