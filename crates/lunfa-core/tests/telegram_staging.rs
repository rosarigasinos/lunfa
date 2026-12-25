//! Staging a Telegram import (#81) through the core: in the demo (memory), and in an
//! account's app database, where it survives a restart. Made-up exports only.

#![cfg(test)]

use std::sync::Arc;

use lunfa_core::secrets::{MemorySecretStore, SecretName, SecretStore, StoreError};
use lunfa_core::startup::StartupPlan;
use lunfa_core::telegram::stage::{
    DEMO_TELEGRAM_EXPORT, DEMO_TELEGRAM_PATH, MatchReason, TelegramChoice,
};
use lunfa_core::{
    AccountId, AccountSummary, ChatId, Command, Core, ErrorCode, Event, FakeBackend, RequestId,
    SendAllowList, Server, StartupState,
};
use zeroize::Zeroizing;

type Events = tokio::sync::mpsc::Receiver<Event>;

#[derive(Debug, Clone, Default)]
struct Shared(Arc<MemorySecretStore>);

impl SecretStore for Shared {
    fn prompts_on_access(&self) -> bool {
        false
    }
    async fn unlock(&self) -> Result<(), StoreError> {
        self.0.unlock().await
    }
    async fn get(&self, name: &SecretName) -> Result<Option<Zeroizing<Vec<u8>>>, StoreError> {
        self.0.get(name).await
    }
    async fn set(&self, name: &SecretName, secret: &[u8]) -> Result<(), StoreError> {
        self.0.set(name, secret).await
    }
}

/// The answer to `command`, and what was pushed before it.
fn ask(core: &Core, events: &mut Events, command: Command) -> (Event, Vec<Event>) {
    let request = command.request_id();
    core.sender().submit_blocking(command).unwrap();
    let mut pushed = Vec::new();
    loop {
        let event = events.blocking_recv().expect("the core stopped");
        if event.request_id() == Some(request) {
            return (event, pushed);
        }
        pushed.push(event);
    }
}

fn wait_ready(events: &mut Events) {
    loop {
        match events.blocking_recv().expect("the core stopped") {
            Event::StartupState {
                state: StartupState::Ready,
                ..
            } => return,
            Event::StartupState {
                failure: Some(failure),
                ..
            } => panic!("{failure:?}"),
            _ => {}
        }
    }
}

fn code(event: &Event) -> Option<ErrorCode> {
    match event {
        Event::Error { code, .. } => Some(*code),
        _ => None,
    }
}

#[test]
fn the_demo_stages_matches_and_discards_in_memory() {
    let (core, mut events) = Core::spawn(FakeBackend::demo_static).unwrap();
    wait_ready(&mut events);
    let demo = AccountId::try_from(lunfa_core::DEMO_ACCOUNT).unwrap();

    let (answer, _) = ask(
        &core,
        &mut events,
        Command::GetTelegramStaged {
            request_id: RequestId(1),
            account: demo.clone(),
        },
    );
    assert_eq!(
        code(&answer),
        Some(ErrorCode::NotFound),
        "nothing staged yet"
    );

    let (answer, _) = ask(
        &core,
        &mut events,
        Command::StageTelegramImport {
            request_id: RequestId(2),
            account: demo.clone(),
            path: DEMO_TELEGRAM_PATH.to_owned(),
        },
    );
    let Event::TelegramStaged {
        batch,
        chats,
        skipped_messages,
        ..
    } = answer
    else {
        panic!("{answer:?}");
    };
    assert_eq!(skipped_messages, 1, "the poll");
    let sofia = chats.iter().find(|c| c.key == "9001").unwrap();
    assert_eq!(sofia.suggested_by, Some(MatchReason::Phone));
    assert_eq!(
        sofia.choice,
        TelegramChoice::Signal {
            chat: ChatId::try_from(lunfa_core::DEMO_ATTACHMENT_CHAT).unwrap()
        }
    );
    let martin = chats.iter().find(|c| c.key == "9002").unwrap();
    assert_eq!(martin.suggested_by, Some(MatchReason::Name));
    assert_eq!(martin.choice, TelegramChoice::Local);
    let saved = chats.iter().find(|c| c.key == "9000").unwrap();
    assert_eq!(saved.suggested_by, Some(MatchReason::NoteToSelf));

    // Confirm the name match.
    let to_martin = TelegramChoice::Signal {
        chat: martin.suggestion.clone().unwrap(),
    };
    let (answer, _) = ask(
        &core,
        &mut events,
        Command::SetTelegramMatch {
            request_id: RequestId(3),
            account: demo.clone(),
            batch: batch.clone(),
            chat: "9002".into(),
            choice: to_martin.clone(),
        },
    );
    let Event::TelegramMatchSet { chat, .. } = answer else {
        panic!("{answer:?}");
    };
    assert_eq!(chat.choice, to_martin);

    // A chat the account doesn't have, or a staged chat that isn't there.
    for (n, key, choice) in [
        (
            4,
            "9002",
            TelegramChoice::Signal {
                chat: ChatId::try_from("chat-nobody").unwrap(),
            },
        ),
        (5, "77", TelegramChoice::Skip),
    ] {
        let (answer, _) = ask(
            &core,
            &mut events,
            Command::SetTelegramMatch {
                request_id: RequestId(n),
                account: demo.clone(),
                batch: batch.clone(),
                chat: key.into(),
                choice,
            },
        );
        assert_eq!(code(&answer), Some(ErrorCode::NotFound), "{answer:?}");
    }

    // A group goes only to a group, and a person's chat only to a one-to-one chat.
    // Nor into a message request: importing our messages would look like an answer.
    for (n, key, to) in [
        (60, "9003", "chat-sofia"),
        (61, "9002", "group-asado"),
        (62, "9002", lunfa_core::DEMO_REQUEST_CHAT),
    ] {
        let (answer, _) = ask(
            &core,
            &mut events,
            Command::SetTelegramMatch {
                request_id: RequestId(n),
                account: demo.clone(),
                batch: batch.clone(),
                chat: key.into(),
                choice: TelegramChoice::Signal {
                    chat: ChatId::try_from(to).unwrap(),
                },
            },
        );
        assert_eq!(code(&answer), Some(ErrorCode::NotAllowed), "{answer:?}");
    }

    // Reopening shows the choice.
    let (answer, _) = ask(
        &core,
        &mut events,
        Command::GetTelegramStaged {
            request_id: RequestId(6),
            account: demo.clone(),
        },
    );
    let Event::TelegramStaged { chats, .. } = answer else {
        panic!("{answer:?}");
    };
    assert_eq!(
        chats.iter().find(|c| c.key == "9002").unwrap().choice,
        to_martin
    );

    // Discarding twice is quiet; then nothing is staged.
    for n in [7, 8] {
        let (answer, _) = ask(
            &core,
            &mut events,
            Command::DiscardTelegramImport {
                request_id: RequestId(n),
                account: demo.clone(),
                batch: batch.clone(),
            },
        );
        assert!(
            matches!(answer, Event::TelegramImportDiscarded { .. }),
            "{answer:?}"
        );
    }
    let (answer, _) = ask(
        &core,
        &mut events,
        Command::GetTelegramStaged {
            request_id: RequestId(9),
            account: demo,
        },
    );
    assert_eq!(code(&answer), Some(ErrorCode::NotFound));
    core.shutdown().unwrap();
}

#[test]
fn a_staged_import_is_kept_in_the_app_database_across_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let export = tempfile::tempdir().unwrap();
    std::fs::write(export.path().join("result.json"), DEMO_TELEGRAM_EXPORT).unwrap();
    let store = Shared::default();
    let account = AccountId::try_from("acc-1").unwrap();
    let start = || {
        let plan = StartupPlan {
            server: Server::Staging,
            server_dir: dir.path().to_owned(),
            store: store.clone(),
        };
        let accounts = vec![AccountSummary {
            id: account.clone(),
            name: None,
            problem: None,
        }];
        let (core, mut events) =
            Core::spawn_with_startup(SendAllowList::default(), Some(plan), move || {
                FakeBackend::with_accounts(accounts)
            })
            .unwrap();
        wait_ready(&mut events);
        (core, events)
    };

    let (core, mut events) = start();
    // Not a folder with an export, then not an export.
    let (answer, _) = ask(
        &core,
        &mut events,
        Command::StageTelegramImport {
            request_id: RequestId(1),
            account: account.clone(),
            path: dir.path().join("nothing").display().to_string(),
        },
    );
    assert_eq!(code(&answer), Some(ErrorCode::NotFound));
    let junk = tempfile::tempdir().unwrap();
    std::fs::write(junk.path().join("result.json"), "{\"hola\": 1}").unwrap();
    let (answer, _) = ask(
        &core,
        &mut events,
        Command::StageTelegramImport {
            request_id: RequestId(2),
            account: account.clone(),
            path: junk.path().display().to_string(),
        },
    );
    assert_eq!(code(&answer), Some(ErrorCode::InvalidCommand));
    let (answer, pushed) = ask(
        &core,
        &mut events,
        Command::StageTelegramImport {
            request_id: RequestId(4),
            account: account.clone(),
            path: export.path().display().to_string(),
        },
    );
    let total = u64::try_from(DEMO_TELEGRAM_EXPORT.len()).unwrap();
    assert!(
        pushed.iter().any(|e| matches!(
            e,
            Event::TelegramStaging { done_bytes, total_bytes, .. }
                if *done_bytes == total && *total_bytes == total
        )),
        "reading reports its progress: {pushed:?}"
    );
    let Event::TelegramStaged { batch, chats, .. } = answer else {
        panic!("{answer:?}");
    };
    // This account has no Signal chats: everything stays local, but for empty chats,
    // which are skipped.
    assert!(chats.iter().all(|c| c.choice
        == if c.messages == 0 {
            TelegramChoice::Skip
        } else {
            TelegramChoice::Local
        }));
    let (answer, _) = ask(
        &core,
        &mut events,
        Command::SetTelegramMatch {
            request_id: RequestId(5),
            account: account.clone(),
            batch: batch.clone(),
            chat: "9003".into(),
            choice: TelegramChoice::Skip,
        },
    );
    assert!(
        matches!(answer, Event::TelegramMatchSet { .. }),
        "{answer:?}"
    );
    core.shutdown().unwrap();

    // After a restart, the same staged import with the choice made.
    let (core, mut events) = start();
    let (answer, _) = ask(
        &core,
        &mut events,
        Command::GetTelegramStaged {
            request_id: RequestId(6),
            account: account.clone(),
        },
    );
    let Event::TelegramStaged {
        batch: again,
        chats: reopened,
        ..
    } = answer
    else {
        panic!("{answer:?}");
    };
    assert_eq!(again, batch);
    assert_eq!(reopened.len(), chats.len());
    assert_eq!(
        reopened.iter().find(|c| c.key == "9003").unwrap().choice,
        TelegramChoice::Skip
    );
    core.shutdown().unwrap();
}

#[test]
fn a_staged_import_is_saved_listed_and_removed_through_the_core() {
    let dir = tempfile::tempdir().unwrap();
    let export = tempfile::tempdir().unwrap();
    std::fs::write(export.path().join("result.json"), DEMO_TELEGRAM_EXPORT).unwrap();
    let account = AccountId::try_from("acc-1").unwrap();
    let plan = StartupPlan {
        server: Server::Staging,
        server_dir: dir.path().to_owned(),
        store: Shared::default(),
    };
    let accounts = vec![AccountSummary {
        id: account.clone(),
        name: None,
        problem: None,
    }];
    let (core, mut events) =
        Core::spawn_with_startup(SendAllowList::default(), Some(plan), move || {
            FakeBackend::with_accounts(accounts)
        })
        .unwrap();
    wait_ready(&mut events);
    let (answer, _) = ask(
        &core,
        &mut events,
        Command::StageTelegramImport {
            request_id: RequestId(1),
            account: account.clone(),
            path: export.path().display().to_string(),
        },
    );
    let Event::TelegramStaged { batch, .. } = answer else {
        panic!("{answer:?}");
    };

    // Saving runs beside the other commands and pushes its progress and the new rows.
    let (answer, pushed) = ask(
        &core,
        &mut events,
        Command::CommitTelegramImport {
            request_id: RequestId(2),
            account: account.clone(),
            batch: batch.clone(),
        },
    );
    // No Signal chats here: Sofía, Martín, the group and Saved Messages all go local;
    // the demo's photo is not in this folder, so it is skipped.
    assert!(
        matches!(
            answer,
            Event::TelegramImported {
                chats: 4,
                messages: 7,
                media: 0,
                skipped_media: 1,
                ..
            }
        ),
        "{answer:?}"
    );
    assert!(
        pushed
            .iter()
            .any(|e| matches!(e, Event::TelegramCommitting { .. }))
    );
    let local: Vec<ChatId> = pushed
        .iter()
        .filter_map(|e| match e {
            Event::ChatUpdated { chat, .. } if chat.local_only => Some(chat.id.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(local.len(), 4, "{pushed:?}");

    // Imported messages can't be reacted to or replied to: Signal never had them.
    let (answer, _) = ask(
        &core,
        &mut events,
        Command::React {
            request_id: RequestId(3),
            account: account.clone(),
            chat: local[0].clone(),
            message: lunfa_core::telegram::telegram_message_id(Some(9000), 9001, 1),
            emoji: "👍".into(),
            remove: false,
        },
    );
    assert_eq!(code(&answer), Some(ErrorCode::NotAllowed));

    let (answer, _) = ask(
        &core,
        &mut events,
        Command::ListTelegramImports {
            request_id: RequestId(4),
            account: account.clone(),
        },
    );
    let Event::TelegramImports { imports, .. } = answer else {
        panic!("{answer:?}");
    };
    assert_eq!(imports.len(), 1);
    assert_eq!(imports[0].batch, batch);

    let (answer, pushed) = ask(
        &core,
        &mut events,
        Command::RemoveTelegramImport {
            request_id: RequestId(5),
            account: account.clone(),
            batch,
        },
    );
    assert!(
        matches!(answer, Event::TelegramImportRemoved { messages: 7, .. }),
        "{answer:?}"
    );
    let removed = pushed
        .iter()
        .filter(|e| matches!(e, Event::ChatRemoved { .. }))
        .count();
    assert_eq!(removed, 4, "{pushed:?}");
    core.shutdown().unwrap();
}

#[test]
fn the_demo_saves_and_removes_an_import_in_memory() {
    let (core, mut events) = Core::spawn(FakeBackend::demo_static).unwrap();
    wait_ready(&mut events);
    let demo = AccountId::try_from(lunfa_core::DEMO_ACCOUNT).unwrap();
    let (answer, _) = ask(
        &core,
        &mut events,
        Command::StageTelegramImport {
            request_id: RequestId(1),
            account: demo.clone(),
            path: DEMO_TELEGRAM_PATH.to_owned(),
        },
    );
    let Event::TelegramStaged { batch, .. } = answer else {
        panic!("{answer:?}");
    };
    let (answer, pushed) = ask(
        &core,
        &mut events,
        Command::CommitTelegramImport {
            request_id: RequestId(2),
            account: demo.clone(),
            batch: batch.clone(),
        },
    );
    // Sofía's three go to the demo's Sofía (matched by phone), Saved Messages to Note to
    // Self; Martín (a name match is only suggested) and the group to Lunfa-only chats.
    assert!(
        matches!(
            answer,
            Event::TelegramImported {
                chats: 4,
                messages: 7,
                ..
            }
        ),
        "{answer:?}"
    );
    let rows = pushed
        .iter()
        .filter(|e| matches!(e, Event::ChatUpdated { .. }))
        .count();
    assert_eq!(rows, 4, "{pushed:?}");
    // The demo keeps no bytes: Sofía's photo is listed, as not imported.
    let (answer, _) = ask(
        &core,
        &mut events,
        Command::LoadMessages {
            request_id: RequestId(30),
            account: demo.clone(),
            chat: lunfa_core::ChatId::try_from(lunfa_core::DEMO_ATTACHMENT_CHAT).unwrap(),
            before: None,
            after: None,
            around: None,
            limit: 100,
        },
    );
    let Event::Messages { messages, .. } = answer else {
        panic!("{answer:?}");
    };
    let photo = messages
        .iter()
        .filter(|m| m.extras.imported_from.is_some())
        .flat_map(|m| &m.attachments)
        .next()
        .expect("the imported photo is listed");
    assert_eq!(photo.state, lunfa_core::AttachmentState::Failed);
    // With the size the export gives, so the UI can say why it was left out.
    assert_eq!(photo.size_bytes, 120_000);
    let (answer, _) = ask(
        &core,
        &mut events,
        Command::GetTelegramStaged {
            request_id: RequestId(3),
            account: demo.clone(),
        },
    );
    assert_eq!(
        code(&answer),
        Some(ErrorCode::NotFound),
        "saved, so no longer staged"
    );
    let (answer, pushed) = ask(
        &core,
        &mut events,
        Command::RemoveTelegramImport {
            request_id: RequestId(4),
            account: demo,
            batch,
        },
    );
    assert!(
        matches!(answer, Event::TelegramImportRemoved { messages: 7, .. }),
        "{answer:?}"
    );
    assert_eq!(
        pushed
            .iter()
            .filter(|e| matches!(e, Event::ChatRemoved { .. }))
            .count(),
        2,
        "{pushed:?}"
    );
    core.shutdown().unwrap();
}

#[test]
fn cancelling_an_import_that_is_not_saving_is_fine() {
    let (core, mut events) = lunfa_core::Core::spawn(lunfa_core::FakeBackend::demo).unwrap();
    let cancel = lunfa_core::Command::CancelTelegramImport {
        request_id: lunfa_core::RequestId(77),
        account: lunfa_core::AccountId::try_from(lunfa_core::DEMO_ACCOUNT).unwrap(),
        batch: "tg-none".to_owned(),
    };
    core.sender().submit_blocking(cancel).unwrap();
    loop {
        let event = events.blocking_recv().unwrap();
        if event.request_id() == Some(lunfa_core::RequestId(77)) {
            assert!(
                matches!(event, lunfa_core::Event::TelegramImportCancelled { .. }),
                "{event:?}"
            );
            break;
        }
    }
    core.shutdown().unwrap();
}
