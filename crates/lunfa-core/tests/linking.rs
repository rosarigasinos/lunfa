//! Linking from the app (#213): the link runs beside the other commands, one at a time,
//! and can be cancelled.

#![cfg(test)]

use lunfa_core::{Command, Core, ErrorCode, Event, FakeBackend, RequestId};

fn link(request_id: u64) -> Command {
    Command::LinkDevice {
        request_id: RequestId(request_id),
        device_name: "Lunfa".into(),
        timeout_secs: 900,
        history: false,
        account: None,
    }
}

/// The next event that answers a command (progress and pushes skipped).
fn answer(events: &mut tokio::sync::mpsc::Receiver<Event>) -> Event {
    loop {
        let event = events.blocking_recv().expect("an answer");
        if event.request_id().is_some() {
            return event;
        }
    }
}

fn code(event: &Event) -> ErrorCode {
    match event {
        Event::Error { code, .. } => *code,
        other => panic!("expected an error, got {other:?}"),
    }
}

fn until_ready(events: &mut tokio::sync::mpsc::Receiver<Event>) {
    loop {
        if let Some(Event::StartupState { state, .. }) = events.blocking_recv()
            && state >= lunfa_core::StartupState::Ready
        {
            return;
        }
    }
}

#[test]
fn a_waiting_link_leaves_the_app_usable_and_can_be_cancelled() {
    let (core, mut events) = Core::spawn(FakeBackend::hanging_link).unwrap();
    until_ready(&mut events);
    let sender = core.sender();
    sender.submit_blocking(link(1)).unwrap();
    assert!(matches!(
        events.blocking_recv(),
        Some(Event::LinkUrl {
            for_request: RequestId(1),
            ..
        })
    ));

    // Other commands are answered while the phone hasn't scanned.
    sender
        .submit_blocking(Command::Ping {
            request_id: RequestId(2),
        })
        .unwrap();
    assert!(matches!(answer(&mut events), Event::Pong { .. }));

    // One link at a time.
    sender.submit_blocking(link(3)).unwrap();
    let busy = answer(&mut events);
    assert_eq!(busy.request_id(), Some(RequestId(3)));
    assert_eq!(code(&busy), ErrorCode::Busy);

    // Cancelling the wrong one finds nothing; the right one answers both.
    sender
        .submit_blocking(Command::CancelLink {
            request_id: RequestId(4),
            link: RequestId(3),
        })
        .unwrap();
    assert_eq!(code(&answer(&mut events)), ErrorCode::NotFound);
    sender
        .submit_blocking(Command::CancelLink {
            request_id: RequestId(5),
            link: RequestId(1),
        })
        .unwrap();
    let stopped = answer(&mut events);
    assert_eq!(stopped.request_id(), Some(RequestId(1)));
    assert_eq!(code(&stopped), ErrorCode::Cancelled);
    assert_eq!(
        answer(&mut events),
        Event::LinkCancelled {
            request_id: RequestId(5)
        }
    );

    // Nothing was left behind, and a new link may start.
    sender
        .submit_blocking(Command::ListAccounts {
            request_id: RequestId(6),
        })
        .unwrap();
    let Event::Accounts { accounts, .. } = answer(&mut events) else {
        panic!("expected accounts");
    };
    assert!(accounts.is_empty());
    sender.submit_blocking(link(7)).unwrap();
    assert!(matches!(
        events.blocking_recv(),
        Some(Event::LinkUrl {
            for_request: RequestId(7),
            ..
        })
    ));
    core.shutdown().unwrap();
}

#[test]
fn a_link_with_no_history_links_all_the_same() {
    let (core, mut events) = Core::spawn(FakeBackend::new).unwrap();
    until_ready(&mut events);
    core.sender().submit_blocking(link(1)).unwrap();
    assert!(matches!(answer(&mut events), Event::Linked { .. }));
    core.shutdown().unwrap();
}

#[test]
fn a_cancel_that_comes_after_the_phone_linked_keeps_the_account() {
    let (core, mut events) = Core::spawn(FakeBackend::linked_as_cancelled).unwrap();
    until_ready(&mut events);
    let sender = core.sender();
    sender.submit_blocking(link(1)).unwrap();
    assert!(matches!(
        events.blocking_recv(),
        Some(Event::LinkUrl { .. })
    ));
    sender
        .submit_blocking(Command::CancelLink {
            request_id: RequestId(2),
            link: RequestId(1),
        })
        .unwrap();
    // The link answers linked, and the cancel finds it already finished.
    let linked = answer(&mut events);
    assert!(
        matches!(
            linked,
            Event::Linked {
                request_id: RequestId(1),
                ..
            }
        ),
        "{linked:?}"
    );
    let late = answer(&mut events);
    assert_eq!(late.request_id(), Some(RequestId(2)));
    assert_eq!(code(&late), ErrorCode::NotFound);
    sender
        .submit_blocking(Command::ListAccounts {
            request_id: RequestId(3),
        })
        .unwrap();
    let Event::Accounts { accounts, .. } = answer(&mut events) else {
        panic!("expected accounts");
    };
    assert_eq!(accounts.len(), 1);
    core.shutdown().unwrap();
}
