//! Scheduled sends (#39) through the running core: the contract the UI builds on.

#![cfg(test)]

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lunfa_core::{
    AccountId, ChatId, Command, Core, DEMO_ACCOUNT, DEMO_EXAMPLE_CHAT, DEMO_REQUEST_CHAT,
    DEMO_SCHEDULED, ErrorCode, Event, FakeBackend, RequestId, SCHEDULE_MIN_AHEAD_MS,
    SCHEDULE_MISSED_AFTER_MS, ScheduleId, ScheduleState, ScheduledSend, StartupState, dispatch,
};

type Events = tokio::sync::mpsc::Receiver<Event>;

fn now_ms() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

fn account() -> AccountId {
    AccountId::try_from(DEMO_ACCOUNT).unwrap()
}

fn chat() -> ChatId {
    ChatId::try_from(DEMO_EXAMPLE_CHAT).unwrap()
}

fn start(backend: impl FnOnce() -> FakeBackend + Send + 'static) -> (Core, Events) {
    let (core, mut events) = Core::spawn(backend).unwrap();
    loop {
        if let Event::StartupState {
            state: StartupState::Ready,
            ..
        } = events.blocking_recv().expect("the core stopped")
        {
            return (core, events);
        }
    }
}

/// Sends `command` and returns its answer, keeping what was pushed meanwhile.
fn ask(core: &Core, events: &mut Events, command: Command, pushed: &mut Vec<Event>) -> Event {
    let id = command.request_id();
    core.sender().submit_blocking(command).unwrap();
    loop {
        let event = events.blocking_recv().expect("the core stopped");
        if event.request_id() == Some(id) {
            return event;
        }
        pushed.push(event);
    }
}

/// Waits for a pushed event that `pick` accepts, keeping the others.
fn wait_for(events: &mut Events, pushed: &mut Vec<Event>, pick: impl Fn(&Event) -> bool) -> Event {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    loop {
        let event = rt
            .block_on(async { tokio::time::timeout(Duration::from_secs(10), events.recv()).await })
            .expect("nothing came in 10 s")
            .expect("the core stopped");
        if pick(&event) {
            return event;
        }
        pushed.push(event);
    }
}

fn list(core: &Core, events: &mut Events) -> Vec<ScheduledSend> {
    let mut pushed = Vec::new();
    let event = ask(
        core,
        events,
        Command::ListScheduled {
            request_id: RequestId(90),
            account: account(),
        },
        &mut pushed,
    );
    let Event::ScheduledSends { scheduled, .. } = event else {
        panic!("expected scheduled_sends, got {event:?}");
    };
    scheduled
}

fn code(event: &Event) -> Option<ErrorCode> {
    match event {
        Event::Error { code, .. } => Some(*code),
        _ => None,
    }
}

fn seed(id: &str, chat: &str, send_at_ms: u64) -> ScheduledSend {
    ScheduledSend {
        id: ScheduleId::try_from(id).unwrap(),
        chat: ChatId::try_from(chat).unwrap(),
        text: "feliz cumple".into(),
        files: Vec::new(),
        quote: None,
        send_at_ms,
        state: ScheduleState::Waiting,
    }
}

fn schedule(text: &str, send_at_ms: u64) -> Command {
    Command::ScheduleSend {
        request_id: RequestId(1),
        account: account(),
        chat: chat(),
        text: text.into(),
        files: Vec::new(),
        quote: None,
        send_at_ms,
    }
}

#[test]
fn schedule_list_edit_and_cancel() {
    let (core, mut events) = start(FakeBackend::demo_static);
    let mut pushed = Vec::new();
    assert_eq!(
        list(&core, &mut events).len(),
        2,
        "the demo starts with two"
    );

    let in_an_hour = now_ms() + 3_600_000;
    let event = ask(
        &core,
        &mut events,
        schedule("feliz cumple", in_an_hour),
        &mut pushed,
    );
    let Event::Scheduled { scheduled, .. } = event else {
        panic!("expected scheduled, got {event:?}");
    };
    assert_eq!(scheduled.state, ScheduleState::Waiting);
    assert_eq!(scheduled.send_at_ms, in_an_hour);
    let listed = list(&core, &mut events);
    assert_eq!(listed.len(), 3);
    assert_eq!(listed[0].id, scheduled.id, "soonest first");

    let event = ask(
        &core,
        &mut events,
        Command::EditScheduled {
            request_id: RequestId(2),
            account: account(),
            id: scheduled.id.clone(),
            text: "¡feliz cumple!".into(),
            send_at_ms: in_an_hour + 60_000,
        },
        &mut pushed,
    );
    let Event::Scheduled {
        scheduled: edited, ..
    } = event
    else {
        panic!("expected scheduled, got {event:?}");
    };
    assert_eq!(edited.id, scheduled.id);
    assert_eq!(edited.text, "¡feliz cumple!");

    let cancel = |id: &ScheduleId| Command::CancelScheduled {
        request_id: RequestId(3),
        account: account(),
        id: id.clone(),
    };
    let event = ask(&core, &mut events, cancel(&scheduled.id), &mut pushed);
    assert!(
        matches!(event, Event::ScheduleCancelled { .. }),
        "{event:?}"
    );
    let event = ask(&core, &mut events, cancel(&scheduled.id), &mut pushed);
    assert_eq!(code(&event), Some(ErrorCode::NotFound), "already gone");
    assert_eq!(list(&core, &mut events).len(), 2);
    assert!(
        !pushed
            .iter()
            .any(|e| matches!(e, Event::ScheduledSent { .. })),
        "nothing went out: {pushed:?}"
    );
    core.shutdown().unwrap();
}

#[test]
fn bad_schedules_are_refused() {
    let (core, mut events) = start(FakeBackend::demo_static);
    let mut pushed = Vec::new();
    let soon = now_ms() + SCHEDULE_MIN_AHEAD_MS / 2;
    let later = now_ms() + 3_600_000;
    for (command, expected) in [
        (schedule("hola", soon), ErrorCode::InvalidCommand),
        (schedule("   ", later), ErrorCode::InvalidCommand),
        (
            Command::ScheduleSend {
                request_id: RequestId(1),
                account: AccountId::try_from("demo-9").unwrap(),
                chat: chat(),
                text: "hola".into(),
                files: Vec::new(),
                quote: None,
                send_at_ms: later,
            },
            ErrorCode::NotFound,
        ),
        // A message request takes nothing until accepted (#208).
        (
            Command::ScheduleSend {
                request_id: RequestId(1),
                account: account(),
                chat: ChatId::try_from(DEMO_REQUEST_CHAT).unwrap(),
                text: "hola".into(),
                files: Vec::new(),
                quote: None,
                send_at_ms: later,
            },
            ErrorCode::NotAllowed,
        ),
        (
            Command::EditScheduled {
                request_id: RequestId(1),
                account: account(),
                id: ScheduleId::try_from("nope").unwrap(),
                text: "hola".into(),
                send_at_ms: later,
            },
            ErrorCode::NotFound,
        ),
        (
            Command::EditScheduled {
                request_id: RequestId(1),
                account: account(),
                id: ScheduleId::try_from(DEMO_SCHEDULED).unwrap(),
                text: "hola".into(),
                send_at_ms: soon,
            },
            ErrorCode::InvalidCommand,
        ),
    ] {
        let event = ask(&core, &mut events, command.clone(), &mut pushed);
        assert_eq!(code(&event), Some(expected), "{command:?} -> {event:?}");
    }
    assert_eq!(list(&core, &mut events).len(), 2, "nothing changed");
    core.shutdown().unwrap();
}

#[test]
fn a_send_goes_out_at_its_time() {
    let due = now_ms() + 300;
    let (core, mut events) = start(move || {
        FakeBackend::demo_static().with_scheduled(vec![seed("s1", DEMO_EXAMPLE_CHAT, due)])
    });
    let mut pushed = Vec::new();
    let event = wait_for(&mut events, &mut pushed, |e| {
        matches!(e, Event::ScheduledSent { .. })
    });
    let Event::ScheduledSent { id, message, .. } = event else {
        unreachable!()
    };
    assert_eq!(id.as_str(), "s1");
    assert_eq!(message.text, "feliz cumple");
    assert!(message.from_me);
    assert!(
        pushed
            .iter()
            .any(|e| matches!(e, Event::MessageAdded { message: m, .. } if m.id == message.id)),
        "the timeline gets it first: {pushed:?}"
    );
    assert!(list(&core, &mut events).is_empty(), "gone once sent");
    core.shutdown().unwrap();
}

#[test]
fn a_send_due_while_closed_is_missed_and_waits_for_the_user() {
    let long_ago = now_ms() - SCHEDULE_MISSED_AFTER_MS - 60_000;
    let (core, mut events) = start(move || {
        FakeBackend::demo_static().with_scheduled(vec![seed("s1", DEMO_EXAMPLE_CHAT, long_ago)])
    });
    let mut pushed = Vec::new();
    let event = wait_for(&mut events, &mut pushed, |e| {
        matches!(e, Event::ScheduledUpdated { .. })
    });
    let Event::ScheduledUpdated { scheduled, .. } = event else {
        unreachable!()
    };
    assert_eq!(scheduled.state, ScheduleState::Missed);
    assert!(
        !pushed
            .iter()
            .any(|e| matches!(e, Event::MessageAdded { .. })),
        "not sent on its own"
    );
    assert_eq!(list(&core, &mut events)[0].state, ScheduleState::Missed);

    let event = ask(
        &core,
        &mut events,
        Command::SendScheduledNow {
            request_id: RequestId(5),
            account: account(),
            id: scheduled.id,
        },
        &mut pushed,
    );
    assert!(matches!(event, Event::MessageSent { .. }), "{event:?}");
    assert!(list(&core, &mut events).is_empty());
    core.shutdown().unwrap();
}

#[test]
fn a_send_that_fails_stays_failed() {
    let due = now_ms() + 300;
    let (core, mut events) = start(move || {
        FakeBackend::demo_static().with_scheduled(vec![seed("s1", "chat-nobody", due)])
    });
    let mut pushed = Vec::new();
    let event = wait_for(&mut events, &mut pushed, |e| {
        matches!(e, Event::ScheduledUpdated { .. })
    });
    let Event::ScheduledUpdated { scheduled, .. } = event else {
        unreachable!()
    };
    assert!(
        matches!(&scheduled.state, ScheduleState::Failed { error } if !error.contains("feliz")),
        "{scheduled:?}"
    );
    assert!(matches!(
        list(&core, &mut events)[0].state,
        ScheduleState::Failed { .. }
    ));
    core.shutdown().unwrap();
}

#[test]
fn a_send_held_by_a_changed_safety_number_fails_visibly_and_waits() {
    let due = now_ms() + 300;
    let (core, mut events) = start(move || {
        let fake =
            FakeBackend::demo_static().with_scheduled(vec![seed("s1", DEMO_EXAMPLE_CHAT, due)]);
        fake.change_safety_number(&account(), &chat(), true)
            .unwrap();
        fake
    });
    let mut pushed = Vec::new();
    let event = wait_for(&mut events, &mut pushed, |e| {
        matches!(e, Event::ScheduledUpdated { .. })
    });
    let Event::ScheduledUpdated { scheduled, .. } = event else {
        unreachable!()
    };
    assert!(
        matches!(&scheduled.state, ScheduleState::Failed { error } if error.contains("safety number")),
        "{scheduled:?}"
    );
    assert!(
        !pushed
            .iter()
            .any(|e| matches!(e, Event::MessageAdded { message, .. } if message.from_me)),
        "nothing went out"
    );
    core.shutdown().unwrap();
}

#[test]
fn without_the_core_there_are_no_schedules() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let backend = FakeBackend::demo_static();
    let event = rt.block_on(dispatch(
        &backend,
        &lunfa_core::SendAllowList::default(),
        Command::ListScheduled {
            request_id: RequestId(1),
            account: account(),
        },
        &mut |_| {},
    ));
    assert_eq!(code(&event), Some(ErrorCode::Unavailable));
}

#[test]
fn with_databases_schedules_are_kept_in_the_account_s_database() {
    use lunfa_core::secrets::MemorySecretStore;
    use lunfa_core::startup::StartupPlan;
    use lunfa_core::{AccountSummary, SendAllowList, Server};

    let dir = tempfile::tempdir().unwrap();
    let acc = AccountId::try_from("acc-1").unwrap();
    let accounts = vec![AccountSummary {
        id: acc.clone(),
        name: None,
        problem: None,
    }];
    let plan = StartupPlan {
        server: Server::Staging,
        server_dir: dir.path().to_owned(),
        store: MemorySecretStore::new(),
    };
    let (core, mut events) =
        Core::spawn_with_startup(SendAllowList::default(), Some(plan), move || {
            FakeBackend::with_accounts(accounts)
        })
        .unwrap();
    loop {
        if let Event::StartupState { state, .. } = events.blocking_recv().unwrap()
            && state == StartupState::Ready
        {
            break;
        }
    }
    let mut pushed = Vec::new();
    let event = ask(
        &core,
        &mut events,
        Command::ScheduleSend {
            request_id: RequestId(1),
            account: acc.clone(),
            chat: ChatId::try_from("note-to-self").unwrap(),
            text: "llamar al plomero".into(),
            files: Vec::new(),
            quote: None,
            send_at_ms: now_ms() + 3_600_000,
        },
        &mut pushed,
    );
    assert!(matches!(event, Event::Scheduled { .. }), "{event:?}");
    let event = ask(
        &core,
        &mut events,
        Command::ListScheduled {
            request_id: RequestId(2),
            account: acc,
        },
        &mut pushed,
    );
    let Event::ScheduledSends { scheduled, .. } = event else {
        panic!("{event:?}");
    };
    assert_eq!(scheduled.len(), 1, "no demo schedules with databases");
    core.shutdown().unwrap();
}

#[test]
fn a_deleted_chat_takes_its_schedules_with_it() {
    let (core, mut events) = start(FakeBackend::demo_static);
    let mut pushed = Vec::new();
    let before = list(&core, &mut events);
    let in_chat = before.iter().filter(|s| s.chat == chat()).count();
    assert!(in_chat > 0, "the demo schedules something in {}", chat());
    let answer = ask(
        &core,
        &mut events,
        Command::DeleteChat {
            request_id: RequestId(7),
            account: account(),
            chat: chat(),
        },
        &mut pushed,
    );
    assert!(matches!(answer, Event::ChatDeleted { .. }), "{answer:?}");
    wait_for(
        &mut events,
        &mut pushed,
        |e| matches!(e, Event::ChatRemoved { chat: c, .. } if *c == chat()),
    );
    let after = list(&core, &mut events);
    assert_eq!(after.len(), before.len() - in_chat);
    assert!(after.iter().all(|s| s.chat != chat()));
    core.shutdown().unwrap();
}
/// A file to schedule, and the directory that holds it.
fn photo() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("asado.jpg");
    std::fs::write(&path, b"jpeg bytes").unwrap();
    let path = path.display().to_string();
    (dir, path)
}

fn schedule_files(files: Vec<String>, text: &str, send_at_ms: u64) -> Command {
    Command::ScheduleSend {
        request_id: RequestId(1),
        account: account(),
        chat: chat(),
        text: text.into(),
        files,
        quote: None,
        send_at_ms,
    }
}

#[test]
fn files_are_read_when_scheduled_and_sent_when_due() {
    let (core, mut events) = start(FakeBackend::demo_static);
    let mut pushed = Vec::new();
    let (dir, path) = photo();
    let event = ask(
        &core,
        &mut events,
        schedule_files(vec![path], "  ", now_ms() + 3_600_000),
        &mut pushed,
    );
    let Event::Scheduled { scheduled, .. } = event else {
        panic!("expected scheduled, got {event:?}");
    };
    // An empty caption is fine with files, and the list shows them.
    assert_eq!(scheduled.text, "");
    assert_eq!(scheduled.files.len(), 1);
    assert_eq!(scheduled.files[0].name, "asado.jpg");
    assert_eq!(scheduled.files[0].size_bytes, 10);
    assert!(list(&core, &mut events).iter().any(|s| s.files.len() == 1));

    // The original goes away: what was read is what is sent.
    drop(dir);
    let event = ask(
        &core,
        &mut events,
        Command::SendScheduledNow {
            request_id: RequestId(2),
            account: account(),
            id: scheduled.id.clone(),
        },
        &mut pushed,
    );
    let Event::MessageSent { message, .. } = event else {
        panic!("expected message_sent, got {event:?}");
    };
    assert_eq!(message.attachments.len(), 1);
    assert!(
        !list(&core, &mut events)
            .iter()
            .any(|s| s.id == scheduled.id)
    );
    core.shutdown().unwrap();
}

#[test]
fn bad_scheduled_files_are_refused() {
    let (core, mut events) = start(FakeBackend::demo_static);
    let mut pushed = Vec::new();
    let at = now_ms() + 3_600_000;
    // A relative path, and a file that isn't there.
    let event = ask(
        &core,
        &mut events,
        schedule_files(vec!["asado.jpg".into()], "", at),
        &mut pushed,
    );
    assert_eq!(code(&event), Some(ErrorCode::InvalidCommand));
    let event = ask(
        &core,
        &mut events,
        schedule_files(vec!["/no/such/asado.jpg".into()], "", at),
        &mut pushed,
    );
    assert_eq!(code(&event), Some(ErrorCode::NotFound));
    // Without files, the text is still needed.
    let event = ask(
        &core,
        &mut events,
        schedule_files(Vec::new(), " ", at),
        &mut pushed,
    );
    assert_eq!(code(&event), Some(ErrorCode::InvalidCommand));
    core.shutdown().unwrap();
}

#[test]
fn with_databases_scheduled_files_are_kept_encrypted_and_sent() {
    use lunfa_core::secrets::MemorySecretStore;
    use lunfa_core::startup::StartupPlan;
    use lunfa_core::{AccountSummary, SendAllowList, Server};

    let dir = tempfile::tempdir().unwrap();
    let acc = AccountId::try_from("acc-1").unwrap();
    let accounts = vec![AccountSummary {
        id: acc.clone(),
        name: None,
        problem: None,
    }];
    let plan = StartupPlan {
        server: Server::Staging,
        server_dir: dir.path().to_owned(),
        store: MemorySecretStore::new(),
    };
    let (core, mut events) =
        Core::spawn_with_startup(SendAllowList::default(), Some(plan), move || {
            FakeBackend::with_accounts(accounts)
        })
        .unwrap();
    loop {
        if let Event::StartupState { state, .. } = events.blocking_recv().unwrap()
            && state == StartupState::Ready
        {
            break;
        }
    }
    let mut pushed = Vec::new();
    let (files_dir, path) = photo();
    let event = ask(
        &core,
        &mut events,
        Command::ScheduleSend {
            request_id: RequestId(1),
            account: acc.clone(),
            chat: ChatId::try_from("note-to-self").unwrap(),
            text: "la lista".into(),
            files: vec![path],
            quote: None,
            send_at_ms: now_ms() + 3_600_000,
        },
        &mut pushed,
    );
    let Event::Scheduled { scheduled, .. } = event else {
        panic!("{event:?}");
    };
    drop(files_dir);
    // Nothing of the file sits in plain text anywhere under the data directory.
    for entry in walk(dir.path()) {
        let bytes = std::fs::read(&entry).unwrap_or_default();
        assert!(
            !bytes.windows(10).any(|w| w == b"jpeg bytes"),
            "{} holds the file in plain text",
            entry.display()
        );
    }
    let event = ask(
        &core,
        &mut events,
        Command::SendScheduledNow {
            request_id: RequestId(2),
            account: acc,
            id: scheduled.id,
        },
        &mut pushed,
    );
    // This fake account has no chats, so the send itself is refused, but only once the
    // files were read back from the database: missing ones answer `unavailable`.
    assert!(
        matches!(&event, Event::Error { code: ErrorCode::NotFound, message, .. }
            if message.contains("no chat")),
        "{event:?}"
    );
    core.shutdown().unwrap();
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            files.extend(walk(&path));
        } else {
            files.push(path);
        }
    }
    files
}

#[test]
fn a_schedule_quoting_an_imported_message_is_refused_at_once() {
    let (core, mut events) = start(FakeBackend::demo_static);
    let mut pushed = Vec::new();
    let Command::ScheduleSend {
        account,
        chat,
        text,
        files,
        send_at_ms,
        ..
    } = schedule("¿te acordás?", now_ms() + 3_600_000)
    else {
        unreachable!()
    };
    let quoting = Command::ScheduleSend {
        request_id: RequestId(5),
        account,
        chat,
        text,
        files,
        quote: Some(lunfa_core::MessageId::try_from("tg:_:9001:3").unwrap()),
        send_at_ms,
    };
    let answer = ask(&core, &mut events, quoting, &mut pushed);
    assert_eq!(code(&answer), Some(ErrorCode::NotAllowed), "{answer:?}");
    core.shutdown().unwrap();
}

#[test]
fn an_imported_message_cannot_be_edited() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let edit = Command::EditText {
        request_id: RequestId(6),
        account: account(),
        chat: chat(),
        message: lunfa_core::MessageId::try_from("tg:_:9001:3").unwrap(),
        text: "otra cosa".into(),
        mentions: Vec::new(),
    };
    let answer = rt.block_on(dispatch(
        &FakeBackend::demo_static(),
        &lunfa_core::SendAllowList::default(),
        edit,
        &mut |_| {},
    ));
    assert_eq!(code(&answer), Some(ErrorCode::NotAllowed), "{answer:?}");
}
