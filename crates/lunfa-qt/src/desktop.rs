//! The desktop's side of notifications: the [`Notifier`]s that show what
//! [`crate::notify::Notifications`] decides.
//!
//! - [`TrayNotifier`]: the tray icon's message (`SystemTrayIcon.showMessage` in QML). It's
//!   a fallback for Windows and macOS until Lunfa shows native toasts there
//!   (D3, #24; packaging, #49), and for Linux desktops with no notification service.
//!   It shows one message at a time and can't close one.
//! - `dbus::DbusNotifier` (Linux): `org.freedesktop.Notifications` over the session bus,
//!   as Telegram Desktop does outside Flatpak. Each chat's notification is replaced in place
//!   and closed when read; clicking one opens its chat. The notification portal (for
//!   Flatpak) comes with packaging (#49).

use qtbridge::QThreadHandle;

use crate::hub::UiHub;
use crate::notify::{Notifier, NotifyOp};

/// Shows notifications as the tray icon's message, through the hub's `trayMessage` signal.
pub(crate) struct TrayNotifier {
    hub: QThreadHandle<UiHub>,
}

impl TrayNotifier {
    pub(crate) fn new(hub: QThreadHandle<UiHub>) -> Self {
        Self { hub }
    }
}

impl std::fmt::Debug for TrayNotifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrayNotifier").finish_non_exhaustive()
    }
}

impl Notifier for TrayNotifier {
    fn apply(&self, ops: Vec<NotifyOp>) {
        // Only the newest one shows: a tray message can't be replaced or closed.
        let newest = ops.into_iter().rev().find_map(|op| match op {
            NotifyOp::Show(toast) => Some(toast),
            NotifyOp::Close(_) => None,
        });
        if let Some(toast) = newest {
            // Posted, so it runs after the hub's current borrow ends (see models.rs).
            self.hub.invoke_mut(move |hub| hub.show_tray_message(toast));
        }
    }
}

/// The `org.freedesktop.Notifications` client (Linux).
///
/// It runs on a thread of its own with a small tokio runtime: the hub posts [`NotifyOp`]s
/// to it without waiting, and it posts clicks and closes back to the hub through a
/// [`QThreadHandle`]. Spec: <https://specifications.freedesktop.org/notification-spec/>.
#[cfg(target_os = "linux")]
pub(crate) mod dbus {
    use std::collections::HashMap;
    use std::time::Duration;

    use anyhow::{Context, Result, anyhow};
    use futures_util::StreamExt;
    use qtbridge::QThreadHandle;
    use tokio::sync::mpsc;
    use zbus::message::Type as MessageType;
    use zbus::{Connection, MatchRule, Message, MessageStream, Variant};

    use crate::hub::UiHub;
    use crate::notify::{Group, Notifier, NotifyOp, Toast};

    const DEST: &str = "org.freedesktop.Notifications";
    const PATH: &str = "/org/freedesktop/Notifications";
    const IFACE: &str = "org.freedesktop.Notifications";
    /// How long startup waits for the notification service before using the tray instead.
    const CONNECT_TIMEOUT: Duration = Duration::from_secs(1);
    /// The action every server runs when the notification itself is clicked.
    const DEFAULT_ACTION: &str = "default";

    /// Sends notifications to the desktop's notification service.
    #[derive(Debug)]
    pub(crate) struct DbusNotifier {
        ops: mpsc::UnboundedSender<NotifyOp>,
    }

    impl Notifier for DbusNotifier {
        fn apply(&self, ops: Vec<NotifyOp>) {
            for op in ops {
                if self.ops.send(op).is_err() {
                    tracing::warn!("the notification thread is gone; notification dropped");
                    return;
                }
            }
        }
        // The freedesktop spec's `sound-name` and `suppress-sound` hints.
        fn controls_sound(&self) -> bool {
            true
        }
    }

    impl DbusNotifier {
        /// Connects to the session bus and checks a notification service answers.
        ///
        /// # Errors
        ///
        /// When there is no session bus or no notification service, or it doesn't answer
        /// within a second: the caller then falls back to the tray.
        pub(crate) fn start(hub: QThreadHandle<UiHub>) -> Result<Self> {
            let (ops_tx, ops_rx) = mpsc::unbounded_channel();
            let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<()>>();
            std::thread::Builder::new()
                .name("lunfa-notify".to_owned())
                .spawn(move || run(hub, ops_rx, ready_tx))
                .context("could not start the notification thread")?;
            match ready_rx.recv_timeout(CONNECT_TIMEOUT) {
                Ok(Ok(())) => Ok(Self { ops: ops_tx }),
                Ok(Err(err)) => Err(err),
                Err(_) => Err(anyhow!("the notification service did not answer in time")),
            }
        }
    }

    fn run(
        hub: QThreadHandle<UiHub>,
        ops: mpsc::UnboundedReceiver<NotifyOp>,
        ready: std::sync::mpsc::Sender<Result<()>>,
    ) {
        let runtime = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(err) => {
                let _ = ready.send(Err(anyhow!(err).context("no runtime for notifications")));
                return;
            }
        };
        runtime.block_on(async move {
            let session = match Session::connect().await {
                Ok(session) => session,
                Err(err) => {
                    let _ = ready.send(Err(err));
                    return;
                }
            };
            let _ = ready.send(Ok(()));
            session.serve(hub, ops).await;
        });
    }

    /// A connection to the notification service, and what it shows for us.
    struct Session {
        conn: Connection,
        signals: MessageStream,
        markup: bool,
        shown: Shown,
    }

    impl Session {
        async fn connect() -> Result<Self> {
            let conn = Connection::session()
                .await
                .context("no D-Bus session bus")?;
            // Subscribe before anything is shown, so no click is missed.
            let rule = MatchRule::builder()
                .msg_type(MessageType::Signal)
                .interface(IFACE)
                .path(PATH)
                .build()?;
            let signals = MessageStream::for_match_rule(rule, &conn, None)
                .await
                .context("could not subscribe to notification signals")?;
            let reply = conn
                .call_method(Some(DEST), PATH, Some(IFACE), "GetCapabilities", &())
                .await
                .context("no notification service on the session bus")?;
            let caps: Vec<String> = reply.body().deserialize()?;
            tracing::info!(?caps, "notification service found");
            Ok(Self {
                conn,
                signals,
                markup: caps.iter().any(|c| c == "body-markup"),
                shown: Shown::default(),
            })
        }

        async fn serve(
            mut self,
            hub: QThreadHandle<UiHub>,
            mut ops: mpsc::UnboundedReceiver<NotifyOp>,
        ) {
            loop {
                tokio::select! {
                    op = ops.recv() => match op {
                        Some(op) => self.apply(op).await,
                        // The hub is gone: the app is closing.
                        None => return,
                    },
                    signal = self.signals.next() => match signal {
                        Some(Ok(message)) => self.signal(&hub, &message),
                        Some(Err(err)) => tracing::debug!(error = %err, "bad notification signal"),
                        None => {
                            tracing::warn!("lost the session bus; no more notifications");
                            return;
                        }
                    },
                }
            }
        }

        async fn apply(&mut self, op: NotifyOp) {
            match op {
                NotifyOp::Show(toast) => {
                    let replaces = self.shown.id_of(&toast.group).unwrap_or(0);
                    match self.notify(&toast, replaces).await {
                        Ok(id) => self.shown.insert(toast.group, id),
                        Err(err) => tracing::warn!("could not show a notification: {err:#}"),
                    }
                }
                NotifyOp::Close(group) => {
                    if let Some(id) = self.shown.remove_group(&group) {
                        let closed = self
                            .conn
                            .call_method(Some(DEST), PATH, Some(IFACE), "CloseNotification", &(id,))
                            .await;
                        if let Err(err) = closed {
                            tracing::debug!(error = %err, "could not close a notification");
                        }
                    }
                }
            }
        }

        async fn notify(&self, toast: &Toast, replaces: u32) -> Result<u32> {
            let body = if self.markup {
                escape_markup(&toast.body)
            } else {
                toast.body.clone()
            };
            let actions = [DEFAULT_ACTION, "Open"];
            let mut hints: HashMap<&str, Variant<'_>> = HashMap::new();
            hints.insert("category", Variant::from("im.received"));
            // Which app this is, so the server shows Lunfa's icon and settings (D3).
            hints.insert("desktop-entry", Variant::from(crate::identity::APP_ID));
            // The sound theme's message sound, or silence: a server that plays sounds of its
            // own (GNOME, KDE) follows the person's switch. Many (mako, dunst) play none.
            if toast.sound {
                hints.insert("sound-name", Variant::from("message-new-instant"));
            } else {
                hints.insert("suppress-sound", Variant::from(true));
            }
            // -1: the server's default timeout.
            let args = (
                "Lunfa",
                replaces,
                "",
                toast.title.as_str(),
                body.as_str(),
                &actions[..],
                hints,
                -1_i32,
            );
            let reply = self
                .conn
                .call_method(Some(DEST), PATH, Some(IFACE), "Notify", &args)
                .await?;
            Ok(reply.body().deserialize()?)
        }

        /// `ActionInvoked` (clicked) opens the chat; `NotificationClosed` restarts its count.
        fn signal(&mut self, hub: &QThreadHandle<UiHub>, message: &Message) {
            let header = message.header();
            let Some(member) = header.member() else {
                return;
            };
            match member.as_str() {
                "ActionInvoked" => {
                    let Ok((id, action)) = message.body().deserialize::<(u32, String)>() else {
                        return;
                    };
                    if action == DEFAULT_ACTION
                        && let Some(group) = self.shown.group_of(id)
                    {
                        hub.invoke_mut(move |hub| hub.notification_activated(&group));
                    }
                }
                "NotificationClosed" => {
                    let Ok((id, _reason)) = message.body().deserialize::<(u32, u32)>() else {
                        return;
                    };
                    if let Some(group) = self.shown.remove_id(id) {
                        hub.invoke_mut(move |hub| hub.notification_closed(&group));
                    }
                }
                _ => {}
            }
        }
    }

    /// Whether a tray (StatusNotifierItem host) can show Lunfa's icon. Without Qt Widgets,
    /// `Qt.labs.platform`'s tray works on Linux only through a StatusNotifierWatcher on the
    /// session bus, which is what Qt checks too; with none it logs a critical error. Sway with
    /// waybar, KDE and GNOME with the AppIndicator extension have one.
    pub(crate) fn tray_host_available() -> bool {
        let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        else {
            return false;
        };
        runtime.block_on(async {
            let check = async {
                let conn = Connection::session().await?;
                let reply = conn
                    .call_method(
                        Some("org.freedesktop.DBus"),
                        "/org/freedesktop/DBus",
                        Some("org.freedesktop.DBus"),
                        "NameHasOwner",
                        &("org.kde.StatusNotifierWatcher",),
                    )
                    .await?;
                reply.body().deserialize::<bool>()
            };
            match tokio::time::timeout(CONNECT_TIMEOUT, check).await {
                Ok(Ok(found)) => found,
                Ok(Err(err)) => {
                    tracing::debug!(error = %err, "no tray: the session bus didn't answer");
                    false
                }
                Err(_) => false,
            }
        })
    }

    /// Which server id shows which group. Other apps' ids never get in: only ids the server
    /// gave us for a `Notify` are kept.
    #[derive(Debug, Default)]
    pub(super) struct Shown {
        ids: HashMap<Group, u32>,
        groups: HashMap<u32, Group>,
    }

    impl Shown {
        pub(super) fn id_of(&self, group: &Group) -> Option<u32> {
            self.ids.get(group).copied()
        }

        pub(super) fn group_of(&self, id: u32) -> Option<Group> {
            self.groups.get(&id).cloned()
        }

        pub(super) fn insert(&mut self, group: Group, id: u32) {
            if let Some(old) = self.ids.insert(group.clone(), id) {
                self.groups.remove(&old);
            }
            self.groups.insert(id, group);
        }

        pub(super) fn remove_group(&mut self, group: &Group) -> Option<u32> {
            let id = self.ids.remove(group)?;
            self.groups.remove(&id);
            Some(id)
        }

        pub(super) fn remove_id(&mut self, id: u32) -> Option<Group> {
            let group = self.groups.remove(&id)?;
            self.ids.remove(&group);
            Some(group)
        }
    }

    /// Escapes text for servers that read the body as markup (`body-markup`), so a message
    /// can't format, link or hide parts of the notification.
    pub(super) fn escape_markup(text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        for c in text.chars() {
            match c {
                '&' => out.push_str("&amp;"),
                '<' => out.push_str("&lt;"),
                '>' => out.push_str("&gt;"),
                '"' => out.push_str("&quot;"),
                '\'' => out.push_str("&#39;"),
                c => out.push(c),
            }
        }
        out
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use lunfa_core::{AccountId, ChatId};

        fn chat(id: &str) -> Group {
            Group::Chat(
                AccountId::try_from("acc-1").unwrap(),
                ChatId::try_from(id).unwrap(),
            )
        }

        #[test]
        fn markup_is_escaped() {
            assert_eq!(
                escape_markup(r#"<b>hola</b> & "chau" 'x'"#),
                "&lt;b&gt;hola&lt;/b&gt; &amp; &quot;chau&quot; &#39;x&#39;"
            );
            assert_eq!(escape_markup("sin nada"), "sin nada");
        }

        #[test]
        fn ids_and_groups_stay_paired() {
            let mut shown = Shown::default();
            shown.insert(chat("a"), 7);
            assert_eq!(shown.id_of(&chat("a")), Some(7));
            // The server may hand out a new id on replace: the old one is forgotten.
            shown.insert(chat("a"), 9);
            assert_eq!(shown.group_of(7), None);
            assert_eq!(shown.group_of(9), Some(chat("a")));
            shown.insert(Group::All, 10);
            assert_eq!(shown.remove_id(9), Some(chat("a")));
            assert_eq!(shown.id_of(&chat("a")), None);
            assert_eq!(shown.remove_id(9), None, "someone else's id, or gone");
            assert_eq!(shown.remove_group(&Group::All), Some(10));
            assert_eq!(shown.group_of(10), None);
        }
    }
}
