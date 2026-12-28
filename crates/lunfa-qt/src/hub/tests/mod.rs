//! The hub's tests: a hub wired to a real core on a fake backend, with no Qt running.

use super::*;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use lunfa_core::{
    AccountSummary, Backend, BackendError, ChatSummary, Core, DEMO_ACCOUNT, DEMO_ATTACHMENT,
    DEMO_ATTACHMENT_CHAT, DEMO_ATTACHMENT_MESSAGE, DEMO_EXAMPLE_CHAT, DEMO_SECOND_ACCOUNT,
    FakeBackend, MessagePage, SendAllowList, Server, StartupState, Update,
};

use tokio::sync::mpsc::Receiver;
use tokio::sync::mpsc::error::TryRecvError;

use crate::chats::ChatRow;
use crate::chats::tests::play;
use crate::format::tests::CLOCK;
use crate::models::ModelOp;
use crate::timeline::MessageRow;
use crate::voice::tests::FakeSpeaker;

/// A sink that plays every op onto plain vectors, as the Qt models would.
#[derive(Debug, Clone, Default)]
struct Models {
    chats: Rc<RefCell<Vec<ChatRow>>>,
    messages: Rc<RefCell<Vec<MessageRow>>>,
}

impl ModelSink for Models {
    fn chats(&self, ops: Vec<ModelOp<ChatRow>>) {
        play(&mut self.chats.borrow_mut(), ops);
    }

    fn messages(&self, ops: Vec<ModelOp<MessageRow>>) {
        play(&mut self.messages.borrow_mut(), ops);
    }
}

impl Models {
    fn chat_titles(&self) -> Vec<String> {
        self.chats
            .borrow()
            .iter()
            .map(|r| r.title.clone())
            .collect()
    }

    fn message_count(&self) -> usize {
        self.messages.borrow().len()
    }

    fn newest(&self) -> MessageRow {
        self.messages.borrow().first().cloned().unwrap_or_default()
    }
}

struct Rig {
    hub: UiHub,
    models: Models,
    core: Core,
    events: Receiver<Event>,
    /// Every notification change the hub asked for, in order.
    notes: Rc<RefCell<Vec<NotifyOp>>>,
    /// Where voice notes "play".
    speaker: Rc<RefCell<FakeSpeaker>>,
}

/// Records notification changes instead of showing them.
#[derive(Debug)]
struct Recorder(Rc<RefCell<Vec<NotifyOp>>>);

impl Notifier for Recorder {
    fn apply(&self, ops: Vec<NotifyOp>) {
        self.0.borrow_mut().extend(ops);
    }
}

/// A hub wired to a real core on `backend`. No Qt app runs: qtbridge makes signal
/// emits no-ops until the object is exposed to QML.
fn rig(backend: fn() -> FakeBackend, open_on_start: Option<&str>) -> Rig {
    let (core, events) = Core::spawn(backend).unwrap();
    wire(core, events, open_on_start)
}

/// The demo data, but claiming to talk to Signal's staging servers, so the core
/// guards its sends with the allow-list exactly as it guards presage's.
#[derive(Debug)]
struct OnStaging(FakeBackend);

impl Backend for OnStaging {
    fn name(&self) -> &'static str {
        self.0.name()
    }

    fn server(&self) -> Option<Server> {
        Some(Server::Staging)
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
        account: &AccountId,
        chat: &ChatId,
        text: &str,
    ) -> Result<Message, BackendError> {
        self.0.send_text(account, chat, text).await
    }

    async fn mark_read(
        &self,
        account: &AccountId,
        chat: &ChatId,
        up_to: &MessageId,
    ) -> Result<(), BackendError> {
        self.0.mark_read(account, chat, up_to).await
    }

    async fn next_update(&self) -> Update {
        self.0.next_update().await
    }
}

fn wire(core: Core, events: Receiver<Event>, open_on_start: Option<&str>) -> Rig {
    let models = Models::default();
    let mut hub = UiHub::new(
        core.sender(),
        Box::new(models.clone()),
        Box::new(CLOCK),
        open_on_start.map(|id| ChatId::try_from(id).unwrap()),
        Prefs::default(),
    );
    let notes = Rc::new(RefCell::new(Vec::new()));
    hub.set_notifier(Box::new(Recorder(Rc::clone(&notes))));
    let speaker = Rc::new(RefCell::new(FakeSpeaker::default()));
    hub.set_speaker(Box::new(Rc::clone(&speaker)));
    Rig {
        hub,
        models,
        core,
        events,
        notes,
        speaker,
    }
}

impl Rig {
    /// Feeds events to the hub until the core has been quiet for a while (answers can
    /// lead to new commands, as accounts lead to the chat list).
    fn settle(&mut self) {
        let mut quiet = Duration::ZERO;
        let step = Duration::from_millis(5);
        while quiet < Duration::from_millis(150) {
            match self.events.try_recv() {
                Ok(event) => {
                    self.hub.apply_events(vec![event]);
                    quiet = Duration::ZERO;
                }
                Err(TryRecvError::Empty) => {
                    std::thread::sleep(step);
                    quiet += step;
                }
                Err(TryRecvError::Disconnected) => return,
            }
        }
    }

    fn demo() -> Self {
        let mut rig = rig(FakeBackend::demo_static, None);
        rig.hub.refresh();
        rig.settle();
        rig
    }

    /// Feeds events for `time`, whatever arrives (the live demo's replies), then
    /// settles.
    fn pump_for(&mut self, time: Duration) {
        let end = Instant::now() + time;
        while Instant::now() < end {
            match self.events.try_recv() {
                Ok(event) => self.hub.apply_events(vec![event]),
                Err(TryRecvError::Empty) => std::thread::sleep(Duration::from_millis(5)),
                Err(TryRecvError::Disconnected) => return,
            }
        }
        self.settle();
    }

    /// Feeds events until `done` holds after one of them, for at most `limit`: whether it
    /// did. For the live demo, whose timers a slow runner stretches (#199's typing test
    /// failed on macOS with fixed waits).
    fn pump_until(&mut self, limit: Duration, done: impl Fn(&UiHub) -> bool) -> bool {
        let end = Instant::now() + limit;
        while Instant::now() < end {
            if done(&self.hub) {
                return true;
            }
            match self.events.try_recv() {
                Ok(event) => self.hub.apply_events(vec![event]),
                Err(TryRecvError::Empty) => std::thread::sleep(Duration::from_millis(5)),
                Err(TryRecvError::Disconnected) => break,
            }
        }
        done(&self.hub)
    }

    /// The chat-list row of `chat`.
    fn row(&self, chat: &str) -> ChatRow {
        self.models
            .chats
            .borrow()
            .iter()
            .find(|r| r.key == chat)
            .cloned()
            .unwrap_or_default()
    }

    /// (unread, badge) of `chat`'s row.
    fn badge(&self, chat: &str) -> (i32, String) {
        let row = self.row(chat);
        (row.unread, row.badge)
    }

    /// The mark_read requests waiting for an answer: (chat, up to).
    fn marks_pending(&self) -> Vec<(String, String)> {
        self.hub
            .pending
            .values()
            .filter_map(|p| match p {
                Pending::MarkRead { chat, up_to } => {
                    Some((chat.as_str().to_owned(), up_to.as_str().to_owned()))
                }
                _ => None,
            })
            .collect()
    }

    /// The request id of the one mark_read waiting for an answer.
    fn mark_request(&self) -> RequestId {
        let ids: Vec<RequestId> = self
            .hub
            .pending
            .iter()
            .filter(|(_, p)| matches!(p, Pending::MarkRead { .. }))
            .map(|(id, _)| *id)
            .collect();
        assert_eq!(ids.len(), 1, "{:?}", self.hub.pending);
        ids[0]
    }

    fn marked(&self, chat: &str) -> Option<String> {
        self.hub
            .marked
            .get(&ChatId::try_from(chat).unwrap())
            .map(|id| id.as_str().to_owned())
    }

    /// The demo data behind the send allow-list `allow` (as in
    /// `LUNFA_SEND_ALLOW_LIST`), the way the window runs presage.
    fn on_staging(allow: &str) -> Self {
        let allow = SendAllowList::parse(allow).unwrap();
        let (core, events) =
            Core::spawn_with(allow, || OnStaging(FakeBackend::demo_static())).unwrap();
        let mut rig = wire(core, events, None);
        rig.hub.refresh();
        rig.settle();
        rig
    }

    fn account() -> AccountId {
        AccountId::try_from(DEMO_ACCOUNT).unwrap()
    }

    /// The notifications shown since the last call, as (title, body).
    fn take_shown(&self) -> Vec<(String, String)> {
        self.take_notes()
            .into_iter()
            .filter_map(|op| match op {
                NotifyOp::Show(t) => Some((t.title, t.body)),
                NotifyOp::Close(_) => None,
            })
            .collect()
    }

    fn take_notes(&self) -> Vec<NotifyOp> {
        std::mem::take(&mut *self.notes.borrow_mut())
    }

    /// Delivers `message` as if it had just arrived.
    fn arrive(&mut self, message: Message) {
        self.hub.apply_events(vec![Event::MessageAdded {
            account: Rig::account(),
            message,
        }]);
    }

    fn finish(self) {
        self.core.shutdown().unwrap();
    }
}

fn incoming(id: &str, chat: &str) -> Message {
    Message {
        id: MessageId::try_from(id).unwrap(),
        chat: ChatId::try_from(chat).unwrap(),
        from_me: false,
        sender_name: Some("Martín".into()),
        text: "¿y?".into(),
        sent_at_ms: crate::format::tests::NOW,
        status: None,
        attachments: Vec::new(),
        extras: lunfa_core::MessageExtras::default(),
    }
}

fn from(id: &str, chat: &str, sender: &str, text: &str) -> Message {
    Message {
        sender_name: Some(sender.into()),
        text: text.into(),
        ..incoming(id, chat)
    }
}

mod accounts;
mod attachments;
mod backup;
mod basics;
mod chats;
mod compose;
mod emoji;
mod files;
mod find;
mod forward;
mod gifs;
mod groups;
mod link;
mod lock;
mod messages;
mod new_chat;
mod notifications;
mod receipts;
mod recording;
mod requests;
mod resend;
mod safety;
mod schedule;
mod search;
mod shortcuts;
mod startup;
mod telegram;
mod timer;
mod typing;
mod video;
mod view_once;
mod voice;
