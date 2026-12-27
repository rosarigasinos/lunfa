//! Panic hunt (ArtCraft's sweep): hostile input never panics the decoder or the dispatcher,
//! and every command gets exactly one answer with its own request id.

#![cfg(test)]

use lunfa_core::session::{MAX_LINE_BYTES, decode_command, encode_event};
use lunfa_core::{
    Command, CommandKind, ErrorCode, Event, FakeBackend, RequestId, SendAllowList, dispatch,
};
use proptest::prelude::*;
use strum::IntoEnumIterator;

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
}

fn kinds() -> Vec<CommandKind> {
    CommandKind::iter().collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// Any text at all: a command or an error event, never a panic.
    #[test]
    fn decoding_arbitrary_text_never_panics(line in any::<String>()) {
        match decode_command(&line) {
            Ok(command) => prop_assert!(serde_json::to_string(&command).is_ok()),
            Err(err) => {
                let event = err.into_event();
                prop_assert!(matches!(event, Event::Error { .. }), "expected an error event");
                prop_assert!(!encode_event(&event).contains('\n'), "one event, one line");
            }
        }
    }

    /// JSON-shaped noise: valid types with wrong fields, wrong types, huge numbers.
    #[test]
    fn decoding_json_shaped_noise_never_panics(
        ty in prop::sample::select(vec!["ping", "get_info", "list_accounts", "PING", "", "send"]),
        id in prop::option::of(any::<i128>()),
        extra in prop::option::of("[a-z]{1,8}"),
    ) {
        let mut line = format!(r#"{{"type":"{ty}""#);
        if let Some(id) = id { line.push_str(&format!(r#","request_id":{id}"#)); }
        if let Some(extra) = extra { line.push_str(&format!(r#","{extra}":1"#)); }
        line.push('}');
        let _ = decode_command(&line);
    }

    /// Every command, any request id, healthy or failing backend: exactly one answer,
    /// carrying the same id.
    #[test]
    fn dispatch_answers_every_command_once_with_its_id(
        kind in prop::sample::select(kinds()),
        id in any::<u64>(),
        failing in any::<bool>(),
    ) {
        let backend = if failing { FakeBackend::failing("x") } else { FakeBackend::demo_static() };
        let mut command = kind.example(RequestId(id));
        // send_files reads real files: point its example at one that exists.
        let dir = tempfile::tempdir().unwrap();
        if let Command::SendFiles { files, .. } = &mut command {
            let photo = dir.path().join("asado.jpg");
            std::fs::write(&photo, b"jpeg").unwrap();
            *files = vec![photo.display().to_string()];
        }
        let event = runtime().block_on(dispatch(&backend, &SendAllowList::default(), command, &mut |_| {}));
        prop_assert_eq!(event.request_id(), Some(RequestId(id)));
        let expected = kind.info().reply;
        prop_assert!(
            event.kind() == expected
                || matches!(event, Event::Error { code: ErrorCode::Backend, .. })
                // Schedules, staged Telegram imports, videos and recordings are kept by the running
                // core, not by dispatch alone.
                || ([
                    CommandKind::ScheduleSend,
                    CommandKind::ListScheduled,
                    CommandKind::EditScheduled,
                    CommandKind::SendScheduledNow,
                    CommandKind::CancelScheduled,
                    CommandKind::OpenVideo,
                    CommandKind::VoiceNotePath,
                    CommandKind::DiscardVoiceNote,
                    CommandKind::CloseVideo,
                    CommandKind::StageTelegramImport,
                    CommandKind::GetTelegramStaged,
                    CommandKind::SetTelegramMatch,
                    CommandKind::CommitTelegramImport,
                    CommandKind::CancelTelegramImport,
                    CommandKind::SetTelegramImportMatch,
                    CommandKind::ListTelegramImports,
                    CommandKind::RemoveTelegramImport,
                    CommandKind::DiscardTelegramImport,
                ]
                .contains(&kind)
                    && matches!(event, Event::Error { code: ErrorCode::Unavailable, .. }))
                // Links run beside the loop in the running core: dispatch alone has none
                // to cancel.
                || (kind == CommandKind::CancelLink
                    && matches!(event, Event::Error { code: ErrorCode::NotFound, .. })),
            "{:?} got {:?}", kind, event
        );
    }
}

#[test]
fn oversized_input_is_refused_not_parsed() {
    let line = "x".repeat(MAX_LINE_BYTES + 1);
    let err = decode_command(&line).unwrap_err();
    assert_eq!(err.code, ErrorCode::TooLarge);
}
