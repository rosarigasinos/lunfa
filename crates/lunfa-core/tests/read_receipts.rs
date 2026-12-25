//! Read receipts for a few people (#85): the list, kept per account, and the account's
//! Signal setting beside it.

#![cfg(test)]

use lunfa_core::{
    AccountId, ChatId, Command, Core, ErrorCode, Event, FakeBackend, RequestId, fake,
};

fn answer(events: &mut tokio::sync::mpsc::Receiver<Event>) -> Event {
    loop {
        let event = events.blocking_recv().expect("an answer");
        if event.request_id().is_some() {
            return event;
        }
    }
}

fn account() -> AccountId {
    AccountId::try_from(fake::DEMO_ACCOUNT).unwrap()
}

fn chat(id: &str) -> ChatId {
    ChatId::try_from(id).unwrap()
}

fn get(request_id: u64) -> Command {
    Command::GetReadReceipts {
        request_id: RequestId(request_id),
        account: account(),
    }
}

fn set(request_id: u64, id: &str, on: bool) -> Command {
    Command::SetReadReceipts {
        request_id: RequestId(request_id),
        account: account(),
        chat: chat(id),
        on,
    }
}

#[test]
fn the_list_is_kept_and_answered_with_the_signal_setting() {
    let (core, mut events) =
        Core::spawn(|| FakeBackend::demo_static().with_read_receipts_off()).unwrap();
    let sender = core.sender();
    sender.submit_blocking(get(1)).unwrap();
    assert_eq!(
        answer(&mut events),
        Event::ReadReceipts {
            request_id: RequestId(1),
            account: account(),
            signal: Some(false),
            people: Vec::new(),
        }
    );
    sender
        .submit_blocking(set(2, fake::DEMO_EXAMPLE_CHAT, true))
        .unwrap();
    assert_eq!(
        answer(&mut events),
        Event::ReadReceiptsSet {
            request_id: RequestId(2),
            account: account(),
            chat: chat(fake::DEMO_EXAMPLE_CHAT),
            on: true,
        }
    );
    sender.submit_blocking(get(3)).unwrap();
    let Event::ReadReceipts { people, .. } = answer(&mut events) else {
        panic!("expected the list");
    };
    assert_eq!(people, vec![chat(fake::DEMO_EXAMPLE_CHAT)]);

    // A group is not a person.
    sender.submit_blocking(set(4, "group-asado", true)).unwrap();
    match answer(&mut events) {
        Event::Error { code, .. } => assert_eq!(code, ErrorCode::NotAllowed),
        other => panic!("expected not_allowed, got {other:?}"),
    }

    // Off the list again.
    sender
        .submit_blocking(set(5, fake::DEMO_EXAMPLE_CHAT, false))
        .unwrap();
    assert!(matches!(
        answer(&mut events),
        Event::ReadReceiptsSet { on: false, .. }
    ));
    sender.submit_blocking(get(6)).unwrap();
    let Event::ReadReceipts { people, .. } = answer(&mut events) else {
        panic!("expected the list");
    };
    assert!(people.is_empty());

    // Blocking someone takes them off the list.
    sender
        .submit_blocking(set(7, fake::DEMO_EXAMPLE_CHAT, true))
        .unwrap();
    assert!(matches!(
        answer(&mut events),
        Event::ReadReceiptsSet { on: true, .. }
    ));
    sender
        .submit_blocking(Command::BlockChat {
            request_id: RequestId(8),
            account: account(),
            chat: chat(fake::DEMO_EXAMPLE_CHAT),
        })
        .unwrap();
    assert!(matches!(answer(&mut events), Event::ChatBlocked { .. }));
    sender.submit_blocking(get(9)).unwrap();
    let Event::ReadReceipts { people, .. } = answer(&mut events) else {
        panic!("expected the list");
    };
    assert!(people.is_empty());
    core.shutdown().unwrap();
}
