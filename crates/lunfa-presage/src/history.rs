//! Chats and history from presage's store, and how a text becomes a [`Message`] and a
//! chat-list row.
//!
//! presage's store traits can read one thread's messages but cannot list threads, and
//! its contact list holds only people synced from the phone, so a chat with anyone else
//! would be missing. [`threads`] therefore reads the store's `threads` table directly,
//! with one read-only query. That ties this file to presage-store-sqlite's schema at the
//! pinned rev (`migrations/20250112201436_init.sql`); the tests here build a real store
//! with presage's own code, so a schema change on a presage bump fails them.
//!
//! Paging walks back by the store's message key (the envelope timestamp, unique within a
//! thread), so every message comes out exactly once.

use std::collections::HashMap;
use std::ops::Bound;

use lunfa_core::{
    AttachmentId, AttachmentState, AttachmentSummary, BackendError, ChatSummary, Mention, Message,
    MessageExtras, MessageKind, MessageStatus, Quote,
};
use presage::libsignal_service::protocol::{Aci, ServiceId};
use presage::libsignal_service::zkgroup::GroupMasterKeyBytes;
use presage::store::{ContentsStore as _, MessagesQueryParams, Thread};
use presage_store_sqlite::SqliteStore;
use sqlx::Connection as _;
use sqlx::Row as _;
use sqlx::sqlite::SqliteConnection;

use crate::store_file::StoreFile;

use crate::convert::{self, Chat, RawQuote, Text};

/// How many stored contents one query reads while looking for texts.
const SCAN_CHUNK: u64 = 100;
/// The newest key the store can hold (its timestamps are SQLite integers).
const NEWEST: u64 = 9_223_372_036_854_775_807;
/// Unread counts stop here; the UI shows "999+" or the like.
pub(crate) const UNREAD_CAP: usize = 999;

/// Every thread with at least one stored message.
///
/// # Errors
///
/// [`BackendError`] if the store cannot be read.
pub(crate) async fn threads(store_path: &StoreFile) -> Result<Vec<Thread>, BackendError> {
    let failed = |err: sqlx::Error| BackendError::new(format!("could not list chats: {err}"));
    // Not created if missing, and only read; presage owns the file and its writes.
    let options = store_path.options()?;
    let mut db = SqliteConnection::connect_with(&options)
        .await
        .map_err(failed)?;
    // presage stores a person's UUID with sqlx's encoding (16 bytes); the cast also
    // reads it if an older store wrote text.
    let rows = sqlx::query(
        "SELECT CAST(recipient_id AS BLOB) AS person, group_master_key AS grp FROM threads t \
         WHERE EXISTS (SELECT 1 FROM thread_messages m WHERE m.thread_id = t.id)",
    )
    .fetch_all(&mut db)
    .await
    .map_err(failed)?;
    if let Err(err) = db.close().await {
        tracing::debug!(error = %err, "closing the chat-list connection failed");
    }

    let mut found = Vec::with_capacity(rows.len());
    let mut unreadable = 0_usize;
    for row in rows {
        let person: Option<Vec<u8>> = row.try_get("person").map_err(failed)?;
        let group: Option<Vec<u8>> = row.try_get("grp").map_err(failed)?;
        match thread_from_row(person.as_deref(), group.as_deref()) {
            Some(thread) => found.push(thread),
            None => unreadable += 1,
        }
    }
    if unreadable > 0 {
        tracing::warn!(
            unreadable,
            "skipped threads the store holds in an unknown form"
        );
    }
    Ok(found)
}

fn thread_from_row(person: Option<&[u8]>, group: Option<&[u8]>) -> Option<Thread> {
    match (person, group) {
        (Some(uuid), None) => {
            let aci = match <[u8; 16]>::try_from(uuid) {
                Ok(bytes) => Aci::from_uuid_bytes(bytes),
                Err(_) => Aci::parse_from_service_id_string(std::str::from_utf8(uuid).ok()?)?,
            };
            Some(Thread::Contact(aci.into()))
        }
        (None, Some(key)) => Some(Thread::Group(GroupMasterKeyBytes::try_from(key).ok()?)),
        _ => None,
    }
}

/// The master keys of the groups that have stored messages.
pub(crate) fn group_keys(threads: &[Thread]) -> impl Iterator<Item = GroupMasterKeyBytes> + '_ {
    threads.iter().filter_map(|thread| match thread {
        Thread::Group(key) => Some(*key),
        Thread::Contact(_) => None,
    })
}

/// Up to `want` texts of a thread sent before `before` (or the newest), oldest first,
/// and whether older texts exist. Contents that hold no text are skipped.
///
/// # Errors
///
/// [`BackendError`] if the store cannot be read.
pub(crate) async fn texts_before(
    store: &SqliteStore,
    thread: &Thread,
    me: Aci,
    before: Option<u64>,
    want: usize,
) -> Result<(Vec<Text>, bool), BackendError> {
    let failed = |err| BackendError::new(format!("could not read messages: {err}"));
    let mut texts = Vec::with_capacity(want.saturating_add(1));
    let mut end = before.unwrap_or(NEWEST);
    loop {
        let query = MessagesQueryParams::from(..end).limit(SCAN_CHUNK);
        let rows = store.messages(thread, query).await.map_err(failed)?;
        let mut read = 0_u64;
        let mut oldest = None;
        for content in rows {
            let content = content.map_err(failed)?;
            read += 1;
            oldest = convert::store_time(&content).or(oldest);
            if let Some(text) = convert::text(&content, me) {
                texts.push(text);
                if texts.len() > want {
                    texts.truncate(want);
                    texts.reverse();
                    return Ok((texts, true));
                }
            }
        }
        match oldest {
            Some(time) if read == SCAN_CHUNK && time < end => end = time,
            _ => break,
        }
    }
    texts.reverse();
    Ok((texts, false))
}

/// Texts from others in a thread sent after `after` and up to `until` (both store
/// times), newest first, at most `cap` of them. Group changes are not counted: they are
/// not unread messages.
///
/// # Errors
///
/// [`BackendError`] if the store cannot be read.
pub(crate) async fn incoming_between(
    store: &SqliteStore,
    thread: &Thread,
    me: Aci,
    after: u64,
    until: u64,
    cap: usize,
) -> Result<Vec<Text>, BackendError> {
    let failed = |err| BackendError::new(format!("could not read messages: {err}"));
    let mut texts = Vec::new();
    let mut end = Bound::Included(until);
    loop {
        let query = MessagesQueryParams::from((Bound::Excluded(after), end)).limit(SCAN_CHUNK);
        let rows = store.messages(thread, query).await.map_err(failed)?;
        let mut read = 0_u64;
        let mut oldest = None;
        for content in rows {
            let content = content.map_err(failed)?;
            read += 1;
            oldest = convert::store_time(&content).or(oldest);
            if let Some(text) = convert::text(&content, me)
                .filter(|text| !text.from_me && text.kind.counts_as_unread())
            {
                texts.push(text);
                if texts.len() >= cap {
                    return Ok(texts);
                }
            }
        }
        match oldest {
            Some(time) if read == SCAN_CHUNK && time > after => end = Bound::Excluded(time),
            _ => return Ok(texts),
        }
    }
}

/// How many texts from others arrived in a thread after the read mark `mark`, up to
/// [`UNREAD_CAP`].
///
/// # Errors
///
/// [`BackendError`] if the store cannot be read.
pub(crate) async fn unread(
    store: &SqliteStore,
    thread: &Thread,
    me: Aci,
    mark: u64,
) -> Result<u32, BackendError> {
    let texts = incoming_between(store, thread, me, mark, NEWEST, UNREAD_CAP).await?;
    Ok(u32::try_from(texts.len()).unwrap_or(u32::MAX))
}

/// The newest text of every chat that has one, newest chat first.
///
/// Chats whose stored contents hold no message (a session reset, only reactions) are left
/// out.
///
/// # Errors
///
/// [`BackendError`] if the store cannot be read.
pub(crate) async fn newest_texts(
    store: &SqliteStore,
    store_path: &StoreFile,
    me: Aci,
) -> Result<Vec<(Chat, Text)>, BackendError> {
    let mut chats = Vec::new();
    for thread in threads(store_path).await? {
        let (mut newest, _) = texts_before(store, &thread, me, None, 1).await?;
        if let Some(text) = newest.pop() {
            chats.push((convert::chat_of_thread(&thread, me), text));
        }
    }
    chats.sort_by_key(|(_, text)| std::cmp::Reverse(text.sent_at_ms));
    Ok(chats)
}

/// Names already looked up, so a page from one sender reads the store once.
#[derive(Debug, Default)]
pub(crate) struct Names(HashMap<ServiceId, String>);

impl Names {
    pub(crate) async fn of(&mut self, store: &SqliteStore, person: &ServiceId) -> String {
        if let Some(name) = self.0.get(person) {
            return name.clone();
        }
        let name = person_name(store, person)
            .await
            .unwrap_or_else(|| "Unknown".to_owned());
        self.0.insert(*person, name.clone());
        name
    }
}

/// A text's body with the names it needs: a group call someone else started names them
/// ([`convert::group_call_started`]); anything else is its body.
pub(crate) async fn line_text(store: &SqliteStore, text: &Text) -> String {
    if text.group_call.is_none() || text.from_me {
        return text.body.clone();
    }
    convert::group_call_started(person_name(store, &text.author).await.as_deref())
}

/// A text as the UI sees it. `None` if its ids cannot be built (a bug; logged).
pub(crate) async fn message(
    store: &SqliteStore,
    names: &mut Names,
    me: Aci,
    text: Text,
) -> Option<Message> {
    let (Some(id), Some(chat)) = (text.id(), text.chat.id()) else {
        tracing::warn!("skipped a message whose id could not be built (a bug)");
        return None;
    };
    let sender_name = match text.from_me {
        true => None,
        false => Some(names.of(store, &text.author).await),
    };
    let body = line_text(store, &text).await;
    let quote = match &text.quote {
        Some(quote) => Some(self::quote(store, names, me, &text.chat, quote).await),
        None => None,
    };
    let mut mentions = Vec::with_capacity(text.mentions.len());
    for mention in &text.mentions {
        mentions.push(Mention {
            start: mention.start,
            length: mention.length,
            name: names.of(store, &ServiceId::Aci(mention.who)).await,
            is_me: mention.is_me,
            recipient: Chat::Direct(mention.who.into()).id(),
        });
    }
    if text.kind == MessageKind::TimerChange {
        // Its timer is the chat's new one, not its own (#38).
        let body = lunfa_core::chat::timer_change_text(sender_name.as_deref(), text.expire_timer_s);
        return Some(Message {
            id,
            chat,
            from_me: text.from_me,
            sender_name,
            text: body,
            sent_at_ms: text.sent_at_ms,
            status: text.from_me.then_some(MessageStatus::Sent),
            attachments: Vec::new(),
            extras: MessageExtras {
                kind: MessageKind::TimerChange,
                expire_timer_s: text.expire_timer_s,
                ..MessageExtras::default()
            },
        });
    }
    let extras = MessageExtras {
        kind: text.kind,
        quote,
        mentions,
        expire_timer_s: text.expire_timer_s,
        // Ours run from when we sent them; someone else's start once read, which the app
        // database tracks (`AppDb::mark_read`).
        expires_at_ms: text
            .expire_timer_s
            .filter(|_| text.from_me)
            .map(|t| text.sent_at_ms.saturating_add(u64::from(t) * 1000)),
        view_once: text.view_once,
        // We can't open our own (#38), nor one opened elsewhere before it came.
        viewed: text.view_once && (text.from_me || text.attachments.is_empty()),
        ..MessageExtras::default()
    };
    Some(Message {
        id,
        chat,
        from_me: text.from_me,
        sender_name,
        text: body,
        sent_at_ms: text.sent_at_ms,
        // No receipts yet: our own messages stay "sent".
        status: text.from_me.then_some(MessageStatus::Sent),
        attachments: summaries(&text.attachments),
        extras,
    })
}

/// A text's attachments as the timeline shows them: ids are positions, as in the app
/// database. Not fetched yet: the bytes load when shown ([`crate::attachments`]).
pub(crate) fn summaries(attachments: &[convert::RawAttachment]) -> Vec<AttachmentSummary> {
    (0_u32..)
        .zip(attachments)
        .filter_map(|(position, a)| {
            Some(AttachmentSummary {
                id: AttachmentId::try_from(position.to_string()).ok()?,
                content_type: a.content_type.clone(),
                size_bytes: a.size_bytes,
                width: a.width,
                height: a.height,
                blurhash: a.blurhash.clone(),
                file_name: a.file_name.clone(),
                voice_note: a.voice_note,
                gif: a.gif,
                state: AttachmentState::NotDownloaded,
            })
        })
        .collect()
}

/// A chat-list preview for a text: its body, or what its first attachment is when it
/// has none (the same words as the app database's previews).
pub(crate) fn preview(text: &Text) -> String {
    if text.view_once {
        let kind = text.attachments.first().map(|a| a.content_type.as_str());
        return lunfa_core::chat::view_once_preview(kind).to_owned();
    }
    match text.attachments.first() {
        Some(a) if text.body.trim().is_empty() => if a.voice_note {
            "Voice message"
        } else if a.content_type.starts_with("image/") {
            "Photo"
        } else {
            "File"
        }
        .to_owned(),
        _ => convert::preview(&text.body),
    }
}

/// A quote as the UI sees it. It links to the quoted message only when that message is
/// in this chat on this device.
async fn quote(
    store: &SqliteStore,
    names: &mut Names,
    me: Aci,
    chat: &Chat,
    quote: &RawQuote,
) -> Quote {
    let author = quote.author.map(ServiceId::Aci);
    let message = match author {
        Some(author) => {
            let stored = store
                .message(&chat.thread(me), quote.sent_at_ms)
                .await
                .ok()
                .flatten()
                .and_then(|content| convert::text(&content, me))
                .is_some_and(|found| found.author == author);
            stored
                .then(|| convert::message_id(quote.sent_at_ms, &author))
                .flatten()
        }
        None => None,
    };
    let sender_name = match (quote.from_me, author) {
        (true, _) | (false, None) => None,
        (false, Some(author)) => Some(names.of(store, &author).await),
    };
    Quote {
        message,
        from_me: quote.from_me,
        sender_name,
        text: quote.text.clone(),
        has_attachments: quote.has_attachments,
    }
}

/// A chat-list row for a chat whose newest text is `newest`. Not muted: presage's store
/// doesn't keep mutes, so callers with a [`crate::live::Handle`] fill it in
/// ([`crate::live::Handle::muted_until`]).
pub(crate) async fn chat_row(
    store: &SqliteStore,
    chat: &Chat,
    newest: &Text,
    unread_count: u32,
) -> Option<ChatSummary> {
    Some(ChatSummary {
        id: chat.id()?,
        kind: chat.kind(),
        title: chat_title(store, chat).await,
        last_message_preview: Some(preview(newest)),
        last_activity_ms: newest.sent_at_ms,
        unread_count,
        muted_until_ms: None,
        draft: None,
        scroll_anchor: None,
        request: false,
        blocked: false,
        expire_timer_s: None,
        send_blocked: None,
        local_only: false,
    })
}

/// The name to show for a chat.
pub(crate) async fn chat_title(store: &SqliteStore, chat: &Chat) -> String {
    match chat {
        Chat::NoteToSelf => "Note to Self".to_owned(),
        Chat::Direct(person) => person_name(store, person)
            .await
            .unwrap_or_else(|| "Unknown".to_owned()),
        Chat::Group(key) => match store.group(*key).await {
            Ok(Some(group)) => {
                convert::display_name(&group.title).unwrap_or_else(|| "Unnamed group".to_owned())
            }
            Ok(None) => "Unknown group".to_owned(),
            Err(error) => {
                tracing::warn!(%error, "could not read a group from the store");
                "Unknown group".to_owned()
            }
        },
    }
}

/// A contact's name from presage's store (synced from the phone), if it has a usable one.
pub(crate) async fn person_name(store: &SqliteStore, person: &ServiceId) -> Option<String> {
    match store.contact_by_id(person).await {
        Ok(contact) => contact.and_then(|c| convert::display_name(&c.name)),
        Err(error) => {
            tracing::warn!(%error, "could not read a contact from the store");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use presage::libsignal_service::content::ContentBody;
    use presage::proto::{DataMessage, NullMessage};

    use super::*;
    use crate::PresageBackend;
    use crate::convert::tests::{ME, THEM, aci, content, content_to, data, sent_sync};

    /// Opens a store in a temporary directory. A test must end with `store.close()`: a pool
    /// dropped unclosed is closed on sqlx's worker thread, which races the process exit and
    /// can crash the run after the test passed (as in `mirror`'s `Fixture::close`).
    async fn store() -> (tempfile::TempDir, std::path::PathBuf, SqliteStore) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("presage.sqlite");
        let store = PresageBackend::open_store(&path).await.unwrap();
        (dir, path, store)
    }

    fn rt<F: Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    }

    fn other() -> Aci {
        aci("0d4ee1f2-37c3-4a3b-8e7e-5b8a2b1c0f99")
    }

    #[test]
    fn paging_walks_back_through_history_without_gaps() {
        rt(async {
            let (_dir, _path, store) = store().await;
            let them = Thread::Contact(aci(THEM).into());
            // 300 contents, texts both ways and a non-text one every 7th: several scan
            // chunks, so the walk crosses chunk edges.
            let mut expected = Vec::new();
            for i in 1..=300_u64 {
                let at = 1_000 + i;
                let c = if i % 7 == 0 {
                    let mut c =
                        content(aci(THEM), ContentBody::NullMessage(NullMessage::default()));
                    c.metadata.client_timestamp =
                        (std::time::UNIX_EPOCH + std::time::Duration::from_millis(at)).into();
                    c
                } else if i % 2 == 0 {
                    content_to(
                        aci(ME),
                        aci(THEM),
                        ContentBody::DataMessage(data("out", at)),
                    )
                } else {
                    content(aci(THEM), ContentBody::DataMessage(data("in", at)))
                };
                if i % 7 != 0 {
                    expected.push(at);
                }
                store.save_message(&them, c).await.unwrap();
            }

            for page in [1_usize, 7, 50, 100, 101, 500] {
                let mut seen = Vec::new();
                let mut before = None;
                loop {
                    let (texts, more) = texts_before(&store, &them, aci(ME), before, page)
                        .await
                        .unwrap();
                    assert!(texts.len() <= page);
                    assert!(
                        texts.windows(2).all(|w| w[0].sent_at_ms < w[1].sent_at_ms),
                        "oldest first"
                    );
                    let first = texts.first().map(|t| t.sent_at_ms);
                    seen.splice(0..0, texts.iter().map(|t| t.sent_at_ms));
                    if !more {
                        break;
                    }
                    before = first;
                }
                assert_eq!(seen, expected, "page size {page}");
                let unique: HashSet<_> = seen.iter().collect();
                assert_eq!(unique.len(), seen.len());
            }
            presage::store::Store::close(&store).await.unwrap();
        });
    }

    #[test]
    fn unread_counts_texts_from_others_after_the_mark() {
        rt(async {
            let (_dir, _path, store) = store().await;
            let them = Thread::Contact(aci(THEM).into());
            // 250 texts, odd ones from them: three scan chunks.
            for i in 1..=250_u64 {
                let c = if i % 2 == 0 {
                    content_to(aci(ME), aci(THEM), ContentBody::DataMessage(data("out", i)))
                } else {
                    content(aci(THEM), ContentBody::DataMessage(data("in", i)))
                };
                store.save_message(&them, c).await.unwrap();
            }
            let me = aci(ME);
            assert_eq!(unread(&store, &them, me, 0).await.unwrap(), 125);
            assert_eq!(unread(&store, &them, me, 199).await.unwrap(), 25);
            assert_eq!(unread(&store, &them, me, 250).await.unwrap(), 0);

            let read = incoming_between(&store, &them, me, 10, 215, usize::MAX)
                .await
                .unwrap();
            let times: Vec<u64> = read.iter().map(|t| t.sent_at_ms).collect();
            let expected: Vec<u64> = (11..=215).rev().filter(|i| i % 2 == 1).collect();
            assert_eq!(times, expected, "newest first, (after, until]");
            assert!(read.iter().all(|t| !t.from_me));

            let capped = incoming_between(&store, &them, me, 0, 250, 3)
                .await
                .unwrap();
            let times: Vec<u64> = capped.iter().map(|t| t.sent_at_ms).collect();
            assert_eq!(times, [249, 247, 245], "the cap keeps the newest");
            presage::store::Store::close(&store).await.unwrap();
        });
    }

    #[test]
    fn chats_are_listed_from_the_store_newest_first_strangers_included() {
        rt(async {
            let (_dir, path, store) = store().await;
            let me = aci(ME);
            // Nobody is in the contact list: presage only learns contacts from the phone.
            let them = Thread::Contact(aci(THEM).into());
            let stranger = Thread::Contact(other().into());
            let note = Thread::Contact(me.into());
            let key = [5_u8; 32];
            let group = Thread::Group(key);
            let mut in_group = data("grupo", 30);
            in_group.group_v2 = Some(presage::proto::GroupContextV2 {
                master_key: Some(key.to_vec()),
                revision: Some(1),
                ..Default::default()
            });
            store
                .save_message(
                    &them,
                    content(aci(THEM), ContentBody::DataMessage(data("a", 10))),
                )
                .await
                .unwrap();
            store
                .save_message(
                    &stranger,
                    content(other(), ContentBody::DataMessage(data("b", 40))),
                )
                .await
                .unwrap();
            store
                .save_message(&note, content(me, sent_sync(Some(me), data("c", 20))))
                .await
                .unwrap();
            store
                .save_message(
                    &group,
                    content(aci(THEM), ContentBody::DataMessage(in_group)),
                )
                .await
                .unwrap();
            // A chat with no text at all is left out.
            let quiet = Thread::Contact(aci("7e57e57e-0000-4000-8000-000000000001").into());
            store
                .save_message(
                    &quiet,
                    content(aci(THEM), ContentBody::NullMessage(NullMessage::default())),
                )
                .await
                .unwrap();

            let found = threads(&StoreFile::plain(path.clone())).await.unwrap();
            assert_eq!(found.len(), 5, "every thread with a stored content");
            assert_eq!(group_keys(&found).collect::<Vec<_>>(), vec![key]);

            let chats = newest_texts(&store, &StoreFile::plain(path.clone()), me)
                .await
                .unwrap();
            let order: Vec<_> = chats.iter().map(|(chat, _)| *chat).collect();
            assert_eq!(
                order,
                vec![
                    Chat::Direct(other().into()),
                    Chat::Group(key),
                    Chat::NoteToSelf,
                    Chat::Direct(aci(THEM).into()),
                ]
            );
            let (chat, newest) = &chats[2];
            let row = chat_row(&store, chat, newest, 0).await.unwrap();
            assert_eq!(row.id.as_str(), "note-to-self");
            assert_eq!(row.title, "Note to Self");
            assert_eq!(row.last_message_preview.as_deref(), Some("c"));
            let stranger_row = chat_row(&store, &chats[0].0, &chats[0].1, 3).await.unwrap();
            assert_eq!(stranger_row.title, "Unknown");
            assert_eq!(stranger_row.unread_count, 3);
            presage::store::Store::close(&store).await.unwrap();
        });
    }

    #[test]
    fn a_missing_store_lists_nothing_and_creates_nothing() {
        rt(async {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("presage.sqlite");
            assert!(threads(&StoreFile::plain(path.clone())).await.is_err());
            assert!(!path.exists());
        });
    }

    #[test]
    fn messages_carry_names_and_status() {
        rt(async {
            let (_dir, _path, store) = store().await;
            let mut names = Names::default();
            let incoming = convert::text(
                &content(aci(THEM), ContentBody::DataMessage(data("hola", 5))),
                aci(ME),
            )
            .unwrap();
            let m = message(&store, &mut names, aci(ME), incoming)
                .await
                .unwrap();
            assert_eq!(m.sender_name.as_deref(), Some("Unknown"));
            assert_eq!(m.status, None);
            let outgoing = convert::text(
                &content_to(
                    aci(ME),
                    aci(THEM),
                    ContentBody::DataMessage(DataMessage {
                        body: Some("yo".into()),
                        timestamp: Some(6),
                        ..Default::default()
                    }),
                ),
                aci(ME),
            )
            .unwrap();
            let m = message(&store, &mut names, aci(ME), outgoing)
                .await
                .unwrap();
            assert_eq!(m.sender_name, None);
            assert_eq!(m.status, Some(MessageStatus::Sent));
            assert_eq!(m.chat.as_str(), format!("aci:{THEM}"));
            presage::store::Store::close(&store).await.unwrap();
        });
    }

    #[test]
    fn a_quote_links_only_to_a_message_stored_in_the_chat() {
        rt(async {
            let (_dir, _path, store) = store().await;
            let them = Thread::Contact(aci(THEM).into());
            store
                .save_message(
                    &them,
                    content(aci(THEM), ContentBody::DataMessage(data("¿vamos?", 10))),
                )
                .await
                .unwrap();
            let reply_to = |id: u64| {
                let mut reply = data("dale", 20 + id);
                reply.quote = Some(presage::proto::data_message::Quote {
                    id: Some(id),
                    author_aci: Some(aci(THEM).service_id_string()),
                    text: Some("¿vamos?".into()),
                    ..Default::default()
                });
                let c = content_to(aci(ME), aci(THEM), ContentBody::DataMessage(reply));
                convert::text(&c, aci(ME)).unwrap()
            };
            let mut names = Names::default();
            let linked = message(&store, &mut names, aci(ME), reply_to(10))
                .await
                .unwrap()
                .extras
                .quote
                .unwrap();
            assert_eq!(linked.message.map(String::from), Some(format!("10:{THEM}")));
            assert!(!linked.from_me);
            assert_eq!(linked.sender_name.as_deref(), Some("Unknown"));
            let missing = message(&store, &mut names, aci(ME), reply_to(11))
                .await
                .unwrap()
                .extras
                .quote
                .unwrap();
            assert_eq!(missing.message, None, "not on this device");
            assert_eq!(missing.text, "¿vamos?");
            presage::store::Store::close(&store).await.unwrap();
        });
    }
}
