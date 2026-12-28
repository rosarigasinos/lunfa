//! Sends run beside the other commands: a send waits on the network (catching up first,
//! then the server's answer, which a dead connection holds until its keepalive gives
//! up), and that must not hold up opening a chat or marking it read.

#![cfg(test)]

use std::time::Duration;

use lunfa_core::{
    AccountId, AccountSummary, AttachmentBytes, AttachmentId, AttachmentVariant, Backend,
    BackendError, ChatId, ChatSummary, Command, DEMO_ACCOUNT, DEMO_ATTACHMENT_CHAT,
    DEMO_EXAMPLE_CHAT, DEMO_EXAMPLE_MESSAGE, DEMO_SECOND_ACCOUNT, Event, FakeBackend, Message,
    MessageId, MessagePage, RequestId, SendAllowList, Server,
};

/// The demo, with a network that takes [`SEND_TAKES`] to answer a send from
/// [`DEMO_ACCOUNT`] and to report a chat read.
struct SlowSend(FakeBackend);

const SEND_TAKES: Duration = Duration::from_secs(3);

impl Backend for SlowSend {
    fn name(&self) -> &'static str {
        "slow-send"
    }
    fn server(&self) -> Option<Server> {
        None
    }
    async fn accounts(&self) -> Result<Vec<AccountSummary>, BackendError> {
        self.0.accounts().await
    }
    async fn link_device(
        &self,
        _: &str,
        _: bool,
        _: &mut dyn FnMut(String),
    ) -> Result<AccountSummary, BackendError> {
        Err(BackendError::unsupported("not here"))
    }
    async fn chats(&self, account: &AccountId) -> Result<Vec<ChatSummary>, BackendError> {
        self.0.chats(account).await
    }
    async fn messages(
        &self,
        account: &AccountId,
        chat: &ChatId,
        before: Option<&MessageId>,
        limit: u32,
    ) -> Result<MessagePage, BackendError> {
        self.0.messages(account, chat, before, limit).await
    }
    async fn send_text(
        &self,
        account: &AccountId,
        chat: &ChatId,
        text: &str,
    ) -> Result<Message, BackendError> {
        if account.as_str() == DEMO_ACCOUNT {
            tokio::time::sleep(SEND_TAKES).await;
        }
        self.0.send_text(account, chat, text).await
    }
    async fn mark_read(
        &self,
        account: &AccountId,
        chat: &ChatId,
        up_to: &MessageId,
    ) -> Result<(), BackendError> {
        tokio::time::sleep(SEND_TAKES).await;
        self.0.mark_read(account, chat, up_to).await
    }
    async fn load_attachment(
        &self,
        _: &AccountId,
        _: &ChatId,
        _: &MessageId,
        _: &AttachmentId,
        _: AttachmentVariant,
    ) -> Result<AttachmentBytes, BackendError> {
        Err(BackendError::unsupported("not here"))
    }
}

fn account() -> AccountId {
    AccountId::try_from(DEMO_ACCOUNT).unwrap()
}

fn chat() -> ChatId {
    ChatId::try_from(DEMO_EXAMPLE_CHAT).unwrap()
}

#[test]
fn a_slow_send_does_not_hold_up_listing_the_chats() {
    let allow = SendAllowList::anyone();
    let (core, mut events) =
        lunfa_core::Core::spawn_with(allow, || SlowSend(FakeBackend::demo_static())).unwrap();
    let sender = core.sender();
    let text = |request_id, text: &str| Command::SendText {
        request_id: RequestId(request_id),
        account: account(),
        chat: chat(),
        text: text.to_owned(),
        quote: None,
        mentions: Vec::new(),
    };
    sender.submit_blocking(text(1, "first")).unwrap();
    sender.submit_blocking(text(2, "second")).unwrap();
    sender
        .submit_blocking(Command::ListChats {
            request_id: RequestId(3),
            account: account(),
        })
        .unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        // The list comes while both sends still wait on the network.
        let listed_by = tokio::time::Instant::now() + SEND_TAKES / 2;
        let mut sent = Vec::new();
        let mut listed = false;
        while !(listed && sent.len() == 2) {
            let event = tokio::time::timeout(SEND_TAKES * 4, events.recv())
                .await
                .expect("an answer never came")
                .unwrap();
            match event {
                Event::Chats {
                    request_id: RequestId(3),
                    ..
                } => {
                    assert!(
                        tokio::time::Instant::now() < listed_by,
                        "listing the chats waited for the sends"
                    );
                    assert!(sent.is_empty(), "a send answered before the list");
                    listed = true;
                }
                Event::MessageSent {
                    request_id,
                    message,
                    ..
                } => {
                    sent.push((request_id, message.text.clone()));
                }
                Event::Error { request_id, .. } if request_id.is_some() => {
                    panic!("an error answered {request_id:?}: {event:?}")
                }
                _ => {}
            }
        }
        // Sends keep their order.
        assert_eq!(
            sent,
            vec![
                (RequestId(1), "first".to_owned()),
                (RequestId(2), "second".to_owned())
            ]
        );
    });
    core.shutdown().unwrap();
}

/// A forward's new messages reach the UI, ahead of its answer: through the core they
/// were dropped before sends ran beside, so a forwarded message showed only once its
/// chat was opened again.
#[test]
fn a_forward_pushes_its_new_messages_before_its_answer() {
    let (core, mut events) =
        lunfa_core::Core::spawn_with(SendAllowList::anyone(), FakeBackend::demo_static).unwrap();
    core.sender()
        .submit_blocking(Command::ForwardMessage {
            request_id: RequestId(1),
            account: account(),
            chat: chat(),
            message: MessageId::try_from(DEMO_EXAMPLE_MESSAGE).unwrap(),
            to: vec![ChatId::try_from(DEMO_ATTACHMENT_CHAT).unwrap()],
            comment: None,
        })
        .unwrap();
    let mut added = 0;
    loop {
        let event = events.blocking_recv().unwrap();
        match event {
            Event::MessageAdded { message, .. } => {
                assert_eq!(message.chat.as_str(), DEMO_ATTACHMENT_CHAT);
                added += 1;
            }
            Event::Forwarded { sent, failed, .. } => {
                assert!(failed.is_empty(), "{failed:?}");
                assert_eq!(sent.len(), 1);
                break;
            }
            Event::Error {
                request_id: Some(_),
                ..
            } => panic!("{event:?}"),
            _ => {}
        }
    }
    assert_eq!(added, 1, "the forwarded message was not pushed");
    core.shutdown().unwrap();
}

/// Waits for the answers to `ids`, in the order they come, failing on any error answer
/// or if they take longer than `within`.
fn answers(
    events: &mut tokio::sync::mpsc::Receiver<Event>,
    ids: &[u64],
    within: Duration,
) -> Vec<(u64, Duration)> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let start = tokio::time::Instant::now();
    rt.block_on(async {
        let mut got = Vec::new();
        while got.len() < ids.len() {
            let event = tokio::time::timeout(within, events.recv())
                .await
                .expect("an answer never came")
                .unwrap();
            if let Event::Error {
                request_id: Some(_),
                ..
            } = &event
            {
                panic!("{event:?}");
            }
            if let Some(RequestId(id)) = event.request_id()
                && ids.contains(&id)
            {
                got.push((id, start.elapsed()));
            }
        }
        got
    })
}

/// One account's stuck send doesn't hold up another account's.
#[test]
fn one_account_s_slow_send_does_not_hold_up_another_s() {
    let (core, mut events) = lunfa_core::Core::spawn_with(SendAllowList::anyone(), || {
        SlowSend(FakeBackend::demo_static_two_accounts())
    })
    .unwrap();
    let sender = core.sender();
    let send = |request_id, account: &str, chat: &str| Command::SendText {
        request_id: RequestId(request_id),
        account: AccountId::try_from(account).unwrap(),
        chat: ChatId::try_from(chat).unwrap(),
        text: "hola".to_owned(),
        quote: None,
        mentions: Vec::new(),
    };
    sender
        .submit_blocking(send(1, DEMO_ACCOUNT, DEMO_EXAMPLE_CHAT))
        .unwrap();
    sender
        .submit_blocking(send(2, DEMO_SECOND_ACCOUNT, "two-lucas"))
        .unwrap();
    let got = answers(&mut events, &[1, 2], SEND_TAKES * 4);
    assert_eq!(got[0].0, 2, "the second account's send waited: {got:?}");
    assert!(got[0].1 < SEND_TAKES / 2, "{got:?}");
    core.shutdown().unwrap();
}

/// Marking read sends a read sync and receipts, so it can wait on the network too.
#[test]
fn a_slow_read_report_does_not_hold_up_the_chat_list() {
    let (core, mut events) = lunfa_core::Core::spawn_with(SendAllowList::anyone(), || {
        SlowSend(FakeBackend::demo_static())
    })
    .unwrap();
    let sender = core.sender();
    sender
        .submit_blocking(Command::MarkRead {
            request_id: RequestId(1),
            account: account(),
            chat: chat(),
            up_to: MessageId::try_from(DEMO_EXAMPLE_MESSAGE).unwrap(),
        })
        .unwrap();
    sender
        .submit_blocking(Command::ListChats {
            request_id: RequestId(2),
            account: account(),
        })
        .unwrap();
    let got = answers(&mut events, &[1, 2], SEND_TAKES * 4);
    assert_eq!(got[0].0, 2, "the list waited for the read report: {got:?}");
    assert!(got[0].1 < SEND_TAKES / 2, "{got:?}");
    core.shutdown().unwrap();
}
