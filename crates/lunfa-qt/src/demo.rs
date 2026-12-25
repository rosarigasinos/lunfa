//! Demo data whose sends always fail (`lunfa --backend demo --demo-fail-sends`).
//!
//! It shows the UI's error path without a network: the bubble turns "Not sent" and the
//! error bar explains why (#60). `cargo smoke` uses it to check that the bar never covers a
//! message. Everything but `send_text` is the plain demo backend.

use lunfa_core::{
    AccountId, AccountSummary, AttachmentBytes, AttachmentId, AttachmentVariant, Backend,
    BackendError, ChatId, ChatSummary, FakeBackend, Message, MessageId, MessagePage, Server,
    Update,
};

/// What a failed demo send says.
pub(crate) const FAILED_SEND_MESSAGE: &str =
    "Not sent: demo sends are switched off (--demo-fail-sends).";

/// The demo backend, but every send fails.
#[derive(Debug)]
pub(crate) struct FailingSends(pub(crate) FakeBackend);

impl Backend for FailingSends {
    fn name(&self) -> &'static str {
        self.0.name()
    }

    fn server(&self) -> Option<Server> {
        self.0.server()
    }

    async fn accounts(&self) -> Result<Vec<AccountSummary>, BackendError> {
        self.0.accounts().await
    }

    async fn link_device(
        &self,
        device_name: &str,
        history: bool,
        on_url: &mut dyn FnMut(String),
    ) -> Result<AccountSummary, BackendError> {
        self.0.link_device(device_name, history, on_url).await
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
        _account: &AccountId,
        _chat: &ChatId,
        _text: &str,
    ) -> Result<Message, BackendError> {
        Err(BackendError::new(FAILED_SEND_MESSAGE))
    }

    async fn mark_read(
        &self,
        account: &AccountId,
        chat: &ChatId,
        up_to: &MessageId,
    ) -> Result<(), BackendError> {
        self.0.mark_read(account, chat, up_to).await
    }

    async fn load_attachment(
        &self,
        account: &AccountId,
        chat: &ChatId,
        message: &MessageId,
        attachment: &AttachmentId,
        variant: AttachmentVariant,
    ) -> Result<AttachmentBytes, BackendError> {
        self.0
            .load_attachment(account, chat, message, attachment, variant)
            .await
    }

    async fn next_update(&self) -> Update {
        self.0.next_update().await
    }
}

#[cfg(test)]
mod tests {
    use lunfa_core::{
        BackendErrorKind, DEMO_ATTACHMENT, DEMO_ATTACHMENT_CHAT, DEMO_ATTACHMENT_MESSAGE,
        DEMO_EXAMPLE_CHAT,
    };

    use super::*;

    /// The demo answers at once, so one poll finishes each call.
    fn block_on<F: Future>(f: F) -> F::Output {
        let mut f = std::pin::pin!(f);
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        match f.as_mut().poll(&mut cx) {
            std::task::Poll::Ready(out) => out,
            std::task::Poll::Pending => panic!("the demo backend should answer at once"),
        }
    }

    #[test]
    fn sends_fail_and_everything_else_is_the_demo() {
        let backend = FailingSends(FakeBackend::demo());
        let accounts = block_on(backend.accounts()).expect("demo accounts");
        let account = &accounts.first().expect("one demo account").id;
        let chats = block_on(backend.chats(account)).expect("demo chats");
        assert!(!chats.is_empty(), "the demo chats are there");

        let chat = ChatId::try_from(DEMO_EXAMPLE_CHAT).expect("a valid chat id");
        let err = block_on(backend.send_text(account, &chat, "hola")).expect_err("sends fail");
        assert_eq!(err.kind, BackendErrorKind::Failed);
        assert_eq!(err.message, FAILED_SEND_MESSAGE);
    }

    /// Attachments load as in the demo. `Backend::load_attachment` has a default body
    /// (`unsupported`), so a missing delegation would still compile.
    #[tokio::test]
    async fn attachments_load_as_in_the_demo() {
        let backend = FailingSends(FakeBackend::demo());
        let accounts = backend.accounts().await.expect("demo accounts");
        let account = &accounts.first().expect("one demo account").id;
        let chat = ChatId::try_from(DEMO_ATTACHMENT_CHAT).expect("a valid chat id");
        let message = MessageId::try_from(DEMO_ATTACHMENT_MESSAGE).expect("a valid message id");
        let attachment = AttachmentId::try_from(DEMO_ATTACHMENT).expect("a valid attachment id");
        let bytes = backend
            .load_attachment(
                account,
                &chat,
                &message,
                &attachment,
                AttachmentVariant::Thumbnail,
            )
            .await
            .expect("the demo thumbnail loads");
        assert!(!bytes.data.is_empty(), "the thumbnail has bytes");
    }
}
