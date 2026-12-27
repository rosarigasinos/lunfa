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
    use std::path::{Path, PathBuf};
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

    /// Lunfa's icon, the same file the packages install (`packaging/linux/`).
    const ICON_SVG: &[u8] =
        include_bytes!("../../../packaging/linux/io.github.rosarigasinos.Lunfa.svg");

    /// The `app_icon` argument of `Notify`. Servers such as mako and dunst draw only this,
    /// not the `desktop-entry` hint's icon. Where a package or Flatpak installed Lunfa's
    /// icon, its theme name ([`crate::identity::APP_ID`]); for a build run from the source
    /// tree, a copy of the icon in the cache directory, as a `file://` URL. "" if neither
    /// (the server draws no icon, as before).
    fn app_icon() -> String {
        let cache = std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")));
        find_app_icon(&data_dirs(), cache.as_deref())
    }

    /// `$XDG_DATA_HOME` then `$XDG_DATA_DIRS`, with the spec's defaults.
    fn data_dirs() -> Vec<PathBuf> {
        let home = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")));
        let dirs = std::env::var("XDG_DATA_DIRS")
            .ok()
            .filter(|d| !d.is_empty())
            .unwrap_or_else(|| String::from("/usr/local/share:/usr/share"));
        home.into_iter()
            .chain(
                dirs.split(':')
                    .map(PathBuf::from)
                    .filter(|p| p.is_absolute()),
            )
            .collect()
    }

    fn find_app_icon(data_dirs: &[PathBuf], cache: Option<&Path>) -> String {
        let id = crate::identity::APP_ID;
        let installed = data_dirs.iter().any(|dir| {
            let apps = dir.join("icons/hicolor");
            apps.join(format!("scalable/apps/{id}.svg")).is_file()
                || apps.join(format!("256x256/apps/{id}.png")).is_file()
                || apps.join(format!("128x128/apps/{id}.png")).is_file()
        });
        if installed {
            return id.to_owned();
        }
        let Some(cache) = cache else {
            return String::new();
        };
        let file = cache.join("lunfa").join(format!("{id}.svg"));
        // Written once, and again only if the icon changed: it's the public app icon,
        // nothing of the person's.
        let fresh = std::fs::read(&file).is_ok_and(|old| old == ICON_SVG);
        let written = fresh
            || file
                .parent()
                .is_some_and(|dir| std::fs::create_dir_all(dir).is_ok())
                && std::fs::write(&file, ICON_SVG).is_ok();
        if written {
            file_url(&file)
        } else {
            tracing::debug!("no place for the notification icon");
            String::new()
        }
    }

    /// A `file://` URL for an absolute path, percent-encoding every byte but the
    /// unreserved ones and `/` (a HOME with spaces, say).
    fn file_url(path: &Path) -> String {
        use std::os::unix::ffi::OsStrExt;
        let mut url = String::from("file://");
        for &b in path.as_os_str().as_bytes() {
            if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
                url.push(char::from(b));
            } else {
                url.push_str(&format!("%{b:02X}"));
            }
        }
        url
    }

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
        /// The `app_icon` argument ([`app_icon`]).
        app_icon: String,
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
                app_icon: app_icon(),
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
                self.app_icon.as_str(),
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

        #[test]
        fn the_notification_icon_is_the_installed_one_or_a_cached_copy() {
            let id = crate::identity::APP_ID;
            let root = tempfile::tempdir().unwrap();
            let share = root.path().join("share");
            let cache = root.path().join("cache");
            // Run from the source tree: a copy in the cache, written once.
            let url = find_app_icon(std::slice::from_ref(&share), Some(&cache));
            let copy = cache.join("lunfa").join(format!("{id}.svg"));
            assert_eq!(url, file_url(&copy));
            assert!(url.starts_with("file:///"), "{url}");
            assert_eq!(std::fs::read(&copy).unwrap(), ICON_SVG);
            assert_eq!(
                find_app_icon(std::slice::from_ref(&share), Some(&cache)),
                url
            );
            // Installed: the theme's name.
            let apps = share.join("icons/hicolor/scalable/apps");
            std::fs::create_dir_all(&apps).unwrap();
            std::fs::write(apps.join(format!("{id}.svg")), ICON_SVG).unwrap();
            assert_eq!(find_app_icon(&[share], Some(&cache)), id);
            assert_eq!(find_app_icon(&[], None), "", "nowhere to look or write");
            assert_eq!(
                file_url(Path::new("/home/a b/ñ.svg")),
                "file:///home/a%20b/%C3%B1.svg"
            );
        }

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

/// One Lunfa per desktop session (Linux): the first start owns Lunfa's name on the session
/// bus and answers `org.freedesktop.Application.Activate`; a second start asks it to show
/// its window and exits. That is how a window closed to the background comes back where
/// there is no tray (Sway without a bar's tray, GNOME without the AppIndicator extension):
/// start Lunfa again from the launcher.
///
/// Spec: <https://specifications.freedesktop.org/desktop-entry-spec/latest/dbus.html>.
#[cfg(target_os = "linux")]
pub(crate) mod activation {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use anyhow::{Context, Result, anyhow};
    use futures_util::StreamExt;
    use qtbridge::QThreadHandle;
    use zbus::fdo::{RequestNameFlags, RequestNameReply};
    use zbus::message::Type as MessageType;
    use zbus::{Connection, MatchRule, MessageStream};

    use crate::hub::UiHub;

    const IFACE: &str = "org.freedesktop.Application";
    /// How long a start waits for the session bus before going on without this.
    const TIMEOUT: Duration = Duration::from_secs(1);

    /// What the first look at the session bus found.
    pub(crate) enum Claim {
        /// This is the first Lunfa: it answers the next ones.
        Ours(Activation),
        /// Another Lunfa had the name, and was asked to show its window.
        Raised,
    }

    /// The bus name's owner. Activations that come before the window exists are kept
    /// for it.
    pub(crate) struct Activation {
        hub: Arc<Mutex<Slot>>,
    }

    impl std::fmt::Debug for Activation {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("Activation").finish_non_exhaustive()
        }
    }

    #[derive(Default)]
    struct Slot {
        hub: Option<QThreadHandle<UiHub>>,
        /// An Activate came before the hub.
        early: bool,
    }

    impl Activation {
        /// Activations from now on raise this hub's window.
        pub(crate) fn attach(&self, hub: QThreadHandle<UiHub>) {
            let Ok(mut slot) = self.hub.lock() else {
                return;
            };
            if std::mem::take(&mut slot.early) {
                hub.invoke_mut(UiHub::raise_window);
            }
            slot.hub = Some(hub);
        }
    }

    /// `name` with dots as slashes: the object path the spec puts the interface at.
    fn object_path(name: &str) -> String {
        format!("/{}", name.replace('.', "/"))
    }

    /// Owns `name` on the session bus, or asks its owner to show its window. `Err` when
    /// there's no session bus: then Lunfa starts as it always did.
    pub(crate) fn claim(name: &'static str) -> Result<Claim> {
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<Claim>>();
        std::thread::Builder::new()
            .name("lunfa-activation".to_owned())
            .spawn(move || run(name, ready_tx))
            .context("could not start the activation thread")?;
        ready_rx
            .recv_timeout(TIMEOUT * 3)
            .map_err(|_| anyhow!("the session bus didn't answer"))?
    }

    fn run(name: &'static str, ready: std::sync::mpsc::Sender<Result<Claim>>) {
        let runtime = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(err) => {
                let _ = ready.send(Err(anyhow!(err).context("no runtime for activation")));
                return;
            }
        };
        runtime.block_on(async move {
            let path = object_path(name);
            let setup = async {
                let conn = Connection::session().await?;
                // Listen before owning the name, so no Activate is missed.
                let rule = MatchRule::builder()
                    .msg_type(MessageType::MethodCall)
                    .interface(IFACE)
                    .path(path.as_str())
                    .build()?;
                let calls = MessageStream::for_match_rule(rule, &conn, None).await?;
                // zbus answers "taken" as an error, not as `Exists`.
                let owned = match conn
                    .request_name_with_flags(name, RequestNameFlags::DO_NOT_QUEUE)
                    .await
                {
                    Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => true,
                    Ok(_) | Err(zbus::Error::NameTaken) => false,
                    Err(err) => return Err(err.into()),
                };
                anyhow::Ok((conn, calls, owned))
            };
            let (conn, calls, owned) = match tokio::time::timeout(TIMEOUT, setup).await {
                Ok(Ok(found)) => found,
                Ok(Err(err)) => {
                    let _ = ready.send(Err(err.context("no session bus for activation")));
                    return;
                }
                Err(_) => {
                    let _ = ready.send(Err(anyhow!("the session bus didn't answer")));
                    return;
                }
            };
            if !owned {
                let raised = conn
                    .call_method(
                        Some(name),
                        path.as_str(),
                        Some(IFACE),
                        "Activate",
                        &(std::collections::HashMap::<&str, zbus::Variant<'_>>::new(),),
                    )
                    .await;
                let _ = ready.send(match raised {
                    Ok(_) => Ok(Claim::Raised),
                    Err(err) => Err(anyhow!(err).context("another Lunfa didn't answer")),
                });
                return;
            }
            let hub = Arc::new(Mutex::new(Slot::default()));
            let _ = ready.send(Ok(Claim::Ours(Activation {
                hub: Arc::clone(&hub),
            })));
            serve(conn, calls, hub).await;
        });
    }

    /// Answers every call to the interface; Activate and Open show the window.
    async fn serve(conn: Connection, mut calls: MessageStream, hub: Arc<Mutex<Slot>>) {
        while let Some(call) = calls.next().await {
            let Ok(call) = call else { continue };
            let header = call.header();
            let member = header.member().map(|m| m.as_str().to_owned());
            if let Err(err) = conn.reply(&header, &()).await {
                tracing::debug!(error = %err, "could not answer an activation");
            }
            if matches!(member.as_deref(), Some("Activate" | "Open")) {
                tracing::info!("another start of Lunfa asked for the window");
                let Ok(mut slot) = hub.lock() else { return };
                match &slot.hub {
                    Some(handle) => handle.invoke_mut(UiHub::raise_window),
                    None => slot.early = true,
                }
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_object_path_is_the_name_with_slashes() {
            assert_eq!(
                object_path("io.github.rosarigasinos.Lunfa"),
                "/io/github/rosarigasinos/Lunfa"
            );
        }
    }
}
