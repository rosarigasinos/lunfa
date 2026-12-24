//! The history import contract (#31): what the UI sees after linking with history. The
//! live demo plays a whole import; the static fake, which scripts and tests use, plays
//! nothing.

#![cfg(test)]

use lunfa_core::{Backend, Event, FakeBackend, HistoryImport, HistoryImportFailure, Update};

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap()
}

#[test]
fn the_demo_plays_every_state_in_order_after_a_link() {
    let rt = rt();
    let demo = FakeBackend::demo();
    let linked = rt
        .block_on(demo.link_device("Lunfa", true, &mut |_| {}))
        .unwrap();
    let mut states = Vec::new();
    while states.len() < 7 {
        if let Update::HistoryImport { account, progress } = rt.block_on(demo.next_update()) {
            assert_eq!(account, linked.id);
            states.push(progress);
        }
    }
    assert_eq!(states[0], HistoryImport::WaitingForPhone);
    assert!(matches!(
        states[1..4],
        [HistoryImport::Downloading { .. }, _, _]
    ));
    let received: Vec<u64> = states[1..4]
        .iter()
        .map(|s| match s {
            HistoryImport::Downloading { received_bytes, .. } => *received_bytes,
            other => panic!("{other:?}"),
        })
        .collect();
    assert!(received.is_sorted(), "{received:?}");
    assert!(matches!(states[4], HistoryImport::Importing { .. }));
    assert!(matches!(states[5], HistoryImport::Importing { .. }));
    assert!(matches!(states[6], HistoryImport::Done { .. }));
}

#[test]
fn the_static_fake_plays_nothing() {
    let rt = rt();
    let fake = FakeBackend::demo_static();
    rt.block_on(fake.link_device("Lunfa", true, &mut |_| {}))
        .unwrap();
    let next = rt.block_on(async {
        tokio::time::timeout(std::time::Duration::from_secs(60), fake.next_update()).await
    });
    assert!(next.is_err(), "{next:?}");
}

#[test]
fn the_wire_format_is_flat_with_a_state_tag() {
    let account = lunfa_core::AccountId::try_from("acc-1").unwrap();
    let cases = [
        (
            HistoryImport::WaitingForPhone,
            r#"{"state":"waiting_for_phone"}"#,
        ),
        (
            HistoryImport::Downloading {
                received_bytes: 10,
                total_bytes: None,
            },
            r#"{"state":"downloading","received_bytes":10,"total_bytes":null}"#,
        ),
        (
            HistoryImport::Importing { messages: 5 },
            r#"{"state":"importing","messages":5}"#,
        ),
        (
            HistoryImport::Done {
                chats: 1,
                messages: 2,
                skipped: 3,
            },
            r#"{"state":"done","chats":1,"messages":2,"skipped":3}"#,
        ),
        (HistoryImport::NoHistory, r#"{"state":"no_history"}"#),
        (
            HistoryImport::Failed {
                reason: HistoryImportFailure::PhoneTimedOut,
            },
            r#"{"state":"failed","reason":"phone_timed_out"}"#,
        ),
    ];
    for (progress, json) in cases {
        let event = Event::HistoryImport {
            account: account.clone(),
            progress,
        };
        let wire = serde_json::to_string(&event).unwrap();
        assert_eq!(
            wire,
            format!(r#"{{"type":"history_import","account":"acc-1","progress":{json}}}"#)
        );
        assert_eq!(serde_json::from_str::<Event>(&wire).unwrap(), event);
        assert_eq!(event.request_id(), None);
    }
}
