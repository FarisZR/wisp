//! The Wisp engine as a blocking API for app code. Every call may touch disk
//! or network, so call it off the main thread.

use std::{path::PathBuf, sync::Arc};

use tokio::{runtime::Runtime, sync::broadcast::error::RecvError};
use wisp_engine::{self as engine, EndpointId, Engine, Event, Network, Source};

uniffi::setup_scaffolding!();

#[derive(Debug, thiserror::Error, uniffi::Error)]
#[uniffi(flat_error)]
pub enum WispError {
    /// The message is written for the user.
    #[error("{0}")]
    Message(String),
}

impl From<anyhow::Error> for WispError {
    fn from(e: anyhow::Error) -> Self {
        // The outermost context is the readable one.
        Self::Message(e.to_string())
    }
}

type Result<T> = std::result::Result<T, WispError>;

#[derive(Clone, Copy, uniffi::Enum)]
pub enum DeviceKind {
    Phone,
    Tablet,
    Laptop,
    Desktop,
}

#[derive(uniffi::Record)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub kind: DeviceKind,
    pub connected: bool,
}

#[derive(Clone, Copy, uniffi::Enum)]
pub enum Phase {
    Connecting,
    Waiting,
    Active,
    Done,
    Failed,
    Cancelled,
}

#[derive(uniffi::Record)]
pub struct Transfer {
    pub id: String,
    pub device_id: String,
    pub device_name: String,
    pub incoming: bool,
    pub phase: Phase,
    pub names: Vec<String>,
    pub file_count: u32,
    pub text: Option<String>,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub direct: bool,
    pub saved: Vec<String>,
    pub error: Option<String>,
}

/// An open file. The engine takes ownership of the descriptor.
#[derive(uniffi::Record)]
pub struct OpenFile {
    pub fd: i32,
    pub name: String,
}

#[uniffi::export(with_foreign)]
pub trait Listener: Send + Sync {
    fn on_devices_changed(&self);
    fn on_paired(&self, device: Device);
    /// Devices were removed; register for push again with the new key.
    fn on_wake_key_changed(&self);
    fn on_transfer(&self, transfer: Transfer);
}

#[derive(uniffi::Object)]
pub struct Wisp {
    engine: Engine,
    runtime: Runtime,
}

/// Whether there is something to deliver, without starting an engine.
#[uniffi::export]
pub fn has_queued(data_dir: String) -> bool {
    engine::queued_for_anyone(data_dir.as_ref())
}

/// Whether an engine would have anything to deliver or announce.
#[uniffi::export]
pub fn needs_sync(data_dir: String) -> bool {
    engine::needs_sync(data_dir.as_ref())
}

#[uniffi::export]
impl Wisp {
    #[uniffi::constructor]
    pub fn start(
        data_dir: String,
        download_dir: String,
        default_name: String,
        kind: DeviceKind,
        listener: Arc<dyn Listener>,
    ) -> Result<Arc<Self>> {
        init_logging();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(anyhow::Error::from)?;
        let engine = runtime.block_on(Engine::start(engine::Config {
            data_dir: data_dir.into(),
            download_dir: download_dir.into(),
            default_name,
            kind: match kind {
                DeviceKind::Phone => engine::DeviceKind::Phone,
                DeviceKind::Tablet => engine::DeviceKind::Tablet,
                DeviceKind::Laptop => engine::DeviceKind::Laptop,
                DeviceKind::Desktop => engine::DeviceKind::Desktop,
            },
            network: Network::Internet { relays: Vec::new() },
            resident: false,
        }))?;
        let mut events = engine.events();
        runtime.spawn(async move {
            loop {
                match events.recv().await {
                    Ok(Event::PeersChanged) => listener.on_devices_changed(),
                    Ok(Event::Paired(peer)) => listener.on_paired(peer.into()),
                    Ok(Event::WakeKeyChanged) => listener.on_wake_key_changed(),
                    Ok(Event::Transfer(t)) => listener.on_transfer((*t).clone().into()),
                    Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => break,
                }
            }
        });
        Ok(Arc::new(Self { engine, runtime }))
    }

    pub fn stop(&self) {
        self.runtime.block_on(self.engine.shutdown());
    }

    pub fn name(&self) -> String {
        self.engine.name()
    }

    pub fn set_name(&self, name: String) {
        let _guard = self.runtime.enter();
        self.engine.set_name(&name);
    }

    pub fn devices(&self) -> Vec<Device> {
        self.engine.peers().into_iter().map(Into::into).collect()
    }

    pub fn transfers(&self) -> Vec<Transfer> {
        self.engine
            .transfers()
            .into_iter()
            .map(|t| (*t).clone().into())
            .collect()
    }

    pub fn clear_finished(&self) {
        self.engine.clear_finished();
    }

    pub fn start_pairing(&self) -> Result<String> {
        Ok(self.runtime.block_on(self.engine.start_pairing())?)
    }

    pub fn stop_pairing(&self) {
        self.engine.stop_pairing();
    }

    pub fn pair(&self, link: String) -> Result<Device> {
        Ok(self.runtime.block_on(self.engine.pair(&link))?.into())
    }

    pub fn unpair(&self, device: String) -> Result<()> {
        let id = parse_id(&device)?;
        self.runtime.block_on(self.engine.unpair(id));
        Ok(())
    }

    pub fn send_text(&self, device: String, text: String) -> Result<String> {
        let _guard = self.runtime.enter();
        Ok(self.engine.send_text(parse_id(&device)?, text)?)
    }

    /// Sends files another app shared with us. Streams that are not plain
    /// files are read to the end first.
    #[cfg(unix)]
    pub fn send_files(&self, device: String, files: Vec<OpenFile>) -> Result<String> {
        use std::os::fd::{FromRawFd, OwnedFd};
        // Take ownership of every descriptor before anything can fail.
        // SAFETY: the caller hands over detached descriptors.
        let files: Vec<_> = files
            .into_iter()
            .map(|f| {
                (
                    std::fs::File::from(unsafe { OwnedFd::from_raw_fd(f.fd) }),
                    f.name,
                )
            })
            .collect();
        let id = parse_id(&device)?;
        let sources = files
            .into_iter()
            .map(|(mut file, name)| {
                if file.metadata()?.is_file() {
                    return Source::from_file(file, name, None);
                }
                let dir = self.engine.spool_dir().join("streams");
                let path = engine::spool(&mut file, &dir, &name)?;
                let copy = std::fs::File::open(&path)?;
                // The open handle keeps the data; parking copies it again
                // only if the transfer outlives the process.
                std::fs::remove_file(&path)?;
                Source::from_file(copy, name, None)
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        let _guard = self.runtime.enter();
        Ok(self.engine.send(id, sources)?)
    }

    pub fn cancel(&self, transfer: String) {
        self.engine.cancel(&transfer);
    }

    /// Copies lent files so the queue survives the end of this process.
    pub fn park(&self) {
        self.engine.park();
    }

    pub fn is_busy(&self) -> bool {
        self.engine.is_busy()
    }

    pub fn vapid_public_key(&self) -> Result<String> {
        Ok(self.engine.vapid_public_key()?)
    }

    pub fn has_wake_target(&self) -> bool {
        self.engine.has_wake_target()
    }

    pub fn set_wake_target(&self, url: String, p256dh: String, auth: String) -> Result<()> {
        let _guard = self.runtime.enter();
        Ok(self.engine.set_wake_target(url, p256dh, auth)?)
    }

    pub fn handle_wake(&self, body: Vec<u8>) -> Result<()> {
        let _guard = self.runtime.enter();
        Ok(self.engine.handle_wake(&body)?)
    }

    pub fn sync(&self) {
        let _guard = self.runtime.enter();
        self.engine.sync();
    }

    pub fn probe(&self) {
        let _guard = self.runtime.enter();
        self.engine.probe();
    }

    pub fn network_changed(&self) {
        self.runtime.block_on(self.engine.network_changed());
    }
}

/// Whether a wake-up only says "I am back" rather than "I have something".
#[uniffi::export]
pub fn wake_is_ready_notice(body: Vec<u8>) -> bool {
    engine::wake_is_ready_notice(&body)
}

fn parse_id(id: &str) -> Result<EndpointId> {
    id.parse()
        .map_err(|_| WispError::Message("Unknown device".into()))
}

impl From<engine::Peer> for Device {
    fn from(p: engine::Peer) -> Self {
        Self {
            id: p.id.to_string(),
            name: p.name,
            kind: match p.kind {
                engine::DeviceKind::Phone => DeviceKind::Phone,
                engine::DeviceKind::Tablet => DeviceKind::Tablet,
                engine::DeviceKind::Laptop => DeviceKind::Laptop,
                engine::DeviceKind::Desktop => DeviceKind::Desktop,
            },
            connected: p.connected,
        }
    }
}

impl From<engine::Transfer> for Transfer {
    fn from(t: engine::Transfer) -> Self {
        Self {
            id: t.id,
            device_id: t.peer.to_string(),
            device_name: t.peer_name,
            incoming: t.direction == engine::Direction::Receive,
            phase: match t.phase {
                engine::Phase::Connecting => Phase::Connecting,
                engine::Phase::Waiting => Phase::Waiting,
                engine::Phase::Active => Phase::Active,
                engine::Phase::Done => Phase::Done,
                engine::Phase::Failed => Phase::Failed,
                engine::Phase::Cancelled => Phase::Cancelled,
            },
            names: t.names,
            file_count: t.file_count as u32,
            text: t.text,
            bytes_done: t.bytes_done,
            bytes_total: t.bytes_total,
            direct: t.direct,
            saved: t
                .saved
                .into_iter()
                .map(|p: PathBuf| p.to_string_lossy().into_owned())
                .collect(),
            error: t.error,
        }
    }
}

fn init_logging() {
    #[cfg(target_os = "android")]
    {
        use tracing_subscriber::prelude::*;
        let filter = if cfg!(debug_assertions) {
            "warn,iroh=error,wisp_engine=debug"
        } else {
            "error,wisp_engine=info"
        };
        let _ = tracing_subscriber::registry()
            .with(tracing_subscriber::EnvFilter::new(filter))
            .with(paranoid_android::layer("wisp"))
            .try_init();
    }
}

/// Lets native networking code read the system's DNS settings.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_fariszr_wisp_Native_init(
    env: jni::JNIEnv,
    _class: jni::objects::JObject,
    context: jni::objects::JObject,
) {
    static CONTEXT: std::sync::OnceLock<jni::objects::GlobalRef> = std::sync::OnceLock::new();
    let (Ok(vm), Ok(global)) = (env.get_java_vm(), env.new_global_ref(&context)) else {
        return;
    };
    let context = global.as_raw().cast();
    if CONTEXT.set(global).is_ok() {
        // SAFETY: the VM outlives us and the context is held by CONTEXT.
        unsafe {
            ndk_context::initialize_android_context(vm.get_java_vm_pointer().cast(), context)
        };
    }
}
