//! First-class search (#42) end to end: a core with two accounts' app databases open
//! answers `search` from them, merged newest first, with filters and pages.

#![cfg(test)]

use std::sync::Arc;
use std::time::Duration;

use lunfa_core::db::{AppDb, NewAttachment, NewChat, NewExtras, NewMessage, RecipientId};
use lunfa_core::secrets::{MemorySecretStore, SecretName, SecretStore, StoreError};
use lunfa_core::startup::{StartupPlan, open_app_db};
use lunfa_core::{
    AccountId, AccountSummary, AttachmentState, ChatId, ChatKind, Command, Core, ErrorCode, Event,
    FakeBackend, MessageId, RequestId, SearchKind, SendAllowList, Server, StartupState,
};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

type Events = tokio::sync::mpsc::Receiver<Event>;

/// One keyring shared by the test and the core.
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

fn acc(n: u32) -> AccountId {
    AccountId::try_from(format!("acc-{n}")).unwrap()
}

fn chat(id: &str) -> ChatId {
    ChatId::try_from(id).unwrap()
}

fn id(text: &str) -> MessageId {
    MessageId::try_from(text).unwrap()
}

fn message(chat_id: &str, author: &str, sent_at_ms: u64, body: Option<&str>) -> NewMessage {
    NewMessage {
        id: id(&format!("{sent_at_ms}:{author}")),
        chat: chat(chat_id),
        author: RecipientId::try_from(author).unwrap(),
        from_me: author == "aci:me",
        sent_at_ms,
        received_at_ms: sent_at_ms,
        body: body.map(str::to_owned),
        status: None,
        attachments: Vec::new(),
        extras: NewExtras::default(),
    }
}

async fn with_chat(db: &AppDb, id: &str, title: &str) {
    db.save_chat(&NewChat {
        id: chat(id),
        kind: ChatKind::Direct,
        title: title.into(),
    })
    .await
    .unwrap();
    db.save_recipient(&RecipientId::try_from(id).unwrap(), title)
        .await
        .unwrap();
}

/// acc-1 talks with Ana, acc-2 with Bruno; both have a message about an asado at 1000.
async fn fill(account: &AccountId, db: &AppDb) {
    if *account == acc(1) {
        with_chat(db, "aci:ana", "Ana Martínez").await;
        for m in [
            message(
                "aci:ana",
                "aci:ana",
                1000,
                Some("Asado el domingo en lo de Martín"),
            ),
            message(
                "aci:ana",
                "aci:me",
                2000,
                Some("¿Te acordás de la canción de ayer?"),
            ),
            message("aci:ana", "aci:ana", 3000, Some("asado o pizza")),
        ] {
            db.save_message(&m).await.unwrap();
        }
        // Deleted for everyone: never found.
        db.delete_message(
            &id("3000:aci:ana"),
            &RecipientId::try_from("aci:ana").unwrap(),
            3500,
            3500,
        )
        .await
        .unwrap();
        let mut voice = message("aci:ana", "aci:ana", 4000, None);
        voice.attachments = vec![NewAttachment {
            content_type: "audio/aac".into(),
            size_bytes: 10,
            width: None,
            height: None,
            blurhash: None,
            file_name: None,
            voice_note: true,
            gif: false,
            state: AttachmentState::NotDownloaded,
            pointer: None,
        }];
        db.save_message(&voice).await.unwrap();
        // View-once media never shows (#38).
        let mut once = message("aci:ana", "aci:ana", 6000, None);
        once.attachments = vec![NewAttachment {
            content_type: "image/jpeg".into(),
            ..voice.attachments[0].clone()
        }];
        once.attachments[0].voice_note = false;
        once.extras.view_once = true;
        db.save_message(&once).await.unwrap();
    } else {
        with_chat(db, "aci:bruno", "Bruno").await;
        for m in [
            message(
                "aci:bruno",
                "aci:bruno",
                1000,
                Some("ASADO confirmado https://example.org"),
            ),
            message("aci:bruno", "aci:me", 5000, Some("nada que ver")),
        ] {
            db.save_message(&m).await.unwrap();
        }
    }
}

fn start() -> (tempfile::TempDir, Core, Events) {
    let dir = tempfile::tempdir().unwrap();
    let store = Shared::default();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            for account in [acc(1), acc(2)] {
                let (db, _) = open_app_db(
                    &store,
                    Server::Staging,
                    dir.path(),
                    &account,
                    None,
                    &CancellationToken::new(),
                    &mut |_| {},
                )
                .await
                .unwrap();
                fill(&account, &db).await;
                db.close().await;
            }
        });
    let plan = StartupPlan {
        server: Server::Staging,
        server_dir: dir.path().to_owned(),
        store,
    };
    let (core, mut events) = Core::spawn_with_startup(SendAllowList::default(), Some(plan), || {
        FakeBackend::with_accounts(vec![
            AccountSummary {
                id: acc(1),
                name: None,
                problem: None,
            },
            AccountSummary {
                id: acc(2),
                name: None,
                problem: None,
            },
        ])
    })
    .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        assert!(std::time::Instant::now() < deadline, "never ready");
        match events.blocking_recv().expect("the core stopped") {
            Event::StartupState {
                state: StartupState::Ready,
                ..
            } => break,
            Event::StartupState {
                failure: Some(failure),
                ..
            } => panic!("{failure:?}"),
            _ => {}
        }
    }
    (dir, core, events)
}

fn ask(core: &Core, events: &mut Events, command: Command) -> Event {
    let request = command.request_id();
    core.sender().submit_blocking(command).unwrap();
    loop {
        let event = events.blocking_recv().expect("the core stopped");
        if event.request_id() == Some(request) {
            return event;
        }
    }
}

fn search(n: u64, query: &str) -> Command {
    Command::Search {
        request_id: RequestId(n),
        query: query.to_owned(),
        account: None,
        chat: None,
        sender: None,
        kind: None,
        from_ms: None,
        to_ms: None,
        before: None,
        limit: 50,
    }
}

/// An account and a message or chat id.
type Pairs = Vec<(String, String)>;

/// The messages and chats an answer holds, as (account, message) and (account, chat).
fn found(event: Event) -> (Pairs, Pairs, Option<String>) {
    let Event::SearchResults {
        messages,
        chats,
        next,
        ..
    } = event
    else {
        panic!("not results: {event:?}");
    };
    (
        messages
            .iter()
            .map(|m| (m.account.to_string(), m.message.to_string()))
            .collect(),
        chats
            .iter()
            .map(|c| (c.account.to_string(), c.chat.id.to_string()))
            .collect(),
        next,
    )
}

fn pair(account: &str, thing: &str) -> (String, String) {
    (account.to_owned(), thing.to_owned())
}

#[test]
fn search_finds_words_across_accounts_newest_first_and_pages() {
    let (_dir, core, mut events) = start();

    // Both accounts, accents and case ignored; the deleted one never shows.
    let answer = ask(&core, &mut events, search(1, "asad"));
    let Event::SearchResults { messages, .. } = &answer else {
        panic!("{answer:?}");
    };
    let bruno = &messages[0];
    assert_eq!(bruno.snippet, "ASADO confirmado https://example.org");
    assert_eq!(bruno.highlights, vec![[0, 5]]);
    assert_eq!(bruno.sender_name.as_deref(), Some("Bruno"));
    assert_eq!(bruno.chat_title, "Bruno");
    assert!(!bruno.from_me);
    let (hits, chats, next) = found(answer);
    assert_eq!(
        hits,
        vec![
            pair("acc-2", "1000:aci:bruno"),
            pair("acc-1", "1000:aci:ana")
        ]
    );
    assert!(chats.is_empty());
    assert_eq!(next, None);

    // "cancion" finds "canción"; highlights count chars, not bytes.
    let answer = ask(&core, &mut events, search(2, "cancion"));
    let Event::SearchResults { messages, .. } = &answer else {
        panic!("{answer:?}");
    };
    let hit = &messages[0];
    assert!(hit.from_me && hit.sender_name.is_none());
    let [start, len] = hit.highlights[0];
    let marked: String = hit
        .snippet
        .chars()
        .skip(usize::try_from(start).unwrap())
        .take(usize::try_from(len).unwrap())
        .collect();
    assert_eq!(marked, "canción");

    // A chat whose title matches comes with the messages.
    let (hits, chats, _) = found(ask(&core, &mut events, search(3, "marti")));
    assert_eq!(chats, vec![pair("acc-1", "aci:ana")]);
    assert_eq!(hits, vec![pair("acc-1", "1000:aci:ana")]);

    // One a page: the tie at 1000 splits across accounts without loss or repeat.
    let mut page = search(4, "asado");
    if let Command::Search { limit, .. } = &mut page {
        *limit = 1;
    }
    let (first, _, next) = found(ask(&core, &mut events, page.clone()));
    assert_eq!(first, vec![pair("acc-2", "1000:aci:bruno")]);
    let Command::Search {
        before, request_id, ..
    } = &mut page
    else {
        unreachable!()
    };
    *before = next;
    *request_id = RequestId(5);
    let (second, chats, next) = found(ask(&core, &mut events, page));
    assert_eq!(second, vec![pair("acc-1", "1000:aci:ana")]);
    assert!(chats.is_empty(), "chats come on the first page only");
    assert_eq!(next, None);

    core.shutdown().unwrap();
}

#[test]
fn filters_alone_list_what_they_match() {
    let (_dir, core, mut events) = start();
    let filtered = |n, edit: &dyn Fn(&mut Command)| {
        let mut command = search(n, "");
        edit(&mut command);
        command
    };

    // Nothing typed and no filter: nothing.
    let (hits, chats, _) = found(ask(&core, &mut events, search(1, "  ")));
    assert!(hits.is_empty() && chats.is_empty());

    let voice = filtered(2, &|c| {
        if let Command::Search { kind, .. } = c {
            *kind = Some(SearchKind::Voice);
        }
    });
    let (hits, _, _) = found(ask(&core, &mut events, voice));
    assert_eq!(hits, vec![pair("acc-1", "4000:aci:ana")]);

    let links = filtered(3, &|c| {
        if let Command::Search { kind, .. } = c {
            *kind = Some(SearchKind::Links);
        }
    });
    let media = filtered(6, &|c| {
        if let Command::Search { kind, .. } = c {
            *kind = Some(SearchKind::Media);
        }
    });
    let (hits, _, _) = found(ask(&core, &mut events, media));
    assert!(hits.is_empty(), "view-once media never shows: {hits:?}");

    let (hits, _, _) = found(ask(&core, &mut events, links));
    assert_eq!(hits, vec![pair("acc-2", "1000:aci:bruno")]);

    // Bruno's own messages only, not ours to him.
    let from_bruno = filtered(4, &|c| {
        if let Command::Search { sender, .. } = c {
            *sender = Some(chat("aci:bruno"));
        }
    });
    let (hits, _, _) = found(ask(&core, &mut events, from_bruno));
    assert_eq!(hits, vec![pair("acc-2", "1000:aci:bruno")]);

    // One account, a time range.
    let window = filtered(5, &|c| {
        if let Command::Search {
            account,
            from_ms,
            to_ms,
            ..
        } = c
        {
            *account = Some(acc(1));
            *from_ms = Some(1500);
            *to_ms = Some(4000);
        }
    });
    let (hits, _, _) = found(ask(&core, &mut events, window));
    assert_eq!(
        hits,
        vec![pair("acc-1", "4000:aci:ana"), pair("acc-1", "2000:aci:me")]
    );

    core.shutdown().unwrap();
}

#[test]
fn a_bad_search_is_refused() {
    let (_dir, core, mut events) = start();
    let mut zero = search(1, "asado");
    if let Command::Search { limit, .. } = &mut zero {
        *limit = 0;
    }
    let mut cursor = search(2, "asado");
    if let Command::Search { before, .. } = &mut cursor {
        *before = Some("not ours".into());
    }
    let long = search(3, &"a".repeat(lunfa_core::SEARCH_QUERY_MAX_CHARS + 1));
    for command in [zero, cursor, long] {
        let answer = ask(&core, &mut events, command);
        assert!(
            matches!(
                answer,
                Event::Error {
                    code: ErrorCode::InvalidCommand,
                    ..
                }
            ),
            "{answer:?}"
        );
    }
    core.shutdown().unwrap();
}

#[test]
fn the_demo_searches_its_chats_in_memory() {
    let (core, mut events) = Core::spawn(FakeBackend::demo_static).unwrap();
    let (hits, _, _) = found(ask(&core, &mut events, search(1, "asado")));
    assert!(!hits.is_empty(), "the demo talks about an asado");
    core.shutdown().unwrap();
}
