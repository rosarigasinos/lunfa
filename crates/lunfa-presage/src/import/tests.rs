// A synthetic archive built field by field from Backups.proto's numbers, so the tests do
// not share the importer's own structs.

use std::io::Write as _;

use lunfa_core::db::{APP_DB_FILE, DbKey};
use lunfa_core::{AttachmentState, ChatSummary, MessageId};

use super::*;

// One file per kind of history, so PRs adding tests don't collide here.
mod edits;

const ME: [u8; 16] = [1; 16];
pub(crate) const ANA: [u8; 16] = [2; 16];
const NAMELESS: [u8; 16] = [4; 16];
pub(crate) const GROUP_KEY: [u8; 32] = [7; 32];

pub(crate) fn field(out: &mut Vec<u8>, tag: u32, body: &[u8]) {
    prost::encoding::encode_key(tag, prost::encoding::WireType::LengthDelimited, out);
    prost::encoding::encode_varint(u64::try_from(body.len()).unwrap(), out);
    out.extend_from_slice(body);
}

pub(crate) fn number(out: &mut Vec<u8>, tag: u32, value: u64) {
    prost::encoding::encode_key(tag, prost::encoding::WireType::Varint, out);
    prost::encoding::encode_varint(value, out);
}

fn delimited(out: &mut Vec<u8>, message: &[u8]) {
    prost::encoding::encode_varint(u64::try_from(message.len()).unwrap(), out);
    out.extend_from_slice(message);
}

/// One `Frame` with `body` in its `item` field `kind`.
fn frame(out: &mut Vec<u8>, kind: u32, body: &[u8]) {
    let mut frame = Vec::new();
    field(&mut frame, kind, body);
    delimited(out, &frame);
}

pub(crate) fn recipient(out: &mut Vec<u8>, id: u64, kind: u32, body: &[u8]) {
    let mut r = Vec::new();
    number(&mut r, 1, id);
    field(&mut r, kind, body);
    frame(out, 2, &r);
}

pub(crate) fn contact(aci: [u8; 16], system_given: &str) -> Vec<u8> {
    let mut c = Vec::new();
    field(&mut c, 1, &aci);
    number(&mut c, 4, 31_612_345_678); // e164: must never be read
    if !system_given.is_empty() {
        field(&mut c, 18, system_given.as_bytes());
    }
    c
}

fn group(title: &str) -> Vec<u8> {
    let mut blob = Vec::new();
    field(&mut blob, 1, title.as_bytes());
    let mut snapshot = Vec::new();
    field(&mut snapshot, 2, &blob);
    let mut g = Vec::new();
    field(&mut g, 1, &GROUP_KEY);
    field(&mut g, 5, &snapshot);
    g
}

pub(crate) fn chat(out: &mut Vec<u8>, id: u64, recipient: u64) {
    muted_chat(out, id, recipient, None);
}

fn muted_chat(out: &mut Vec<u8>, id: u64, recipient: u64, mute_until_ms: Option<u64>) {
    let mut c = Vec::new();
    number(&mut c, 1, id);
    number(&mut c, 2, recipient);
    if let Some(ms) = mute_until_ms {
        number(&mut c, 6, ms);
    }
    frame(out, 3, &c);
}

pub(crate) struct Item {
    chat: u64,
    author: u64,
    sent: u64,
    expires_in: Option<u64>,
    sms: bool,
    /// 8 incoming (read flag in `read`), 9 outgoing (with `status` tag), 10 directionless.
    direction: u32,
    read: bool,
    status: Option<u32>,
    /// `ChatItem.item` tag and body.
    kind: u32,
    body: Vec<u8>,
    /// Earlier versions of an edited message, oldest first (`ChatItem.revisions`).
    revisions: Vec<Item>,
}

impl Item {
    pub(crate) fn incoming(chat: u64, author: u64, sent: u64, body: Vec<u8>) -> Self {
        Self {
            chat,
            author,
            sent,
            expires_in: None,
            sms: false,
            direction: 8,
            read: false,
            status: None,
            kind: 11,
            body,
            revisions: Vec::new(),
        }
    }

    fn outgoing(chat: u64, sent: u64, status: u32, body: Vec<u8>) -> Self {
        Self {
            direction: 9,
            status: Some(status),
            ..Self::incoming(chat, 1, sent, body)
        }
    }

    pub(crate) fn write(&self, out: &mut Vec<u8>) {
        frame(out, 4, &self.encode());
    }

    fn encode(&self) -> Vec<u8> {
        let mut i = Vec::new();
        number(&mut i, 1, self.chat);
        number(&mut i, 2, self.author);
        number(&mut i, 3, self.sent);
        if let Some(ms) = self.expires_in {
            number(&mut i, 5, ms);
        }
        for revision in &self.revisions {
            field(&mut i, 6, &revision.encode());
        }
        if self.sms {
            number(&mut i, 7, 1);
        }
        let mut details = Vec::new();
        match self.direction {
            8 => {
                number(&mut details, 1, self.sent + 7);
                if self.read {
                    number(&mut details, 3, 1);
                }
            }
            9 => {
                let mut status = Vec::new();
                number(&mut status, 1, 2);
                field(&mut status, self.status.unwrap_or(3), &[]);
                field(&mut details, 1, &status);
                number(&mut details, 2, self.sent + 1);
            }
            _ => {}
        }
        field(&mut i, self.direction, &details);
        field(&mut i, self.kind, &self.body);
        i
    }
}

/// `StandardMessage` with optional text, attachments and reactions.
pub(crate) fn standard(
    text: &str,
    attachments: &[Vec<u8>],
    reactions: &[(u64, &str, u64)],
) -> Vec<u8> {
    let mut m = Vec::new();
    if !text.is_empty() {
        let mut t = Vec::new();
        field(&mut t, 1, text.as_bytes());
        field(&mut m, 2, &t);
    }
    for a in attachments {
        field(&mut m, 3, a);
    }
    for (author, emoji, sent) in reactions {
        let mut r = Vec::new();
        field(&mut r, 1, emoji.as_bytes());
        number(&mut r, 2, *author);
        number(&mut r, 3, *sent);
        field(&mut m, 6, &r);
    }
    m
}

fn file(content_type: &str, name: &str, size: u32, voice: bool) -> Vec<u8> {
    let mut locator = Vec::new();
    field(&mut locator, 1, &[9; 32]); // key
    number(&mut locator, 3, u64::from(size));
    let mut pointer = Vec::new();
    field(&mut pointer, 4, content_type.as_bytes());
    field(&mut pointer, 7, name.as_bytes());
    number(&mut pointer, 8, 640);
    number(&mut pointer, 9, 480);
    field(&mut pointer, 13, &locator);
    let mut a = Vec::new();
    field(&mut a, 1, &pointer);
    if voice {
        number(&mut a, 2, 1);
    }
    a
}

/// BackupInfo, then `frames`, gzipped and padded with zeros like a phone does.
pub(crate) fn archive(frames: &[u8]) -> Vec<u8> {
    let mut plain = Vec::new();
    let mut info = Vec::new();
    number(&mut info, 1, 1);
    delimited(&mut plain, &info);
    plain.extend_from_slice(frames);
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gz.write_all(&plain).unwrap();
    let mut out = gz.finish().unwrap();
    out.extend_from_slice(&[0; 64]);
    out
}

pub(crate) fn sample() -> Vec<u8> {
    let mut f = Vec::new();
    recipient(&mut f, 1, 5, &[]); // Self
    recipient(&mut f, 2, 2, &contact(ANA, "Ana"));
    recipient(&mut f, 3, 3, &group("Asado"));
    recipient(&mut f, 4, 2, &contact(NAMELESS, ""));
    recipient(&mut f, 5, 6, &[]); // Release notes: not imported
    chat(&mut f, 10, 2);
    chat(&mut f, 11, 3);
    chat(&mut f, 12, 1);
    chat(&mut f, 13, 5);

    let mut read = Item::incoming(10, 2, 1000, standard("hola", &[], &[(1, "👍", 1100)]));
    read.read = true;
    read.write(&mut f);
    Item::outgoing(10, 2000, 5, standard("¿todo bien?", &[], &[])).write(&mut f);
    Item::incoming(10, 2, 3000, standard("sí, ¿vos?", &[], &[])).write(&mut f);
    Item::incoming(
        11,
        2,
        4000,
        standard(
            "",
            &[
                file("image/jpeg", "IMG_0001.jpg", 5000, false),
                file("application/pdf", "menu.pdf", 900, false),
            ],
            &[],
        ),
    )
    .write(&mut f);
    Item::incoming(
        11,
        4,
        4500,
        standard("", &[file("audio/aac", "v.aac", 300, true)], &[]),
    )
    .write(&mut f);
    Item::outgoing(12, 5000, 4, standard("comprar yerba", &[], &[])).write(&mut f);

    // Not imported.
    let mut disappearing = Item::incoming(10, 2, 6000, standard("se borra", &[], &[]));
    disappearing.expires_in = Some(60_000);
    disappearing.write(&mut f);
    let mut view_once = Item::incoming(10, 2, 6100, Vec::new());
    view_once.kind = 18;
    view_once.write(&mut f);
    let mut update = Item::incoming(11, 2, 6200, Vec::new());
    update.kind = 15;
    update.write(&mut f);
    Item::incoming(13, 5, 6300, standard("release notes", &[], &[])).write(&mut f);
    Item::incoming(10, 2, 6400, standard("", &[], &[])).write(&mut f);
    let mut sms = Item::incoming(10, 2, 6500, standard("sms", &[], &[]));
    sms.sms = true;
    sms.write(&mut f);
    // A frame whose chat id has the wrong wire type: it alone is skipped.
    let mut bad = Vec::new();
    field(&mut bad, 1, b"not a number");
    frame(&mut f, 4, &bad);
    // History after the bad frame still arrives.
    Item::incoming(10, 2, 7000, standard("después", &[], &[])).write(&mut f);
    archive(&f)
}

pub(crate) async fn open(dir: &tempfile::TempDir) -> AppDb {
    AppDb::open(&dir.path().join(APP_DB_FILE), &DbKey::from_bytes([3; 32]))
        .await
        .unwrap()
}

pub(crate) fn me() -> Aci {
    Aci::from_uuid_bytes(ME)
}

fn chat_of(chats: &[ChatSummary], title: &str) -> ChatSummary {
    chats.iter().find(|c| c.title == title).cloned().unwrap()
}

#[tokio::test]
async fn an_archive_becomes_chats_and_messages() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    let report = import(&*sample(), me(), &db, None).await.unwrap();

    assert_eq!(report.chats, 3);
    assert_eq!(report.messages_inserted, 7);
    assert_eq!(report.messages_merged, 0);
    assert_eq!(report.reactions, 1);
    let skipped: Vec<_> = report.skipped.iter().map(|(k, v)| (*k, *v)).collect();
    assert_eq!(
        skipped,
        [
            ("bad_frame", 1),
            ("disappearing", 1),
            ("empty", 1),
            ("no_chat", 1),
            ("sms", 1),
            ("update", 1),
            ("view_once", 1)
        ]
    );

    let chats = db.chats().await.unwrap();
    let titles: Vec<_> = chats.iter().map(|c| c.title.as_str()).collect();
    assert_eq!(titles, ["Ana", "Note to Self", "Asado"]);

    let ana = chat_of(&chats, "Ana");
    assert_eq!(ana.kind, ChatKind::Direct);
    assert_eq!(
        ana.id,
        Chat::Direct(Aci::from_uuid_bytes(ANA).into()).id().unwrap()
    );
    // Read up to the first message; the last two from Ana are unread.
    assert_eq!(ana.unread_count, 2);
    assert_eq!(ana.last_message_preview.as_deref(), Some("después"));

    let page = db.messages(&ana.id, None, 10).await.unwrap();
    let rows: Vec<_> = page
        .messages
        .iter()
        .map(|m| {
            (
                m.text.as_str(),
                m.from_me,
                m.sender_name.as_deref(),
                m.status,
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            ("hola", false, Some("Ana"), None),
            ("¿todo bien?", true, None, Some(MessageStatus::Delivered)),
            ("sí, ¿vos?", false, Some("Ana"), None),
            ("después", false, Some("Ana"), None),
        ]
    );
    // The same id the presage backend gives the message live.
    let ana_sid: ServiceId = Aci::from_uuid_bytes(ANA).into();
    assert_eq!(
        page.messages.first().unwrap().id,
        convert::message_id(1000, &ana_sid).unwrap()
    );

    let note = chat_of(&chats, "Note to Self");
    assert_eq!(note.kind, ChatKind::NoteToSelf);
    let notes = db.messages(&note.id, None, 10).await.unwrap();
    assert_eq!(
        notes.messages.first().unwrap().status,
        Some(MessageStatus::Sent)
    );
    db.close().await;
}

#[tokio::test]
async fn groups_attachments_and_nameless_contacts() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    import(&*sample(), me(), &db, None).await.unwrap();
    let chats = db.chats().await.unwrap();
    let asado = chat_of(&chats, "Asado");
    assert_eq!(asado.kind, ChatKind::Group);
    assert_eq!(asado.id, Chat::Group(GROUP_KEY).id().unwrap());
    assert_eq!(asado.last_message_preview.as_deref(), Some("Voice message"));

    let page = db.messages(&asado.id, None, 10).await.unwrap();
    let [photo, voice] = page.messages.as_slice() else {
        panic!("expected two messages");
    };
    assert_eq!(photo.sender_name.as_deref(), Some("Ana"));
    assert_eq!(voice.sender_name.as_deref(), Some("Unknown"));
    let got: Vec<_> = photo
        .attachments
        .iter()
        .map(|a| {
            (
                a.content_type.as_str(),
                a.size_bytes,
                a.width,
                a.file_name.as_deref(),
                a.state,
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            // No file name for media (#61); kept for files.
            (
                "image/jpeg",
                5000,
                Some(640),
                None,
                AttachmentState::NotDownloaded
            ),
            (
                "application/pdf",
                900,
                Some(640),
                Some("menu.pdf"),
                AttachmentState::NotDownloaded
            ),
        ]
    );
    let note = voice.attachments.first().unwrap();
    assert!(note.voice_note);
    assert_eq!(note.file_name, None);
    db.close().await;
}

#[tokio::test]
async fn importing_twice_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    import(&*sample(), me(), &db, None).await.unwrap();
    let chats = db.chats().await.unwrap();
    let mut pages = Vec::new();
    for c in &chats {
        pages.push(db.messages(&c.id, None, 50).await.unwrap());
    }

    let again = import(&*sample(), me(), &db, None).await.unwrap();
    assert_eq!(again.messages_inserted, 0);
    assert_eq!(again.messages_merged, 7);
    assert_eq!(again.reactions, 0);
    assert_eq!(db.chats().await.unwrap(), chats);
    for (c, before) in chats.iter().zip(&pages) {
        assert_eq!(&db.messages(&c.id, None, 50).await.unwrap(), before);
    }
    db.close().await;
}

#[tokio::test]
async fn a_message_seen_live_first_merges_with_its_import() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    // The live path saved Ana's chat and her first message, without its text yet.
    let ana_sid: ServiceId = Aci::from_uuid_bytes(ANA).into();
    let ana_chat = Chat::Direct(ana_sid).id().unwrap();
    db.save_chat(&NewChat {
        id: ana_chat.clone(),
        kind: ChatKind::Direct,
        title: "Ana".into(),
    })
    .await
    .unwrap();
    let id: MessageId = convert::message_id(1000, &ana_sid).unwrap();
    db.save_message(&NewMessage {
        id,
        chat: ana_chat.clone(),
        author: recipient_id(ana_sid).unwrap(),
        from_me: false,
        sent_at_ms: 1000,
        received_at_ms: 1001,
        body: None,
        status: None,
        attachments: Vec::new(),
        extras: NewExtras::default(),
    })
    .await
    .unwrap();

    let report = import(&*sample(), me(), &db, None).await.unwrap();
    assert_eq!((report.messages_inserted, report.messages_merged), (6, 1));
    let page = db.messages(&ana_chat, None, 10).await.unwrap();
    assert_eq!(page.messages.len(), 4);
    assert_eq!(page.messages.first().unwrap().text, "hola");
    db.close().await;
}

#[tokio::test]
async fn a_broken_frame_stream_is_an_error_and_keeps_what_was_saved() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    let mut f = Vec::new();
    recipient(&mut f, 2, 2, &contact(ANA, "Ana"));
    chat(&mut f, 10, 2);
    Item::incoming(10, 2, 1000, standard("hola", &[], &[])).write(&mut f);
    // A frame that claims more bytes than follow.
    prost::encoding::encode_varint(50, &mut f);
    f.extend_from_slice(&[0; 10]);
    let err = import(&*archive(&f), me(), &db, None).await.unwrap_err();
    assert!(matches!(err, ImportError::Archive(_)), "{err:?}");
    assert_eq!(db.chats().await.unwrap().len(), 1);
    db.close().await;
}

#[test]
fn names_never_fall_back_to_the_number() {
    let empty = proto::Contact::default();
    assert_eq!(contact_name(&empty), "Unknown");
    let with_username = proto::Contact {
        username: Some("ana.01".into()),
        profile_given_name: Some("Ana".into()),
        profile_family_name: Some("P".into()),
        ..proto::Contact::default()
    };
    assert_eq!(contact_name(&with_username), "Ana P");
    let nickname = proto::Contact {
        nickname: Some(proto::Name {
            given: "Anita".into(),
            family: String::new(),
        }),
        system_given_name: "Ana".into(),
        ..with_username
    };
    assert_eq!(contact_name(&nickname), "Anita");
}

#[test]
fn the_furthest_recipient_sets_the_status() {
    use proto::send_status::Delivery;
    let status = |d: Option<Delivery>| proto::SendStatus { delivery: d };
    let o = proto::Opaque {};
    assert_eq!(send_status(&[]), None);
    assert_eq!(
        send_status(&[
            status(Some(Delivery::Sent(o.clone()))),
            status(Some(Delivery::Read(o.clone()))),
            status(Some(Delivery::Failed(o.clone()))),
        ]),
        Some(MessageStatus::Read)
    );
    assert_eq!(
        send_status(&[status(Some(Delivery::Failed(o.clone())))]),
        Some(MessageStatus::Failed)
    );
    assert_eq!(send_status(&[status(None)]), Some(MessageStatus::Sending));
    assert_eq!(send_status(&[status(Some(Delivery::Skipped(o)))]), None);
}

/// A `BodyRange`: a mention of `aci`, or a style (bold) when `aci` is `None`.
fn body_range(start: u64, length: u64, aci: Option<[u8; 16]>) -> Vec<u8> {
    let mut r = Vec::new();
    number(&mut r, 1, start);
    number(&mut r, 2, length);
    match aci {
        Some(aci) => field(&mut r, 3, &aci),
        None => number(&mut r, 4, 1),
    }
    r
}

/// `StandardMessage` replying to (`target`, archive author `author`, quoted text), with
/// body ranges on its text.
fn reply(
    text: &str,
    ranges: &[Vec<u8>],
    target: Option<u64>,
    author: u64,
    quoted: &str,
    quoted_attachments: usize,
) -> Vec<u8> {
    let mut q = Vec::new();
    if let Some(target) = target {
        number(&mut q, 1, target);
    }
    number(&mut q, 2, author);
    let mut qt = Vec::new();
    field(&mut qt, 1, quoted.as_bytes());
    field(&mut q, 3, &qt);
    for _ in 0..quoted_attachments {
        let mut a = Vec::new();
        field(&mut a, 1, b"image/jpeg");
        field(&mut q, 4, &a);
    }
    let mut t = Vec::new();
    field(&mut t, 1, text.as_bytes());
    for r in ranges {
        field(&mut t, 2, r);
    }
    let mut m = Vec::new();
    field(&mut m, 1, &q);
    field(&mut m, 2, &t);
    m
}

#[tokio::test]
async fn replies_keep_their_quote_and_mentions() {
    let mut f = Vec::new();
    recipient(&mut f, 1, 5, &[]); // Self
    recipient(&mut f, 2, 2, &contact(ANA, "Ana"));
    recipient(&mut f, 3, 3, &group("Asado"));
    chat(&mut f, 11, 3);
    Item::outgoing(11, 1000, 4, standard("¿quién trae el carbón?", &[], &[])).write(&mut f);
    // "￼ yo, y ￼ la carne": U+FFFC placeholders at UTF-16 offsets 0 and 7.
    Item::incoming(
        11,
        2,
        2000,
        reply(
            "\u{fffc} yo, y \u{fffc} la carne",
            &[
                body_range(7, 1, Some(ANA)),
                body_range(0, 1, Some(ME)),
                body_range(2, 2, None),
            ],
            Some(1000),
            1,
            "¿quién trae el carbón?",
            0,
        ),
    )
    .write(&mut f);
    // The phone never found this one's target: no quote, the text stays.
    Item::incoming(11, 2, 3000, reply("dale", &[], None, 2, "algo", 1)).write(&mut f);
    // A quote of a photo, by Ana.
    Item::outgoing(11, 4000, 4, reply("qué lindo", &[], Some(500), 2, "", 1)).write(&mut f);

    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    let report = import(&*archive(&f), me(), &db, None).await.unwrap();
    assert_eq!(report.messages_inserted, 4);
    let chats = db.chats().await.unwrap();
    let asado = chat_of(&chats, "Asado");
    let page = db.messages(&asado.id, None, 10).await.unwrap();
    let [carbon, yo, dale, lindo] = page.messages.as_slice() else {
        panic!("{:?}", page.messages.len());
    };

    let quote = yo.extras.quote.as_ref().unwrap();
    assert_eq!(quote.message.as_ref(), Some(&carbon.id));
    assert!(quote.from_me);
    assert_eq!(quote.text, "¿quién trae el carbón?");
    assert!(!quote.has_attachments);
    let mentions: Vec<_> = yo
        .extras
        .mentions
        .iter()
        .map(|m| (m.start, m.length, m.is_me))
        .collect();
    // In order; the bold range is a style, not a mention.
    assert_eq!(mentions, [(0, 1, true), (7, 1, false)]);
    assert_eq!(yo.extras.mentions.get(1).unwrap().name, "Ana");

    assert!(dale.extras.quote.is_none());
    assert_eq!(dale.text, "dale");

    let photo = lindo.extras.quote.as_ref().unwrap();
    assert!(photo.message.is_none());
    assert!(!photo.from_me);
    assert_eq!(photo.sender_name.as_deref(), Some("Ana"));
    assert!(photo.has_attachments);
    db.close().await;
}

#[tokio::test]
async fn a_history_bigger_than_one_batch_arrives_whole() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    let mut f = Vec::new();
    recipient(&mut f, 2, 2, &contact(ANA, "Ana"));
    chat(&mut f, 10, 2);
    let total = u64::try_from(BATCH_MESSAGES * 2 + 7).unwrap();
    for sent in 1..=total {
        Item::incoming(10, 2, sent * 10, standard("hola", &[], &[])).write(&mut f);
    }
    let report = import(&*archive(&f), me(), &db, None).await.unwrap();
    assert_eq!(report.messages_inserted, total);
    let chats = db.chats().await.unwrap();
    assert_eq!(chats.len(), 1);
    assert_eq!(chats[0].last_activity_ms, total * 10);
    db.close().await;
}

/// `StickerMessage` with an optional emoji and reactions.
mod stickers;

fn sticker(emoji: Option<&str>, reactions: &[(u64, &str, u64)]) -> Vec<u8> {
    let mut s = Vec::new();
    field(&mut s, 1, &[0xaa; 16]); // packId
    field(&mut s, 2, &[0xbb; 32]); // packKey
    number(&mut s, 3, 7); // stickerId
    if let Some(emoji) = emoji {
        field(&mut s, 4, emoji.as_bytes());
    }
    let mut m = Vec::new();
    field(&mut m, 1, &s);
    for (author, emoji, sent) in reactions {
        let mut r = Vec::new();
        field(&mut r, 1, emoji.as_bytes());
        number(&mut r, 2, *author);
        number(&mut r, 3, *sent);
        field(&mut m, 2, &r);
    }
    m
}

fn stickers_and_deletes() -> Vec<u8> {
    let mut f = Vec::new();
    recipient(&mut f, 1, 5, &[]); // Self
    recipient(&mut f, 2, 2, &contact(ANA, "Ana"));
    chat(&mut f, 10, 2);
    let mut s = Item::incoming(10, 2, 1000, sticker(Some("🧉"), &[(1, "❤️", 1100)]));
    s.kind = 13;
    s.write(&mut f);
    let mut bare = Item::outgoing(10, 2000, 4, sticker(None, &[]));
    bare.kind = 13;
    bare.write(&mut f);
    let mut gone = Item::incoming(10, 2, 3000, Vec::new());
    gone.kind = 14; // RemoteDeletedMessage
    gone.write(&mut f);
    let mut by_admin = Item::incoming(10, 2, 4000, Vec::new());
    by_admin.kind = 22; // AdminDeletedMessage
    by_admin.write(&mut f);
    archive(&f)
}

#[tokio::test]
async fn stickers_and_deleted_messages_are_imported_as_live_ones_are() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    let report = import(&*stickers_and_deletes(), me(), &db, None)
        .await
        .unwrap();
    assert_eq!(report.messages_inserted, 4);
    assert_eq!(report.reactions, 1);
    assert!(report.skipped.is_empty(), "{:?}", report.skipped);

    let chats = db.chats().await.unwrap();
    let ana = chat_of(&chats, "Ana");
    let page = db.messages(&ana.id, None, 10).await.unwrap();
    let rows: Vec<_> = page
        .messages
        .iter()
        .map(|m| {
            (
                m.text.as_str(),
                m.from_me,
                m.extras.kind,
                m.extras.deleted,
                m.extras.reactions.len(),
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            ("🧉", false, MessageKind::Sticker, false, 1),
            ("", true, MessageKind::Sticker, false, 0),
            ("", false, MessageKind::Text, true, 0),
            ("", false, MessageKind::Text, true, 0),
        ]
    );
    // The same ids the live path gives them, so a live copy merges.
    let ana_sid: ServiceId = Aci::from_uuid_bytes(ANA).into();
    assert_eq!(
        page.messages[2].id,
        convert::message_id(3000, &ana_sid).unwrap()
    );

    let again = import(&*stickers_and_deletes(), me(), &db, None)
        .await
        .unwrap();
    assert_eq!((again.messages_inserted, again.messages_merged), (0, 4));
    assert_eq!(db.messages(&ana.id, None, 10).await.unwrap(), page);
    db.close().await;
}

#[tokio::test]
async fn a_message_seen_live_then_deleted_in_history_is_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    let ana_sid: ServiceId = Aci::from_uuid_bytes(ANA).into();
    let mut f = Vec::new();
    recipient(&mut f, 1, 5, &[]);
    recipient(&mut f, 2, 2, &contact(ANA, "Ana"));
    chat(&mut f, 10, 2);
    Item::incoming(10, 2, 3000, standard("ups", &[], &[])).write(&mut f);
    import(&*archive(&f), me(), &db, None).await.unwrap();

    let mut f = Vec::new();
    recipient(&mut f, 1, 5, &[]);
    recipient(&mut f, 2, 2, &contact(ANA, "Ana"));
    chat(&mut f, 10, 2);
    let mut gone = Item::incoming(10, 2, 3000, Vec::new());
    gone.kind = 14;
    gone.write(&mut f);
    import(&*archive(&f), me(), &db, None).await.unwrap();

    let id = convert::message_id(3000, &ana_sid).unwrap();
    let message = db.message(&id).await.unwrap().unwrap();
    assert!(message.extras.deleted);
    assert_eq!(message.text, "");
    db.close().await;
}

#[tokio::test]
async fn chats_muted_on_the_phone_stay_muted() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    let mut f = Vec::new();
    recipient(&mut f, 1, 5, &[]);
    recipient(&mut f, 2, 2, &contact(ANA, "Ana"));
    recipient(&mut f, 3, 3, &group("Asado"));
    muted_chat(&mut f, 10, 2, Some(9_000));
    muted_chat(&mut f, 11, 3, Some(lunfa_core::chat::MUTED_FOREVER_MS));
    muted_chat(&mut f, 12, 1, Some(0));
    import(&*archive(&f), me(), &db, None).await.unwrap();

    let chats = db.chats().await.unwrap();
    let mutes: Vec<_> = ["Ana", "Asado", "Note to Self"]
        .iter()
        .map(|title| chat_of(&chats, title).muted_until_ms)
        .collect();
    assert_eq!(
        mutes,
        [Some(9_000), Some(lunfa_core::chat::MUTED_FOREVER_MS), None]
    );
    db.close().await;
}

/// A `MessageAttachment` whose locator has `locator`'s extra fields.
fn located(extra: impl FnOnce(&mut Vec<u8>)) -> proto::MessageAttachment {
    let mut locator = Vec::new();
    number(&mut locator, 3, 5000);
    extra(&mut locator);
    let mut pointer = Vec::new();
    field(&mut pointer, 4, b"image/jpeg");
    field(&mut pointer, 13, &locator);
    let mut a = Vec::new();
    field(&mut a, 1, &pointer);
    proto::MessageAttachment::decode(a.as_slice()).unwrap()
}

#[test]
fn attachments_on_the_transit_cdn_keep_where_they_are_and_how_to_check_them() {
    let on_cdn = |check_tag: u32| {
        located(|l| {
            field(l, 1, &[9; 64]);
            field(l, check_tag, &[6; 32]);
            field(l, 4, b"cdn-key");
            number(l, 5, 3);
        })
    };
    let stored = |a: &proto::MessageAttachment| {
        attachment(a, None)
            .unwrap()
            .pointer
            .map(|p| StoredPointer::decode(p.as_slice()).unwrap())
    };

    // The phone checked the plaintext: a hash of it.
    let hashed = stored(&on_cdn(10)).unwrap();
    let pointer = hashed.pointer.as_ref().unwrap();
    assert_eq!(
        pointer.attachment_identifier,
        Some(AttachmentIdentifier::CdnKey("cdn-key".into()))
    );
    assert_eq!(
        (pointer.cdn_number, pointer.size, pointer.key.as_deref()),
        (Some(3), Some(5000), Some(&[9_u8; 64][..]))
    );
    assert_eq!(pointer.digest, None);
    assert_eq!(hashed.plaintext_hash, Some(vec![6; 32]));

    // Never downloaded on the phone: the sender's digest.
    let digested = stored(&on_cdn(11)).unwrap();
    assert_eq!(digested.pointer.unwrap().digest, Some(vec![6; 32]));
    assert_eq!(digested.plaintext_hash, None);

    // No CDN copy, a short key or nothing to check against: a description only.
    let no_cdn = located(|l| {
        field(l, 1, &[9; 64]);
        field(l, 10, &[6; 32]);
    });
    let short_key = located(|l| {
        field(l, 1, &[9; 32]);
        field(l, 10, &[6; 32]);
        field(l, 4, b"cdn-key");
        number(l, 5, 3);
    });
    let unchecked = located(|l| {
        field(l, 1, &[9; 64]);
        field(l, 4, b"cdn-key");
        number(l, 5, 3);
    });
    for a in [no_cdn, short_key, unchecked] {
        assert_eq!(stored(&a), None);
    }
    // The key never reaches a log.
    assert!(!format!("{:?}", on_cdn(10)).contains("cdn-key"));
}

#[test]
fn a_videos_incremental_mac_is_kept_for_streaming_later() {
    let video = |mac: &[u8], chunk: u64| {
        let mut locator = Vec::new();
        number(&mut locator, 3, 5000);
        field(&mut locator, 1, &[9; 64]);
        field(&mut locator, 11, &[6; 32]);
        field(&mut locator, 4, b"cdn-key");
        number(&mut locator, 5, 3);
        let mut pointer = Vec::new();
        field(&mut pointer, 4, b"video/mp4");
        field(&mut pointer, 5, mac);
        number(&mut pointer, 6, chunk);
        field(&mut pointer, 13, &locator);
        let mut a = Vec::new();
        field(&mut a, 1, &pointer);
        let a = proto::MessageAttachment::decode(a.as_slice()).unwrap();
        let stored = attachment(&a, None).unwrap().pointer.unwrap();
        StoredPointer::decode(stored.as_slice())
            .unwrap()
            .pointer
            .unwrap()
    };
    let kept = video(&[4; 96], 65_536);
    assert_eq!(kept.incremental_mac, Some(vec![4; 96]));
    assert_eq!(kept.chunk_size, Some(65_536));
    // One without the other is no use: neither is kept.
    let no_chunk = video(&[4; 96], 0);
    assert_eq!(
        (no_chunk.incremental_mac, no_chunk.chunk_size),
        (None, None)
    );
    let no_mac = video(&[], 65_536);
    assert_eq!((no_mac.incremental_mac, no_mac.chunk_size), (None, None));
}

// Kept after the other tests (and edits' mod line), so PRs touch different places.
mod calls;
mod requests;
mod stories;
mod timers;
