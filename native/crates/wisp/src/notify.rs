//! Desktop notifications for things that happened without the user watching.

use std::{collections::HashMap, path::PathBuf, process::Stdio};

use anyhow::Result;
use futures_util::StreamExt;
use tokio::sync::Mutex;
use wisp_engine::{Direction, Phase, Transfer};
use zbus::{Connection, Variant, object_server::InterfaceRef, proxy};

use crate::bus::{Service, title};

#[proxy(
    interface = "org.freedesktop.Notifications",
    default_service = "org.freedesktop.Notifications",
    default_path = "/org/freedesktop/Notifications"
)]
trait Notifications {
    #[allow(clippy::too_many_arguments)]
    fn notify(
        &self,
        app_name: &str,
        replaces_id: u32,
        app_icon: &str,
        summary: &str,
        body: &str,
        actions: &[&str],
        hints: HashMap<&str, Variant<'_>>,
        expire_timeout: i32,
    ) -> zbus::Result<u32>;

    #[zbus(signal)]
    fn action_invoked(&self, id: u32, action: String) -> zbus::Result<()>;

    #[zbus(signal)]
    fn notification_closed(&self, id: u32, reason: u32) -> zbus::Result<()>;
}

#[proxy(
    interface = "org.freedesktop.FileManager1",
    default_service = "org.freedesktop.FileManager1",
    default_path = "/org/freedesktop/FileManager1"
)]
trait FileManager {
    fn show_items(&self, uris: &[String], startup_id: &str) -> zbus::Result<()>;
}

enum Subject {
    Files(Vec<PathBuf>),
    Text(String),
}

pub struct Notifier {
    proxy: NotificationsProxy<'static>,
    files: FileManagerProxy<'static>,
    service: InterfaceRef<Service>,
    open: Mutex<HashMap<u32, Subject>>,
    /// Shown while a transfer waits, and replaced once it is through.
    waiting: Mutex<HashMap<String, u32>>,
}

impl Notifier {
    pub async fn new(bus: &Connection, service: InterfaceRef<Service>) -> Result<Self> {
        Ok(Self {
            proxy: NotificationsProxy::new(bus).await?,
            files: FileManagerProxy::new(bus).await?,
            service,
            open: Default::default(),
            waiting: Default::default(),
        })
    }

    async fn show(
        &self,
        replaces: u32,
        summary: &str,
        body: &str,
        actions: &[&str],
    ) -> Option<u32> {
        let hints = HashMap::from([("desktop-entry", Variant::from(crate::bus::NAME))]);
        let icon = crate::bus::NAME;
        match self
            .proxy
            .notify(
                "Wisp",
                replaces,
                icon,
                summary,
                &escape(body),
                actions,
                hints,
                -1,
            )
            .await
        {
            Ok(id) => Some(id),
            Err(e) => {
                tracing::debug!("no notification: {e}");
                None
            }
        }
    }

    pub async fn transfer(&self, t: &Transfer) {
        let peer = &t.peer_name;
        let replaces = match t.phase {
            Phase::Connecting | Phase::Active => return,
            _ => self.waiting.lock().await.remove(&t.id).unwrap_or(0),
        };
        match (t.direction, t.phase) {
            (Direction::Receive, Phase::Done) => {
                let (body, actions, subject) = match &t.text {
                    Some(text) if is_link(text) => (
                        text.clone(),
                        vec!["default", "Open", "copy", "Copy"],
                        Subject::Text(text.trim().into()),
                    ),
                    Some(text) => (
                        text.chars().take(300).collect(),
                        vec!["copy", "Copy"],
                        Subject::Text(text.clone()),
                    ),
                    None => (
                        title(t),
                        vec!["default", "Open", "show", "Show in Files"],
                        Subject::Files(t.saved.clone()),
                    ),
                };
                if let Some(id) = self
                    .show(replaces, &format!("From {peer}"), &body, &actions)
                    .await
                {
                    self.open.lock().await.insert(id, subject);
                }
            }
            (Direction::Send, Phase::Waiting) => {
                let summary = format!("Waiting for {peer}");
                let body = format!("{} will be sent once it can be reached", title(t));
                if let Some(id) = self.show(replaces, &summary, &body, &[]).await {
                    self.waiting.lock().await.insert(t.id.clone(), id);
                }
            }
            // Only worth saying if we said earlier that it would take a while.
            (Direction::Send, Phase::Done) if replaces != 0 => {
                self.show(replaces, &format!("Sent to {peer}"), &title(t), &[])
                    .await;
            }
            (_, Phase::Failed) => {
                let verb = if t.direction == Direction::Send {
                    "send to"
                } else {
                    "receive from"
                };
                let body = t.error.clone().unwrap_or_default();
                self.show(replaces, &format!("Could not {verb} {peer}"), &body, &[])
                    .await;
            }
            _ => {}
        }
    }

    pub async fn paired(&self, name: &str) {
        self.show(
            0,
            "Device paired",
            &format!("{name} can now send files to this computer"),
            &[],
        )
        .await;
    }

    pub async fn run(&self) -> Result<()> {
        let mut invoked = self.proxy.receive_action_invoked().await?;
        let mut closed = self.proxy.receive_notification_closed().await?;
        loop {
            tokio::select! {
                Some(signal) = invoked.next() => {
                    let args = signal.args()?;
                    if let Some(subject) = self.open.lock().await.remove(&args.id) {
                        self.act(subject, &args.action).await;
                    }
                }
                Some(signal) = closed.next() => {
                    // The shell may report the click after the closing.
                    let id = signal.args()?.id;
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    if let Some(Some(signal)) = futures_util::FutureExt::now_or_never(invoked.next()) {
                        let args = signal.args()?;
                        if let Some(subject) = self.open.lock().await.remove(&args.id) {
                            self.act(subject, &args.action).await;
                        }
                    }
                    self.open.lock().await.remove(&id);
                }
                else => return Ok(()),
            }
        }
    }

    async fn act(&self, subject: Subject, action: &str) {
        match (subject, action) {
            (Subject::Text(text), "copy") => {
                let _ = Service::copy_requested(self.service.signal_emitter(), &text).await;
            }
            (Subject::Text(link), _) => open(&link),
            (Subject::Files(paths), "show") => {
                let uris: Vec<_> = paths.iter().map(|p| to_uri(p)).collect();
                if self.files.show_items(&uris, "").await.is_err()
                    && let Some(folder) = paths.first().and_then(|p| p.parent())
                {
                    open(&folder.to_string_lossy());
                }
            }
            (Subject::Files(paths), _) => match paths.as_slice() {
                [one] => open(&one.to_string_lossy()),
                [first, ..] => open(&first.parent().unwrap_or(first).to_string_lossy()),
                [] => {}
            },
        }
    }
}

fn open(target: &str) {
    let child = std::process::Command::new("xdg-open")
        .arg(target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    if let Ok(mut child) = child {
        std::thread::spawn(move || child.wait());
    }
}

fn is_link(text: &str) -> bool {
    let text = text.trim();
    (text.starts_with("https://") || text.starts_with("http://"))
        && !text.contains(char::is_whitespace)
}

/// Notification bodies are markup.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn to_uri(path: &std::path::Path) -> String {
    let mut uri = String::from("file://");
    for &b in std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str()) {
        if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
            uri.push(b as char);
        } else {
            uri.push_str(&format!("%{b:02X}"));
        }
    }
    uri
}
