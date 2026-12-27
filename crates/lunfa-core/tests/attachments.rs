//! `load_attachment` through the core (#61): the bytes come back as base64, anything over
//! the cap is refused, and a backend without attachment support says so.

#![cfg(test)]

use lunfa_core::{
    ATTACHMENT_DATA_MAX_BYTES, AccountId, AccountSummary, AttachmentBytes, AttachmentId,
    AttachmentVariant, Backend, BackendError, ChatId, ChatSummary, Command, DEMO_ACCOUNT,
    DEMO_ATTACHMENT, DEMO_ATTACHMENT_CHAT, DEMO_ATTACHMENT_MESSAGE, ErrorCode, Event, FakeBackend,
    Message, MessageId, MessagePage, RequestId, SendAllowList, Server, dispatch,
};

/// Answers every load with `len` bytes of `x`, or answers nothing else.
#[derive(Debug)]
struct Sized(usize);

impl Backend for Sized {
    fn name(&self) -> &'static str {
        "sized"
    }
    fn server(&self) -> Option<Server> {
        None
    }
    async fn accounts(&self) -> Result<Vec<AccountSummary>, BackendError> {
        Ok(Vec::new())
    }
    async fn link_device(
        &self,
        _: &str,
        _: bool,
        _: &mut dyn FnMut(String),
    ) -> Result<AccountSummary, BackendError> {
        Err(BackendError::unsupported("not here"))
    }
    async fn chats(&self, _: &AccountId) -> Result<Vec<ChatSummary>, BackendError> {
        Ok(Vec::new())
    }
    async fn messages(
        &self,
        _: &AccountId,
        _: &ChatId,
        _: Option<&MessageId>,
        _: u32,
    ) -> Result<MessagePage, BackendError> {
        Err(BackendError::unsupported("not here"))
    }
    async fn send_text(&self, _: &AccountId, _: &ChatId, _: &str) -> Result<Message, BackendError> {
        Err(BackendError::unsupported("not here"))
    }
    async fn mark_read(
        &self,
        _: &AccountId,
        _: &ChatId,
        _: &MessageId,
    ) -> Result<(), BackendError> {
        Err(BackendError::unsupported("not here"))
    }
    async fn load_attachment(
        &self,
        _: &AccountId,
        _: &ChatId,
        _: &MessageId,
        _: &AttachmentId,
        _: AttachmentVariant,
    ) -> Result<AttachmentBytes, BackendError> {
        Ok(AttachmentBytes {
            content_type: "application/octet-stream".into(),
            data: vec![b'x'; self.0],
        })
    }
}

/// A backend that keeps the trait's default `load_attachment`.
#[derive(Debug)]
struct Plain(Sized);

impl Backend for Plain {
    fn name(&self) -> &'static str {
        "plain"
    }
    fn server(&self) -> Option<Server> {
        None
    }
    async fn accounts(&self) -> Result<Vec<AccountSummary>, BackendError> {
        self.0.accounts().await
    }
    async fn link_device(
        &self,
        name: &str,
        history: bool,
        on_url: &mut dyn FnMut(String),
    ) -> Result<AccountSummary, BackendError> {
        self.0.link_device(name, history, on_url).await
    }
    async fn chats(&self, account: &AccountId) -> Result<Vec<ChatSummary>, BackendError> {
        self.0.chats(account).await
    }
    async fn messages(
        &self,
        a: &AccountId,
        c: &ChatId,
        b: Option<&MessageId>,
        l: u32,
    ) -> Result<MessagePage, BackendError> {
        self.0.messages(a, c, b, l).await
    }
    async fn send_text(&self, a: &AccountId, c: &ChatId, t: &str) -> Result<Message, BackendError> {
        self.0.send_text(a, c, t).await
    }
    async fn mark_read(
        &self,
        a: &AccountId,
        c: &ChatId,
        m: &MessageId,
    ) -> Result<(), BackendError> {
        self.0.mark_read(a, c, m).await
    }
}

fn load(variant: AttachmentVariant) -> Command {
    Command::LoadAttachment {
        request_id: RequestId(9),
        account: AccountId::try_from(DEMO_ACCOUNT).unwrap(),
        chat: ChatId::try_from(DEMO_ATTACHMENT_CHAT).unwrap(),
        message: MessageId::try_from(DEMO_ATTACHMENT_MESSAGE).unwrap(),
        attachment: AttachmentId::try_from(DEMO_ATTACHMENT).unwrap(),
        variant,
    }
}

fn run(backend: &impl Backend, command: Command) -> Event {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap();
    rt.block_on(dispatch(
        backend,
        &SendAllowList::default(),
        command,
        &mut |_| {},
    ))
}

fn code(event: &Event) -> ErrorCode {
    match event {
        Event::Error { code, .. } => *code,
        other => panic!("expected an error, got {:?}", other.kind()),
    }
}

#[test]
fn bytes_come_back_as_base64_with_the_command_s_ids() {
    let event = run(&Sized(4), load(AttachmentVariant::Full));
    let Event::AttachmentData {
        request_id,
        attachment,
        variant,
        content_type,
        data,
        ..
    } = event
    else {
        panic!("{:?}", event.kind());
    };
    assert_eq!(request_id, RequestId(9));
    assert_eq!(attachment.as_str(), DEMO_ATTACHMENT);
    assert_eq!(variant, AttachmentVariant::Full);
    assert_eq!(content_type, "application/octet-stream");
    assert_eq!(data, "eHh4eA==");
}

#[test]
fn bytes_over_the_cap_are_refused_as_too_large() {
    let cap = usize::try_from(ATTACHMENT_DATA_MAX_BYTES).unwrap();
    assert!(matches!(
        run(&Sized(cap), load(AttachmentVariant::Full)),
        Event::AttachmentData { .. }
    ));
    let event = run(&Sized(cap + 1), load(AttachmentVariant::Full));
    assert_eq!(code(&event), ErrorCode::TooLarge);
}

#[test]
fn a_backend_without_attachments_answers_unsupported() {
    let event = run(&Plain(Sized(1)), load(AttachmentVariant::Thumbnail));
    assert_eq!(code(&event), ErrorCode::Unsupported);
}

#[test]
fn the_demo_answers_a_png_thumbnail() {
    let event = run(
        &FakeBackend::demo_static(),
        load(AttachmentVariant::Thumbnail),
    );
    let Event::AttachmentData {
        content_type, data, ..
    } = event
    else {
        panic!("{:?}", event.kind());
    };
    assert_eq!(content_type, "image/png");
    // "\x89PNG\r\n\x1a\n" in base64.
    assert!(data.starts_with("iVBORw0KGgo"), "not a PNG");
}

/// Loads that take a while, like a CDN download.
#[derive(Debug)]
struct Slow(Sized);

const SLOW_LOAD: std::time::Duration = std::time::Duration::from_millis(400);

impl Backend for Slow {
    fn name(&self) -> &'static str {
        "slow"
    }
    fn server(&self) -> Option<Server> {
        None
    }
    async fn accounts(&self) -> Result<Vec<AccountSummary>, BackendError> {
        self.0.accounts().await
    }
    async fn link_device(
        &self,
        name: &str,
        history: bool,
        url: &mut dyn FnMut(String),
    ) -> Result<AccountSummary, BackendError> {
        self.0.link_device(name, history, url).await
    }
    async fn chats(&self, account: &AccountId) -> Result<Vec<ChatSummary>, BackendError> {
        self.0.chats(account).await
    }
    async fn messages(
        &self,
        a: &AccountId,
        c: &ChatId,
        b: Option<&MessageId>,
        l: u32,
    ) -> Result<MessagePage, BackendError> {
        self.0.messages(a, c, b, l).await
    }
    async fn send_text(&self, a: &AccountId, c: &ChatId, t: &str) -> Result<Message, BackendError> {
        self.0.send_text(a, c, t).await
    }
    async fn mark_read(
        &self,
        a: &AccountId,
        c: &ChatId,
        m: &MessageId,
    ) -> Result<(), BackendError> {
        self.0.mark_read(a, c, m).await
    }
    async fn load_attachment(
        &self,
        a: &AccountId,
        c: &ChatId,
        m: &MessageId,
        id: &AttachmentId,
        v: AttachmentVariant,
    ) -> Result<AttachmentBytes, BackendError> {
        tokio::time::sleep(SLOW_LOAD).await;
        self.0.load_attachment(a, c, m, id, v).await
    }
}

/// Opening a chat must not wait for another chat's thumbnails: attachment loads run beside
/// the other commands, a few at a time, and every one is still answered.
#[test]
fn slow_attachment_loads_do_not_hold_up_other_commands() {
    let (core, mut events) = lunfa_core::Core::spawn(|| Slow(Sized(8))).unwrap();
    let sender = core.sender();
    let started = std::time::Instant::now();
    let loads = 6_u64;
    for id in 0..loads {
        let Command::LoadAttachment {
            account,
            chat,
            message,
            attachment,
            variant,
            ..
        } = load(AttachmentVariant::Thumbnail)
        else {
            unreachable!()
        };
        sender
            .submit_blocking(Command::LoadAttachment {
                request_id: RequestId(100 + id),
                account,
                chat,
                message,
                attachment,
                variant,
            })
            .unwrap();
    }
    sender
        .submit_blocking(Command::Ping {
            request_id: RequestId(1),
        })
        .unwrap();
    let mut answered = Vec::new();
    let mut pong_after = None;
    while answered.len() < usize::try_from(loads).unwrap() {
        match events.blocking_recv().unwrap() {
            Event::Pong { .. } => {
                assert!(answered.is_empty(), "the ping waited for {answered:?}");
                pong_after = Some(started.elapsed());
            }
            Event::AttachmentData { request_id, .. } => answered.push(request_id.0),
            Event::Error {
                request_id: Some(id),
                message,
                ..
            } if id.0 >= 100 => panic!("{message}"),
            _ => {}
        }
    }
    assert!(pong_after.unwrap() < SLOW_LOAD, "{pong_after:?}");
    answered.sort_unstable();
    assert_eq!(answered, (100..100 + loads).collect::<Vec<_>>());
    // Four at a time: six loads take two rounds, not six.
    assert!(started.elapsed() < SLOW_LOAD * 4, "{:?}", started.elapsed());
    core.shutdown().unwrap();
}

/// One connection, as the app database has (`max_connections(1)`): a load holds it
/// across a wait, the way a parked query does, and listing chats needs it too.
#[derive(Debug, Default)]
struct OneConnection {
    connection: tokio::sync::Mutex<()>,
}

impl Backend for OneConnection {
    fn name(&self) -> &'static str {
        "one-connection"
    }
    fn server(&self) -> Option<Server> {
        None
    }
    async fn accounts(&self) -> Result<Vec<AccountSummary>, BackendError> {
        Ok(Vec::new())
    }
    async fn link_device(
        &self,
        _: &str,
        _: bool,
        _: &mut dyn FnMut(String),
    ) -> Result<AccountSummary, BackendError> {
        Err(BackendError::unsupported("not here"))
    }
    async fn chats(&self, _: &AccountId) -> Result<Vec<ChatSummary>, BackendError> {
        let _held = self.connection.lock().await;
        Ok(Vec::new())
    }
    async fn messages(
        &self,
        _: &AccountId,
        _: &ChatId,
        _: Option<&MessageId>,
        _: u32,
    ) -> Result<MessagePage, BackendError> {
        Err(BackendError::unsupported("not here"))
    }
    async fn send_text(&self, _: &AccountId, _: &ChatId, _: &str) -> Result<Message, BackendError> {
        Err(BackendError::unsupported("not here"))
    }
    async fn mark_read(
        &self,
        _: &AccountId,
        _: &ChatId,
        _: &MessageId,
    ) -> Result<(), BackendError> {
        Err(BackendError::unsupported("not here"))
    }
    async fn load_attachment(
        &self,
        _: &AccountId,
        _: &ChatId,
        _: &MessageId,
        _: &AttachmentId,
        _: AttachmentVariant,
    ) -> Result<AttachmentBytes, BackendError> {
        let _held = self.connection.lock().await;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        Ok(AttachmentBytes {
            content_type: "application/octet-stream".into(),
            data: vec![b'x'; 8],
        })
    }
}

/// A load that holds the database connection must keep running while a command waits
/// for that connection: if loads only moved between commands, the command would wait
/// for ever (the live stall of 27/12, where every database call failed until a restart).
#[test]
fn a_load_holding_the_connection_still_finishes_while_a_command_waits_for_it() {
    let (core, mut events) = lunfa_core::Core::spawn(OneConnection::default).unwrap();
    let sender = core.sender();
    sender
        .submit_blocking(load(AttachmentVariant::Full))
        .unwrap();
    // Let the load start and take the connection first.
    std::thread::sleep(std::time::Duration::from_millis(20));
    sender
        .submit_blocking(Command::ListChats {
            request_id: RequestId(2),
            account: AccountId::try_from(DEMO_ACCOUNT).unwrap(),
        })
        .unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (mut loaded, mut listed) = (false, false);
    rt.block_on(async {
        while !(loaded && listed) {
            let event = tokio::time::timeout(std::time::Duration::from_secs(5), events.recv())
                .await
                .expect("the command and the load waited on each other")
                .unwrap();
            match event.request_id() {
                Some(RequestId(9)) => loaded = true,
                Some(RequestId(2)) => listed = true,
                _ => {}
            }
        }
    });
    core.shutdown().unwrap();
}
