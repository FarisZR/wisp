use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail};
use data_encoding::HEXLOWER;
use futures_util::StreamExt;
use iroh::{
    Endpoint, EndpointAddr, EndpointId, RelayMode, TransportAddr,
    endpoint::{
        Connection, ConnectionError, QuicTransportConfig, RecvStream, SendStream, VarInt, presets,
    },
};
use iroh_mdns_address_lookup::{DiscoveryEvent, MdnsAddressLookup};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::{
    Config, Event, Network, Peer, Source, Transfer, files,
    pairing::PairLink,
    proto::{self, ALPN_LINK, ALPN_PAIR, DeviceInfo, Msg, Wake, WakeTarget},
    store::{PeerRecord, Queued, QueuedFile, Store, load_or_create_key},
    transfer::Job,
    wake::{self, PushResult, Urgency},
};

const DIAL_TIMEOUT: Duration = Duration::from_secs(10);
/// How long to look for a peer that can only be dialled.
const LINK_TIMEOUT: Duration = Duration::from_secs(20);
/// A sleeping phone needs time for the push, its start, and its dial back.
const WAKE_TIMEOUT: Duration = Duration::from_secs(45);
const REPLY_TIMEOUT: Duration = Duration::from_secs(8);
const IDLE_LINK: Duration = Duration::from_secs(60);
/// A wake-up is stored by the push service until delivered, so repeating it
/// is a safety net, not the mechanism.
const WAKE_REPEAT_MIN: Duration = Duration::from_secs(45);
const WAKE_REPEAT_MAX: Duration = Duration::from_secs(6 * 3600);
const READY_INTERVAL: Duration = Duration::from_secs(10 * 60);
/// An interrupted transfer counts as live this long before the host may
/// shut down and leave the rest to the queue.
const STALL_GRACE: Duration = Duration::from_secs(75);
const SCOUT_AFTER: Duration = Duration::from_millis(1500);
const RELAY_WAIT: Duration = Duration::from_secs(4);
const LINGER: Duration = Duration::from_secs(8);
const STREAM_WINDOW: u32 = 8 * 1024 * 1024;

/// The peer answered that it does not know us.
#[derive(Debug)]
pub(crate) struct NotPaired;
impl std::fmt::Display for NotPaired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("no longer paired")
    }
}
impl std::error::Error for NotPaired {}

#[derive(Clone)]
pub struct Engine {
    pub(crate) inner: Arc<Inner>,
}

pub(crate) struct Inner {
    pub config: Config,
    pub store: Mutex<Store>,
    endpoint: Endpoint,
    http: reqwest::Client,
    links: Mutex<HashMap<EndpointId, Connection>>,
    linked: broadcast::Sender<EndpointId>,
    dialing: Mutex<HashMap<EndpointId, Arc<tokio::sync::Mutex<()>>>>,
    wakes: Mutex<HashMap<EndpointId, (Instant, Duration)>>,
    readied: Mutex<HashMap<EndpointId, Instant>>,
    pub jobs: Mutex<Vec<Arc<Job>>>,
    pub events: broadcast::Sender<Event>,
    pairing_secret: Mutex<Option<[u8; 16]>>,
    pending: AtomicUsize,
    last_activity: Mutex<Instant>,
    started: tokio::time::Instant,
    pub shutdown: CancellationToken,
}

/// Keeps [`Engine::is_busy`] true while background work is under way.
pub(crate) struct Pending(Arc<Inner>);
impl Drop for Pending {
    fn drop(&mut self) {
        self.0.pending.fetch_sub(1, Ordering::Relaxed);
        self.0.touch();
    }
}

impl Engine {
    pub async fn start(config: Config) -> Result<Self> {
        let key = load_or_create_key(&config.data_dir)?;
        let mut store = Store::open(&config.data_dir)?;
        std::fs::create_dir_all(&config.download_dir)
            .with_context(|| format!("cannot use {}", config.download_dir.display()))?;
        files::clean_partials(&config.download_dir);

        let transport = QuicTransportConfig::builder()
            .stream_receive_window(VarInt::from_u32(STREAM_WINDOW))
            .receive_window(VarInt::from_u32(2 * STREAM_WINDOW))
            .send_window(u64::from(STREAM_WINDOW))
            .max_idle_timeout(Some(Duration::from_secs(20).try_into()?))
            .build();
        let builder = match &config.network {
            Network::Internet { relays } if relays.is_empty() => Endpoint::builder(presets::N0),
            Network::Internet { relays } => {
                Endpoint::builder(presets::N0).relay_mode(RelayMode::custom(relays.iter().cloned()))
            }
            Network::Local => Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Disabled),
        };
        let endpoint = builder
            .secret_key(key)
            .alpns(vec![ALPN_LINK.to_vec(), ALPN_PAIR.to_vec()])
            .transport_config(transport)
            .bind()
            .await
            .context("could not open a network socket")?;
        if matches!(config.network, Network::Internet { .. }) {
            // Finds peers on the same network without the internet. The library
            // would ask every 700 ms, which is far too chatty for a daemon.
            match MdnsAddressLookup::builder()
                .discovery_cadence(if config.resident {
                    Duration::from_secs(120)
                } else {
                    Duration::from_secs(1)
                })
                .build(endpoint.id())
            {
                Ok(mdns) => endpoint.address_lookup()?.add(mdns),
                Err(e) => warn!("local discovery is off: {e}"),
            }
        }
        let http = reqwest::Client::builder()
            .tls_backend_preconfigured(endpoint.tls_config().clone())
            .connect_timeout(Duration::from_secs(4))
            .timeout(Duration::from_secs(8))
            .build()?;

        let queue = std::mem::take(&mut store.state.queue);
        let inner = Arc::new(Inner {
            config,
            store: Mutex::new(store),
            endpoint,
            http,
            links: Default::default(),
            linked: broadcast::channel(64).0,
            dialing: Default::default(),
            wakes: Default::default(),
            readied: Default::default(),
            jobs: Default::default(),
            events: broadcast::channel(1024).0,
            pairing_secret: Default::default(),
            pending: AtomicUsize::new(0),
            last_activity: Mutex::new(Instant::now()),
            started: tokio::time::Instant::now(),
            shutdown: CancellationToken::new(),
        });
        tokio::spawn(inner.clone().accept_loop());
        for queued in queue {
            inner.resume(queued);
        }
        Ok(Self { inner })
    }

    /// Closes connections cleanly. Unfinished transfers stay queued.
    pub async fn shutdown(&self) {
        self.inner.shutdown.cancel();
        self.inner.endpoint.close().await;
    }

    pub fn events(&self) -> broadcast::Receiver<Event> {
        self.inner.events.subscribe()
    }

    pub fn id(&self) -> EndpointId {
        self.inner.endpoint.id()
    }

    pub fn name(&self) -> String {
        self.inner.name()
    }

    pub fn download_dir(&self) -> &Path {
        &self.inner.config.download_dir
    }

    /// Renames this device; peers see it on the next connection.
    pub fn set_name(&self, name: &str) {
        let name = clean_name(name);
        {
            let mut store = self.inner.store.lock().unwrap();
            store.state.name = (!name.is_empty()).then_some(name);
            store.save_logged();
        }
        self.inner.greet_linked();
    }

    pub fn peers(&self) -> Vec<Peer> {
        let links = self.inner.links.lock().unwrap();
        let store = self.inner.store.lock().unwrap();
        store
            .state
            .peers
            .iter()
            .map(|p| Peer {
                id: p.id,
                name: p.name.clone(),
                kind: p.kind,
                connected: links.contains_key(&p.id),
            })
            .collect()
    }

    pub fn transfers(&self) -> Vec<Arc<Transfer>> {
        self.inner
            .jobs
            .lock()
            .unwrap()
            .iter()
            .map(|j| j.snapshot())
            .collect()
    }

    /// Forgets finished transfers. The files stay.
    pub fn clear_finished(&self) {
        self.inner
            .jobs
            .lock()
            .unwrap()
            .retain(|j| !j.snapshot().phase.is_final());
    }

    /// Opens this device for pairing and returns the link to show. Each link
    /// works once, until [`Engine::stop_pairing`] or the next link.
    pub async fn start_pairing(&self) -> Result<String> {
        let secret: [u8; 16] = rand::random();
        *self.inner.pairing_secret.lock().unwrap() = Some(secret);
        PairLink::new(self.inner.addr().await, secret).encode()
    }

    pub fn stop_pairing(&self) {
        *self.inner.pairing_secret.lock().unwrap() = None;
    }

    /// Pairs with the device that shows `link`.
    pub async fn pair(&self, link: &str) -> Result<Peer> {
        let _pending = self.inner.pending();
        let link = PairLink::decode(link)?;
        if link.addr.id == self.id() {
            bail!("This is the code of this device. Scan the one on the other device");
        }
        let conn = tokio::time::timeout(
            LINK_TIMEOUT,
            self.inner.endpoint.connect(link.addr, ALPN_PAIR),
        )
        .await
        .ok()
        .and_then(Result::ok)
        .context("Could not reach the other device. Keep its code on screen and check that both devices are online")?;
        let exchange = async {
            let (mut send, mut recv) = conn.open_bi().await?;
            let me = self.inner.device_info(self.inner.addr().await);
            let secret = HEXLOWER.encode(&link.secret);
            proto::write_msg(&mut send, &Msg::Pair { secret, device: me }).await?;
            proto::read_msg(&mut recv).await
        };
        let reply = tokio::time::timeout(REPLY_TIMEOUT, exchange).await;
        let Ok(Ok(Msg::Paired { device })) = reply else {
            bail!("The pairing code has expired. Show a new one on the other device");
        };
        let peer = self.inner.add_peer(conn.remote_id(), device)?;
        conn.close(proto::CLOSE_NORMAL, b"paired");
        Ok(peer)
    }

    pub async fn unpair(&self, id: EndpointId) {
        let link = self.inner.links.lock().unwrap().get(&id).cloned();
        for job in self.inner.jobs.lock().unwrap().iter() {
            if job.peer == id {
                job.cancel.cancel();
            }
        }
        if let Some(conn) = link {
            let _ = tokio::time::timeout(Duration::from_secs(2), async {
                let (mut send, _recv) = conn.open_bi().await?;
                proto::write_msg(&mut send, &Msg::Unpair).await?;
                send.finish()?;
                let _ = send.stopped().await;
                anyhow::Ok(())
            })
            .await;
        }
        self.inner.remove_peer(&id);
    }

    /// Sends files and folders.
    pub fn send_paths(&self, peer: EndpointId, paths: &[PathBuf]) -> Result<String> {
        self.send(peer, files::collect(paths)?)
    }

    /// Sends files that are already open.
    pub fn send(&self, peer: EndpointId, sources: Vec<Source>) -> Result<String> {
        if sources.is_empty() {
            bail!("there are no files to send");
        }
        self.inner.enqueue(peer, new_id(), sources, None)
    }

    pub fn send_text(&self, peer: EndpointId, text: String) -> Result<String> {
        if text.len() > 4 * 1024 * 1024 {
            bail!("this text is too long, send it as a file");
        }
        self.inner.enqueue(peer, new_id(), Vec::new(), Some(text))
    }

    /// Folder for data that must be copied before it can be sent.
    pub fn spool_dir(&self) -> PathBuf {
        spool_dir(&self.inner.config.data_dir)
    }

    pub fn cancel(&self, transfer: &str) {
        let jobs = self.inner.jobs.lock().unwrap().clone();
        for job in jobs {
            if job.id == transfer {
                job.cancel.cancel();
                if job.try_cancel_idle(&self.inner) {
                    let key = format!("{}-{}", job.peer.fmt_short(), job.id);
                    let _ = std::fs::remove_dir_all(files::partial_dir(
                        &self.inner.config.download_dir,
                        &key,
                    ));
                    let _ = std::fs::remove_dir(
                        self.inner.config.download_dir.join(files::PARTIAL_DIR),
                    );
                }
            }
        }
    }

    /// Makes unfinished outgoing transfers independent of this process by
    /// copying anything that was only lent to it. Call before shutting down.
    pub fn park(&self) {
        let jobs = self.inner.jobs.lock().unwrap().clone();
        for job in jobs {
            if let Err(e) = job.park(&self.spool_dir()) {
                warn!("could not keep transfer for later: {e:#}");
            }
        }
        self.inner.save_queue();
    }

    /// True while stopping the engine would interrupt something.
    pub fn is_busy(&self) -> bool {
        self.inner.pending.load(Ordering::Relaxed) > 0
            || self.inner.last_activity.lock().unwrap().elapsed() < LINGER
            || self
                .inner
                .jobs
                .lock()
                .unwrap()
                .iter()
                .any(|j| j.is_live(STALL_GRACE))
    }

    /// The key to register with a push service. Created on first use.
    pub fn vapid_public_key(&self) -> Result<String> {
        wake::vapid_public(&self.inner.store.lock().unwrap().vapid()?)
    }

    /// Whether peers can wake this device.
    pub fn has_wake_target(&self) -> bool {
        self.inner.store.lock().unwrap().state.wake.is_some()
    }

    /// Stores where this device can be woken and tells every peer.
    pub fn set_wake_target(&self, url: String, p256dh: String, auth: String) -> Result<()> {
        {
            let mut store = self.inner.store.lock().unwrap();
            let vapid_pkcs8 = store.vapid()?;
            let target = WakeTarget {
                url,
                p256dh,
                auth,
                vapid_pkcs8,
            };
            if store.state.wake.as_ref() == Some(&target) {
                return Ok(());
            }
            store.state.wake = Some(target);
            store
                .state
                .peers
                .iter_mut()
                .for_each(|p| p.informed = false);
            store.save()?;
        }
        self.inner.greet_linked();
        self.sync();
        Ok(())
    }

    /// Reaches out to peers that still lack our current wake target.
    pub fn sync(&self) {
        let stale: Vec<_> = {
            let store = self.inner.store.lock().unwrap();
            if store.state.wake.is_none() {
                return;
            }
            store
                .state
                .peers
                .iter()
                .filter(|p| !p.informed)
                .map(|p| p.id)
                .collect()
        };
        for id in stale {
            self.inner.clone().spawn_link(id, true);
        }
    }

    /// Dials every peer once, so the UI can show who is there right now.
    pub fn probe(&self) {
        let ids: Vec<_> = self
            .peers()
            .iter()
            .filter(|p| !p.connected)
            .map(|p| p.id)
            .collect();
        for id in ids {
            self.inner.clone().spawn_link(id, false);
        }
    }

    /// Handles the decrypted body of a wake-up push.
    pub fn handle_wake(&self, body: &[u8]) -> Result<()> {
        let wake: Wake = serde_json::from_slice(body)?;
        let id = wake.from.id;
        let wants_us = {
            let mut store = self.inner.store.lock().unwrap();
            let peer = store
                .peer_mut(&id)
                .context("wake-up from an unknown device")?;
            if !wake.from.is_empty() {
                peer.addr = wake.from;
            }
            peer.wake.is_some()
        };
        debug!(peer = %id.fmt_short(), ready = wake.ready, "woken");
        let inner = self.inner.clone();
        let pending = inner.pending();
        tokio::spawn(async move {
            let _pending = pending;
            if let Err(e) = inner.link(id, false).await {
                debug!("could not reach the device that woke us: {e:#}");
                // It may be asleep again by now, so return the favour.
                if !wake.ready && wants_us {
                    inner.push_wake(id, true, Urgency::High).await;
                }
            }
        });
        Ok(())
    }

    /// Tells sleeping peers that this device is reachable again. Call after
    /// start and after resuming from suspend.
    pub fn announce_ready(&self) {
        let ids: Vec<_> = {
            let store = self.inner.store.lock().unwrap();
            let mut readied = self.inner.readied.lock().unwrap();
            store
                .state
                .peers
                .iter()
                .filter(|p| p.wake.is_some())
                .map(|p| p.id)
                .filter(|id| {
                    let due = readied.get(id).is_none_or(|t| t.elapsed() > READY_INTERVAL);
                    if due {
                        readied.insert(*id, Instant::now());
                    }
                    due
                })
                .collect()
        };
        for id in ids {
            let inner = self.inner.clone();
            tokio::spawn(async move { inner.push_wake(id, true, Urgency::Normal).await });
        }
    }

    /// The platform saw the network change; Android does not let native code
    /// notice by itself.
    pub async fn network_changed(&self) {
        self.inner.endpoint.network_change().await;
    }
}

impl Inner {
    pub fn emit(&self, event: Event) {
        let _ = self.events.send(event);
    }

    pub fn touch(&self) {
        *self.last_activity.lock().unwrap() = Instant::now();
    }

    pub fn pending(self: &Arc<Self>) -> Pending {
        self.pending.fetch_add(1, Ordering::Relaxed);
        Pending(self.clone())
    }

    fn name(&self) -> String {
        let store = self.store.lock().unwrap();
        store
            .state
            .name
            .clone()
            .unwrap_or_else(|| clean_name(&self.config.default_name))
    }

    /// Our address. A new engine gets a moment to find its relay; without the
    /// internet there is none to wait for.
    async fn addr(&self) -> EndpointAddr {
        if matches!(self.config.network, Network::Internet { .. }) {
            let deadline = self.started + RELAY_WAIT;
            let _ = tokio::time::timeout_at(deadline, self.endpoint.online()).await;
        }
        compact(self.endpoint.addr())
    }

    fn device_info(&self, addr: EndpointAddr) -> DeviceInfo {
        let name = self.name();
        let wake = self.store.lock().unwrap().state.wake.clone();
        DeviceInfo {
            name,
            kind: self.config.kind,
            addr,
            wake,
        }
    }

    /// For greetings: whatever address is known now, so that a phone that was
    /// just woken does not wait for its relay before it can receive.
    fn device_info_now(&self) -> DeviceInfo {
        self.device_info(compact(self.endpoint.addr()))
    }

    // Peers

    fn add_peer(&self, id: EndpointId, device: DeviceInfo) -> Result<Peer> {
        let peer = {
            let mut store = self.store.lock().unwrap();
            store.state.peers.retain(|p| p.id != id);
            let record = PeerRecord {
                id,
                name: clean_name(&device.name),
                kind: device.kind,
                addr: EndpointAddr {
                    id,
                    addrs: device.addr.addrs,
                },
                wake: device.wake,
                informed: true,
            };
            let peer = Peer {
                id,
                name: record.name.clone(),
                kind: record.kind,
                connected: false,
            };
            store.state.peers.push(record);
            store.save()?;
            peer
        };
        info!(peer = %id.fmt_short(), name = peer.name, "paired");
        self.emit(Event::Paired(peer.clone()));
        self.emit(Event::PeersChanged);
        Ok(peer)
    }

    fn remove_peer(&self, id: &EndpointId) {
        {
            let mut store = self.store.lock().unwrap();
            let before = store.state.peers.len();
            store.state.peers.retain(|p| p.id != *id);
            if store.state.peers.len() == before {
                return;
            }
            // The removed device could still wake us with the old key.
            if store.state.wake.take().is_some() {
                store.state.vapid_pkcs8 = None;
                store
                    .state
                    .peers
                    .iter_mut()
                    .for_each(|p| p.informed = false);
            }
            store.save_logged();
        }
        if let Some(conn) = self.links.lock().unwrap().remove(id) {
            conn.close(proto::CLOSE_NOT_PAIRED, b"unpaired");
        }
        self.emit(Event::WakeKeyChanged);
        self.emit(Event::PeersChanged);
    }

    fn update_peer(&self, id: &EndpointId, mut device: DeviceInfo, sent_wake: &Option<WakeTarget>) {
        let renamed = {
            let mut store = self.store.lock().unwrap();
            let informed = store.state.wake == *sent_wake;
            let Some(peer) = store.peer_mut(id) else {
                return;
            };
            // It may not have found its relay yet; the last one is likely right.
            if device.addr.relay_urls().next().is_none() {
                let relay = peer.addr.relay_urls().next().cloned();
                device.addr.addrs.extend(relay.map(TransportAddr::Relay));
            }
            let name = clean_name(&device.name);
            let renamed = peer.name != name || peer.kind != device.kind;
            let changed = renamed
                || peer.addr.addrs != device.addr.addrs
                || peer.wake != device.wake
                || peer.informed != informed;
            if !changed {
                return;
            }
            peer.name = name;
            peer.kind = device.kind;
            peer.addr = EndpointAddr {
                id: *id,
                addrs: device.addr.addrs,
            };
            peer.wake = device.wake;
            peer.informed = informed;
            store.save_logged();
            renamed
        };
        if renamed {
            self.emit(Event::PeersChanged);
        }
    }

    // Connections

    async fn accept_loop(self: Arc<Self>) {
        while let Some(incoming) = self.endpoint.accept().await {
            let this = self.clone();
            tokio::spawn(async move {
                let Ok(conn) = incoming.await else { return };
                if conn.alpn() == ALPN_PAIR {
                    if let Err(e) = this.host_pairing(&conn).await {
                        debug!("pairing refused: {e:#}");
                        conn.close(proto::CLOSE_NOT_PAIRED, b"refused");
                    }
                } else if this.store.lock().unwrap().peer(&conn.remote_id()).is_some() {
                    this.adopt(conn);
                } else {
                    conn.close(proto::CLOSE_NOT_PAIRED, b"not paired");
                }
            });
        }
    }

    async fn host_pairing(self: &Arc<Self>, conn: &Connection) -> Result<()> {
        let _pending = self.pending();
        let work = async {
            let (mut send, mut recv) = conn.accept_bi().await?;
            let Msg::Pair { secret, device } = proto::read_msg(&mut recv).await? else {
                bail!("unexpected message");
            };
            let offered = HEXLOWER.decode(secret.as_bytes())?;
            // Fetched first: taking the secret must be the last thing that
            // can fail, or a hiccup would burn the code on screen.
            let me = self.device_info(self.addr().await);
            {
                let mut expected = self.pairing_secret.lock().unwrap();
                match *expected {
                    Some(e) if constant_time_eq(&e, &offered) => *expected = None,
                    _ => bail!("wrong or expired code"),
                }
            }
            proto::write_msg(&mut send, &Msg::Paired { device: me }).await?;
            send.finish()?;
            self.add_peer(conn.remote_id(), device)?;
            anyhow::Ok(())
        };
        tokio::time::timeout(REPLY_TIMEOUT, work).await??;
        let _ = tokio::time::timeout(Duration::from_secs(3), conn.closed()).await;
        Ok(())
    }

    pub fn live(&self, id: &EndpointId) -> Option<Connection> {
        self.links
            .lock()
            .unwrap()
            .get(id)
            .filter(|c| c.close_reason().is_none())
            .cloned()
    }

    /// Serves a connection to a paired device until it closes.
    fn adopt(self: &Arc<Self>, conn: Connection) {
        let id = conn.remote_id();
        debug!(peer = %id.fmt_short(), "linked");
        self.links.lock().unwrap().insert(id, conn.clone());
        self.wakes.lock().unwrap().remove(&id);
        self.touch();
        let _ = self.linked.send(id);
        self.emit(Event::PeersChanged);

        let this = self.clone();
        tokio::spawn(async move {
            let mut idle_since = Instant::now();
            loop {
                tokio::select! {
                    stream = conn.accept_bi() => match stream {
                        Ok((send, recv)) => {
                            idle_since = Instant::now();
                            let this = this.clone();
                            let conn = conn.clone();
                            tokio::spawn(async move {
                                if let Err(e) = this.serve(&conn, send, recv).await {
                                    debug!(peer = %conn.remote_id().fmt_short(), "stream ended: {e:#}");
                                }
                            });
                        }
                        Err(e) => {
                            debug!(peer = %id.fmt_short(), "link closed: {e}");
                            break;
                        }
                    },
                    _ = tokio::time::sleep(IDLE_LINK / 2), if this.config.resident => {
                        if this.jobs.lock().unwrap().iter().any(|j| j.peer == id && j.is_live(STALL_GRACE)) {
                            idle_since = Instant::now();
                        } else if idle_since.elapsed() > IDLE_LINK {
                            conn.close(proto::CLOSE_NORMAL, b"idle");
                        }
                    }
                }
            }
            {
                let mut links = this.links.lock().unwrap();
                if links
                    .get(&id)
                    .is_some_and(|c| c.stable_id() == conn.stable_id())
                {
                    links.remove(&id);
                }
            }
            this.emit(Event::PeersChanged);
        });
    }

    async fn serve(
        self: &Arc<Self>,
        conn: &Connection,
        mut send: SendStream,
        mut recv: RecvStream,
    ) -> Result<()> {
        let id = conn.remote_id();
        let first = tokio::time::timeout(REPLY_TIMEOUT * 2, proto::read_msg(&mut recv)).await??;
        // The peer may have been removed while the connection was open.
        if self.store.lock().unwrap().peer(&id).is_none() {
            conn.close(proto::CLOSE_NOT_PAIRED, b"not paired");
            return Ok(());
        }
        match first {
            Msg::Hello { device } => {
                let me = self.device_info_now();
                let sent = me.wake.clone();
                proto::write_msg(&mut send, &Msg::Hello { device: me }).await?;
                send.finish()?;
                self.update_peer(&id, device, &sent);
            }
            Msg::Offer(offer) => self.receive(conn, send, recv, offer).await?,
            Msg::Unpair => self.remove_peer(&id),
            _ => bail!("unexpected message"),
        }
        Ok(())
    }

    /// Returns a connection to `id`: the current one, one we dial, or one the
    /// peer opens because `wake` pushed it awake.
    pub async fn link(self: &Arc<Self>, id: EndpointId, wake: bool) -> Result<Connection> {
        if let Some(conn) = self.live(&id) {
            return Ok(conn);
        }
        let gate = self.dialing.lock().unwrap().entry(id).or_default().clone();
        let _gate = gate.lock().await;
        let mut linked = self.linked.subscribe();
        if let Some(conn) = self.live(&id) {
            return Ok(conn);
        }
        let can_wake = {
            let store = self.store.lock().unwrap();
            store.peer(&id).ok_or(NotPaired)?.wake.is_some()
        };
        let wake = wake && can_wake;
        let inbound = async {
            loop {
                match linked.recv().await {
                    Ok(who) if who == id => {
                        if let Some(conn) = self.live(&id) {
                            return conn;
                        }
                    }
                    Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => std::future::pending().await,
                }
            }
        };
        let dial = async {
            loop {
                match self.dial(id).await {
                    Ok(conn) => return Ok(conn),
                    Err(e) if e.is::<NotPaired>() => return Err(e),
                    Err(e) => debug!(peer = %id.fmt_short(), "dial failed: {e:#}"),
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        };
        let scout = async {
            if self.config.resident && matches!(self.config.network, Network::Internet { .. }) {
                // Most of the time the address we know is right.
                tokio::time::sleep(SCOUT_AFTER).await;
                match self.scout(id).await {
                    Ok(conn) => return conn,
                    Err(e) => debug!("local search is off: {e:#}"),
                }
            }
            std::future::pending().await
        };
        let push = async {
            if wake {
                for pause in [1, 3, 9] {
                    if self.push_wake(id, false, Urgency::High).await {
                        break;
                    }
                    tokio::time::sleep(Duration::from_secs(pause)).await;
                }
            }
            std::future::pending::<()>().await
        };
        tokio::select! {
            conn = inbound => Ok(conn),
            conn = dial => conn,
            conn = scout => Ok(conn),
            _ = push => unreachable!(),
            _ = tokio::time::sleep(if wake { WAKE_TIMEOUT } else { LINK_TIMEOUT }) => {
                Err(anyhow!("not reachable"))
            }
        }
    }

    async fn dial(self: &Arc<Self>, id: EndpointId) -> Result<Connection> {
        let addr = {
            let store = self.store.lock().unwrap();
            store.peer(&id).ok_or(NotPaired)?.addr.clone()
        };
        self.dial_at(addr).await
    }

    /// Asks the local network where `id` is until it answers. A daemon hardly
    /// ever asks otherwise, so this finds a peer that got a new address while
    /// there is no internet to look it up.
    async fn scout(self: &Arc<Self>, id: EndpointId) -> Result<Connection> {
        let mdns = MdnsAddressLookup::builder()
            .advertise(false)
            .discovery_cadence(Duration::from_secs(1))
            .build(self.endpoint.id())?;
        let mut found = mdns.subscribe().await;
        while let Some(event) = found.next().await {
            if let DiscoveryEvent::Discovered { endpoint_info, .. } = event
                && endpoint_info.endpoint_id == id
                && let Ok(conn) = self.dial_at(endpoint_info.to_endpoint_addr()).await
            {
                return Ok(conn);
            }
        }
        bail!("search ended")
    }

    async fn dial_at(self: &Arc<Self>, addr: EndpointAddr) -> Result<Connection> {
        let id = addr.id;
        let conn =
            tokio::time::timeout(DIAL_TIMEOUT, self.endpoint.connect(addr, ALPN_LINK)).await??;
        if let Err(e) = self.greet(&conn).await {
            if is_not_paired(&conn) {
                self.remove_peer(&id);
                return Err(NotPaired.into());
            }
            conn.close(proto::CLOSE_NORMAL, b"no greeting");
            return Err(e);
        }
        self.adopt(conn.clone());
        Ok(conn)
    }

    /// Swaps names, addresses and wake targets.
    async fn greet(&self, conn: &Connection) -> Result<()> {
        let work = async {
            let me = self.device_info_now();
            let sent = me.wake.clone();
            let (mut send, mut recv) = conn.open_bi().await?;
            proto::write_msg(&mut send, &Msg::Hello { device: me }).await?;
            send.finish()?;
            let Msg::Hello { device } = proto::read_msg(&mut recv).await? else {
                bail!("unexpected message");
            };
            self.update_peer(&conn.remote_id(), device, &sent);
            Ok(())
        };
        tokio::time::timeout(REPLY_TIMEOUT, work).await?
    }

    fn greet_linked(self: &Arc<Self>) {
        for conn in self.links.lock().unwrap().values() {
            let (this, conn) = (self.clone(), conn.clone());
            tokio::spawn(async move {
                let _ = this.greet(&conn).await;
            });
        }
    }

    fn spawn_link(self: Arc<Self>, id: EndpointId, wake: bool) {
        let pending = self.pending();
        tokio::spawn(async move {
            let _pending = pending;
            if let Err(e) = self.link(id, wake).await {
                debug!(peer = %id.fmt_short(), "no link: {e:#}");
            }
        });
    }

    /// Returns false when it is worth trying again soon.
    async fn push_wake(&self, id: EndpointId, ready: bool, urgency: Urgency) -> bool {
        let Some(target) = self
            .store
            .lock()
            .unwrap()
            .peer(&id)
            .and_then(|p| p.wake.clone())
        else {
            return true;
        };
        if !ready {
            let mut wakes = self.wakes.lock().unwrap();
            let now = Instant::now();
            let next = match wakes.get(&id) {
                Some((at, gap)) if now.duration_since(*at) < *gap => return true,
                Some((_, gap)) => (*gap * 4).min(WAKE_REPEAT_MAX),
                None => WAKE_REPEAT_MIN,
            };
            wakes.insert(id, (now, next));
        }
        let body = serde_json::to_vec(&Wake {
            from: self.addr().await,
            ready,
        })
        .expect("addresses always serialise");
        match wake::push(&self.http, &target, &body, urgency).await {
            Ok(PushResult::Sent) => debug!(peer = %id.fmt_short(), ready, "wake-up sent"),
            Ok(PushResult::Gone) => {
                info!(peer = %id.fmt_short(), "wake-up address expired");
                let mut store = self.store.lock().unwrap();
                if let Some(peer) = store.peer_mut(&id)
                    && peer.wake.as_ref() == Some(&target)
                {
                    peer.wake = None;
                    store.save_logged();
                }
            }
            Err(e) => {
                warn!(peer = %id.fmt_short(), "wake-up failed: {e:#}");
                if !ready {
                    self.wakes.lock().unwrap().remove(&id);
                }
                return false;
            }
        }
        true
    }

    /// Resolves when `id` connects, for transfers that wait for it.
    pub async fn until_linked(&self, id: EndpointId) {
        let mut linked = self.linked.subscribe();
        if self.live(&id).is_some() {
            return;
        }
        loop {
            match linked.recv().await {
                Ok(who) if who == id => return,
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
        std::future::pending().await
    }

    /// Resolves when the peer has made a newer link than `conn`.
    pub async fn replaced(&self, conn: &Connection) {
        let id = conn.remote_id();
        let mut linked = self.linked.subscribe();
        loop {
            if self
                .live(&id)
                .is_some_and(|c| c.stable_id() != conn.stable_id())
            {
                return;
            }
            if let Err(broadcast::error::RecvError::Closed) = linked.recv().await {
                std::future::pending().await
            }
        }
    }

    pub fn drop_link(&self, conn: &Connection) {
        conn.close(proto::CLOSE_NORMAL, b"stalled");
        let mut links = self.links.lock().unwrap();
        if links
            .get(&conn.remote_id())
            .is_some_and(|c| c.stable_id() == conn.stable_id())
        {
            links.remove(&conn.remote_id());
        }
    }

    // Queue

    fn enqueue(
        self: &Arc<Self>,
        peer: EndpointId,
        id: String,
        sources: Vec<Source>,
        text: Option<String>,
    ) -> Result<String> {
        let name = {
            let store = self.store.lock().unwrap();
            store
                .peer(&peer)
                .context("this device is not paired")?
                .name
                .clone()
        };
        let job = Job::outgoing(id.clone(), peer, name, sources, text);
        self.add_job(job.clone());
        self.save_queue();
        self.emit(Event::Transfer(job.snapshot()));
        tokio::spawn(self.clone().run_outgoing(job));
        Ok(id)
    }

    fn resume(self: &Arc<Self>, queued: Queued) {
        let sources: Result<Vec<_>> = queued
            .files
            .iter()
            .map(|f| Source::open(&f.path, f.name.clone()))
            .collect();
        match sources {
            Ok(sources) => {
                if let Err(e) = self.enqueue(queued.peer, queued.id, sources, queued.text) {
                    warn!("dropping a queued transfer: {e:#}");
                }
            }
            Err(e) => {
                let name = self
                    .store
                    .lock()
                    .unwrap()
                    .peer(&queued.peer)
                    .map(|p| p.name.clone())
                    .unwrap_or_default();
                let job = Job::outgoing(queued.id, queued.peer, name, Vec::new(), None);
                self.add_job(job.clone());
                job.fail(self, format!("{e:#}"));
            }
        }
    }

    pub fn add_job(&self, job: Arc<Job>) {
        let mut jobs = self.jobs.lock().unwrap();
        // Keep recent history, never forget something unfinished.
        while jobs.len() >= 50 {
            match jobs.iter().position(|j| j.snapshot().phase.is_final()) {
                Some(oldest) => drop(jobs.remove(oldest)),
                None => break,
            }
        }
        jobs.push(job);
    }

    pub fn save_queue(&self) {
        let queue = self
            .jobs
            .lock()
            .unwrap()
            .iter()
            .filter_map(|job| job.queued())
            .collect();
        let mut store = self.store.lock().unwrap();
        store.state.queue = queue;
        store.save_logged();
    }
}

/// Whether anything waits for delivery, without starting an engine.
pub fn queued_for_anyone(data_dir: &Path) -> bool {
    Store::open(data_dir).is_ok_and(|s| !s.state.queue.is_empty())
}

/// Whether an engine has something to deliver or announce.
pub fn needs_sync(data_dir: &Path) -> bool {
    Store::open(data_dir).is_ok_and(|s| {
        !s.state.queue.is_empty()
            || (s.state.wake.is_some() && s.state.peers.iter().any(|p| !p.informed))
    })
}

/// Whether a wake-up body only says that the sender is reachable again.
pub fn wake_is_ready_notice(body: &[u8]) -> bool {
    serde_json::from_slice::<Wake>(body).is_ok_and(|w| w.ready)
}

pub(crate) fn spool_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("spool")
}

pub(crate) fn queued_file(path: &Path, name: &str) -> QueuedFile {
    QueuedFile {
        path: path.to_owned(),
        name: name.to_owned(),
    }
}

pub(crate) fn is_not_paired(conn: &Connection) -> bool {
    matches!(
        conn.close_reason(),
        Some(ConnectionError::ApplicationClosed(c)) if c.error_code == proto::CLOSE_NOT_PAIRED
    )
}

fn new_id() -> String {
    HEXLOWER.encode(&rand::random::<[u8; 8]>())
}

fn clean_name(name: &str) -> String {
    name.chars()
        .filter(|c| !c.is_control())
        .take(60)
        .collect::<String>()
        .trim()
        .to_owned()
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Few enough addresses for a QR code and a push message, best ones first.
fn compact(addr: EndpointAddr) -> EndpointAddr {
    let mut ips: Vec<_> = addr.ip_addrs().copied().collect();
    ips.sort_by_key(|a| match a.ip() {
        std::net::IpAddr::V4(ip) if ip.is_loopback() => 3,
        std::net::IpAddr::V4(_) => 0,
        std::net::IpAddr::V6(ip) if ip.is_loopback() => 3,
        std::net::IpAddr::V6(_) => 1,
    });
    let relay = addr.relay_urls().next().cloned().map(TransportAddr::Relay);
    EndpointAddr::from_parts(
        addr.id,
        relay
            .into_iter()
            .chain(ips.into_iter().take(5).map(TransportAddr::Ip)),
    )
}
