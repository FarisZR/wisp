use std::{
    fs::File,
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail};
use bytes::Bytes;
use data_encoding::HEXLOWER;
use iroh::{
    EndpointId,
    endpoint::{Connection, ReadError, RecvStream, SendStream, WriteError},
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info};

use crate::{
    Direction, Event, Phase, Source, Transfer,
    engine::{Inner, NotPaired, is_not_paired, queued_file, spool_dir},
    files,
    proto::{self, Msg, Offer, OfferFile, RESET_CANCELLED},
    store::Queued,
};

const CHUNK: usize = 256 * 1024;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);
/// The receiver answers an offer without asking anyone, so silence means the
/// link is dead even if QUIC has not noticed yet.
const ACCEPT_TIMEOUT: Duration = Duration::from_secs(8);
/// Room left on the receiver's disk.
/// How long a link from earlier gets to answer before we make a new one.
const OLD_LINK_TIMEOUT: Duration = Duration::from_secs(2);
const SPACE_MARGIN: u64 = 64 * 1024 * 1024;
const BACKOFF_SECS: [u64; 8] = [1, 2, 5, 15, 30, 60, 120, 300];

pub(crate) struct Job {
    pub id: String,
    pub peer: EndpointId,
    pub cancel: CancellationToken,
    /// Ends the current attempt so that a newer one can take over.
    attempt: Mutex<CancellationToken>,
    running: tokio::sync::Mutex<()>,
    info: Mutex<Transfer>,
    moved: AtomicU64,
    last_emit: Mutex<Instant>,
    last_progress: Mutex<Instant>,
    outgoing: bool,
    sources: Mutex<Arc<Vec<Source>>>,
    spooled: AtomicBool,
}

/// Why an attempt ended.
enum Stop {
    /// Worth trying again.
    Link(anyhow::Error),
    /// Not worth trying again; the text is for the user.
    Fatal(String),
    Cancelled,
}

impl From<anyhow::Error> for Stop {
    fn from(e: anyhow::Error) -> Self {
        Self::Link(e)
    }
}

impl Job {
    fn new(id: String, peer: EndpointId, info: Transfer, sources: Vec<Source>) -> Arc<Self> {
        Arc::new(Self {
            id,
            peer,
            cancel: CancellationToken::new(),
            attempt: Default::default(),
            running: Default::default(),
            outgoing: info.direction == Direction::Send,
            info: Mutex::new(info),
            moved: AtomicU64::new(0),
            last_emit: Mutex::new(Instant::now()),
            last_progress: Mutex::new(Instant::now()),
            sources: Mutex::new(Arc::new(sources)),
            spooled: AtomicBool::new(false),
        })
    }

    pub fn outgoing(
        id: String,
        peer: EndpointId,
        peer_name: String,
        sources: Vec<Source>,
        text: Option<String>,
    ) -> Arc<Self> {
        let info = Transfer {
            id: id.clone(),
            peer,
            peer_name,
            direction: Direction::Send,
            phase: Phase::Connecting,
            names: top_level(sources.iter().map(|s| s.name.as_str())),
            file_count: sources.len(),
            text,
            bytes_done: 0,
            bytes_total: sources.iter().map(|s| s.size).sum(),
            direct: false,
            saved: Vec::new(),
            error: None,
        };
        Self::new(id, peer, info, sources)
    }

    fn incoming(peer: EndpointId, peer_name: String, offer: &Offer) -> Arc<Self> {
        let info = Transfer {
            id: offer.id.clone(),
            peer,
            peer_name,
            direction: Direction::Receive,
            phase: Phase::Active,
            names: top_level(offer.files.iter().map(|f| f.path.as_str())),
            file_count: offer.files.len(),
            text: offer.text.clone(),
            bytes_done: 0,
            bytes_total: offer
                .files
                .iter()
                .map(|f| f.size)
                .fold(0, u64::saturating_add),
            direct: false,
            saved: Vec::new(),
            error: None,
        };
        Self::new(offer.id.clone(), peer, info, Vec::new())
    }

    pub fn snapshot(&self) -> Arc<Transfer> {
        let mut info = self.info.lock().unwrap().clone();
        info.bytes_done = self.moved.load(Ordering::Relaxed).min(info.bytes_total);
        Arc::new(info)
    }

    pub fn is_live(&self, grace: Duration) -> bool {
        match self.info.lock().unwrap().phase {
            Phase::Active => true,
            Phase::Connecting | Phase::Waiting => {
                self.last_progress.lock().unwrap().elapsed() < grace
            }
            _ => false,
        }
    }

    fn update(&self, inner: &Inner, change: impl FnOnce(&mut Transfer)) {
        change(&mut self.info.lock().unwrap());
        inner.touch();
        inner.emit(Event::Transfer(self.snapshot()));
    }

    fn set_phase(&self, inner: &Inner, phase: Phase) {
        if self.info.lock().unwrap().phase != phase {
            self.update(inner, |t| t.phase = phase);
        }
    }

    pub fn fail(&self, inner: &Inner, error: String) {
        info!(id = self.id, "transfer failed: {error}");
        self.update(inner, |t| {
            t.phase = Phase::Failed;
            t.error = Some(error);
        });
    }

    fn progress(&self, inner: &Inner, bytes: u64) {
        self.moved.fetch_add(bytes, Ordering::Relaxed);
        let mut last = self.last_emit.lock().unwrap();
        if last.elapsed() >= PROGRESS_INTERVAL {
            *last = Instant::now();
            *self.last_progress.lock().unwrap() = Instant::now();
            inner.touch();
            inner.emit(Event::Transfer(self.snapshot()));
        }
    }

    /// Ends whatever attempt is running and starts a new one.
    fn next_attempt(&self) -> CancellationToken {
        let token = CancellationToken::new();
        std::mem::replace(&mut *self.attempt.lock().unwrap(), token.clone()).cancel();
        token
    }

    /// Finishes cancelling a waiting incoming job that has no active attempt.
    pub fn try_cancel_idle(&self, inner: &Inner) -> bool {
        if self.outgoing {
            return false;
        }
        let Ok(_guard) = self.running.try_lock() else {
            return false;
        };
        let mut info = self.info.lock().unwrap();
        if info.phase.is_final() {
            return false;
        }
        info.phase = Phase::Cancelled;
        drop(info);
        inner.touch();
        inner.emit(Event::Transfer(self.snapshot()));
        true
    }

    /// The part that must survive a restart, if this job still has work.
    pub fn queued(&self) -> Option<Queued> {
        let info = self.info.lock().unwrap();
        if !self.outgoing || info.phase.is_final() {
            return None;
        }
        let sources = self.sources.lock().unwrap().clone();
        let files = sources
            .iter()
            .map(|s| s.path.as_deref().map(|p| queued_file(p, &s.name)))
            .collect::<Option<Vec<_>>>()?;
        Some(Queued {
            id: self.id.clone(),
            peer: self.peer,
            files,
            text: info.text.clone(),
        })
    }

    pub fn park(&self, spool: &Path) -> Result<()> {
        if !self.outgoing || self.info.lock().unwrap().phase.is_final() {
            return Ok(());
        }
        let sources = self.sources.lock().unwrap().clone();
        if sources.iter().all(|s| s.path.is_some()) {
            return Ok(());
        }
        let dir = spool.join(&self.id);
        self.spooled.store(true, Ordering::Relaxed);
        let parked = sources
            .iter()
            .map(|s| match &s.path {
                Some(path) => Source::open(path, s.name.clone()),
                None => {
                    let path = files::spool(
                        &mut Positioned {
                            file: &s.file,
                            at: 0,
                        },
                        &dir,
                        &s.name,
                    )?;
                    if let Some(mtime) = s.mtime {
                        let time = std::time::UNIX_EPOCH + Duration::from_secs(mtime);
                        File::options()
                            .write(true)
                            .open(&path)?
                            .set_modified(time)?;
                    }
                    Source::open(&path, s.name.clone())
                }
            })
            .collect::<Result<Vec<_>>>();
        match parked {
            Ok(parked) => {
                *self.sources.lock().unwrap() = Arc::new(parked);
                Ok(())
            }
            Err(e) => {
                let _ = std::fs::remove_dir_all(&dir);
                Err(e)
            }
        }
    }
}

struct Positioned<'a> {
    file: &'a File,
    at: u64,
}

impl std::io::Read for Positioned<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = files::read_at(self.file, buf, self.at)?;
        self.at += n as u64;
        Ok(n)
    }
}

fn top_level<'a>(names: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for name in names {
        let top = name.split('/').next().unwrap_or(name);
        let nested = top.len() != name.len();
        if !nested || out.last().is_none_or(|last| last != top) {
            out.push(top.to_owned());
        }
    }
    out
}

/// Names the exact content being offered. If a file changes between two
/// attempts the id changes with it, so old bytes are never joined to new.
fn wire_id(id: &str, files: &[OfferFile]) -> String {
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    for f in files {
        ctx.update(f.path.as_bytes());
        ctx.update(&[0]);
        ctx.update(&f.size.to_be_bytes());
        ctx.update(&f.mtime.unwrap_or(0).to_be_bytes());
    }
    format!("{id}-{}", HEXLOWER.encode(&ctx.finish().as_ref()[..6]))
}

// Sending

impl Inner {
    pub async fn run_outgoing(self: Arc<Self>, job: Arc<Job>) {
        let mut failures = 0;
        loop {
            if job.cancel.is_cancelled() {
                job.update(&self, |t| t.phase = Phase::Cancelled);
                break;
            }
            job.set_phase(&self, Phase::Connecting);
            let before = job.moved.load(Ordering::Relaxed);
            let stop = tokio::select! {
                biased;
                _ = job.cancel.cancelled() => Some(Stop::Cancelled),
                _ = self.shutdown.cancelled() => return,
                r = self.attempt(&job) => r.err(),
            };
            match stop {
                None => job.update(&self, |t| t.phase = Phase::Done),
                Some(Stop::Cancelled) => job.update(&self, |t| t.phase = Phase::Cancelled),
                Some(Stop::Fatal(error)) => job.fail(&self, error),
                Some(Stop::Link(_)) if job.cancel.is_cancelled() => {
                    job.update(&self, |t| t.phase = Phase::Cancelled);
                }
                Some(Stop::Link(e)) => {
                    debug!(id = job.id, "attempt failed: {e:#}");
                    failures = if job.moved.load(Ordering::Relaxed) > before {
                        0
                    } else {
                        failures + 1
                    };
                    job.set_phase(&self, Phase::Waiting);
                    let pause = BACKOFF_SECS[failures.min(BACKOFF_SECS.len() - 1)];
                    tokio::select! {
                        biased;
                        _ = job.cancel.cancelled() => {}
                        _ = self.shutdown.cancelled() => return,
                        _ = tokio::time::sleep(Duration::from_secs(pause)) => {}
                        _ = self.until_linked(job.peer) => {
                            // A live link that just failed us needs a moment.
                            tokio::time::sleep(Duration::from_millis(300)).await;
                        }
                    }
                    continue;
                }
            }
            break;
        }
        // Frees the file handles.
        *job.sources.lock().unwrap() = Default::default();
        let spool = spool_dir(&self.config.data_dir).join(&job.id);
        let _ = std::fs::remove_dir_all(spool);
        self.save_queue();
    }

    async fn attempt(self: &Arc<Self>, job: &Arc<Job>) -> Result<(), Stop> {
        // A phone that was killed or left the network never says goodbye, so
        // a link from earlier may be dead. Find out quickly and start over.
        if let Some(conn) = self.live(&job.peer) {
            let result = tokio::select! {
                r = self.attempt_on(&conn, job, OLD_LINK_TIMEOUT) => r,
                _ = self.replaced(&conn) => Err(Stop::Link(anyhow!("replaced"))),
            };
            match result {
                Err(Stop::Link(e)) => debug!(id = job.id, "old link failed: {e:#}"),
                result => return result,
            }
        }
        let conn = self.link(job.peer, true).await.map_err(|e| {
            if e.is::<NotPaired>() {
                not_paired(job)
            } else {
                Stop::Link(e)
            }
        })?;
        self.attempt_on(&conn, job, ACCEPT_TIMEOUT).await
    }

    async fn attempt_on(
        self: &Arc<Self>,
        conn: &Connection,
        job: &Arc<Job>,
        patience: Duration,
    ) -> Result<(), Stop> {
        let result = self.send_over(conn, job, patience).await;
        if matches!(result, Err(Stop::Link(_))) {
            if is_not_paired(conn) {
                return Err(not_paired(job));
            }
            self.drop_link(conn);
        }
        result
    }

    async fn send_over(
        self: &Arc<Self>,
        conn: &Connection,
        job: &Arc<Job>,
        patience: Duration,
    ) -> Result<(), Stop> {
        let sources = job.sources.lock().unwrap().clone();
        let mut offered = Vec::with_capacity(sources.len());
        for source in sources.iter() {
            let meta = source
                .file
                .metadata()
                .map_err(|e| Stop::Fatal(format!("Could not read {}: {e}", source.name)))?;
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs());
            offered.push(OfferFile {
                path: source.name.clone(),
                size: meta.len(),
                mtime,
            });
        }
        let total: u64 = offered.iter().map(|f| f.size).sum();
        let text = job.info.lock().unwrap().text.clone();
        let offer = Offer {
            id: wire_id(&job.id, &offered),
            files: offered.clone(),
            text,
        };

        let (send, mut recv) = conn.open_bi().await.map_err(anyhow::Error::from)?;
        let mut send = ResetOnDrop(send, job.clone());
        proto::write_msg(&mut send.0, &Msg::Offer(offer)).await?;
        let reply = tokio::time::timeout(patience, proto::read_msg(&mut recv))
            .await
            .map_err(|_| anyhow!("no answer to the offer"))?
            .map_err(cancelled_or_link)?;
        let offsets = match reply {
            Msg::Done => {
                job.moved.store(total, Ordering::Relaxed);
                return Ok(());
            }
            Msg::Reject { reason } => return Err(Stop::Fatal(reason)),
            Msg::Accept { offsets } if offsets.len() == offered.len() => offsets,
            _ => return Err(Stop::Fatal("The other device answered unexpectedly".into())),
        };
        job.moved.store(
            offsets
                .iter()
                .zip(&offered)
                .map(|(o, f)| (*o).min(f.size))
                .sum(),
            Ordering::Relaxed,
        );
        job.update(self, |t| {
            t.phase = Phase::Active;
            t.bytes_total = total;
            t.direct = is_direct(conn);
        });

        let (tx, mut rx) = mpsc::channel::<Result<Bytes, String>>(8);
        tokio::task::spawn_blocking(move || {
            for ((source, file), offset) in sources.iter().zip(&offered).zip(offsets) {
                if let Err(e) = read_file(source, file.size, offset, &tx) {
                    let _ = tx.blocking_send(Err(e));
                    return;
                }
                if tx.is_closed() {
                    return;
                }
            }
        });
        while let Some(chunk) = rx.recv().await {
            let chunk = chunk.map_err(|reason| {
                // There will be no other attempt, so the receiver can let go.
                let _ = send.0.reset(RESET_CANCELLED);
                Stop::Fatal(reason)
            })?;
            let len = chunk.len() as u64;
            if let Err(e) = send.0.write_chunk(chunk).await {
                return Err(match e {
                    WriteError::Stopped(code) if code == RESET_CANCELLED => Stop::Cancelled,
                    // The receiver explains itself before it stops reading.
                    WriteError::Stopped(_) => match read_reply(&mut recv).await {
                        Ok(Msg::Reject { reason }) => Stop::Fatal(reason),
                        _ => Stop::Link(anyhow!("the other device stopped reading")),
                    },
                    e => Stop::Link(e.into()),
                });
            }
            job.progress(self, len);
            self.refresh_direct(conn, job);
        }
        send.0.finish().map_err(|e| Stop::Link(e.into()))?;
        match proto::read_msg(&mut recv)
            .await
            .map_err(cancelled_or_link)?
        {
            Msg::Done => Ok(()),
            Msg::Reject { reason } => Err(Stop::Fatal(reason)),
            _ => Err(Stop::Fatal("The other device answered unexpectedly".into())),
        }
    }

    fn refresh_direct(&self, conn: &Connection, job: &Job) {
        // Only looked at when progress was just reported.
        if job.last_emit.lock().unwrap().elapsed() > Duration::from_millis(20) {
            return;
        }
        let direct = is_direct(conn);
        job.info.lock().unwrap().direct = direct;
    }
}

async fn read_reply(recv: &mut RecvStream) -> Result<Msg> {
    tokio::time::timeout(Duration::from_secs(3), proto::read_msg(recv)).await?
}

fn read_file(
    source: &Source,
    size: u64,
    mut offset: u64,
    tx: &mpsc::Sender<Result<Bytes, String>>,
) -> Result<(), String> {
    while offset < size {
        let want = CHUNK.min(usize::try_from(size - offset).unwrap_or(CHUNK));
        let mut buf = vec![0u8; want];
        let n = files::read_at(&source.file, &mut buf, offset)
            .map_err(|e| format!("Could not read {}: {e}", source.name))?;
        if n == 0 {
            return Err(format!("{} changed while it was being sent", source.name));
        }
        buf.truncate(n);
        offset += n as u64;
        if tx.blocking_send(Ok(buf.into())).is_err() {
            return Ok(());
        }
    }
    Ok(())
}

fn not_paired(job: &Job) -> Stop {
    let name = &job.info.lock().unwrap().peer_name;
    Stop::Fatal(format!(
        "{name} is no longer paired with this device. Pair it again to send files"
    ))
}

fn is_direct(conn: &Connection) -> bool {
    conn.paths().iter().any(|p| p.is_selected() && p.is_ip())
}

/// Tells "the user pressed cancel over there" apart from a broken link.
fn cancelled_or_link(e: anyhow::Error) -> Stop {
    let code = e.chain().find_map(|cause| {
        if let Some(ReadError::Reset(code)) = cause.downcast_ref() {
            return Some(*code);
        }
        match cause.downcast_ref() {
            Some(iroh::endpoint::ReadExactError::ReadError(ReadError::Reset(code))) => Some(*code),
            _ => None,
        }
    });
    if code == Some(RESET_CANCELLED) {
        Stop::Cancelled
    } else {
        Stop::Link(e)
    }
}

/// Dropping a stream finishes it, which would look like a complete transfer.
/// An attempt that ends early has to say so, and whether the user wanted it:
/// after a cancel the receiver discards the partial files, otherwise it keeps
/// them for the next attempt.
struct ResetOnDrop(SendStream, Arc<Job>);
impl Drop for ResetOnDrop {
    fn drop(&mut self) {
        let cancelled = self.1.cancel.is_cancelled();
        // Has no effect once the stream was finished and acknowledged.
        let _ = self.0.reset(if cancelled {
            RESET_CANCELLED
        } else {
            proto::CLOSE_NORMAL
        });
    }
}

// Receiving

impl Inner {
    pub async fn receive(
        self: &Arc<Self>,
        conn: &Connection,
        mut send: SendStream,
        mut recv: RecvStream,
        offer: Offer,
    ) -> Result<()> {
        let peer = conn.remote_id();
        if offer.id.is_empty()
            || offer.id.len() > 64
            || !offer
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            bail!("invalid transfer id");
        }
        // Different peers cannot touch each other's transfers.
        let key = format!("{}-{}", peer.fmt_short(), offer.id);
        let (known, peer_name) = {
            let store = self.store.lock().unwrap();
            let name = store
                .peer(&peer)
                .map(|p| p.name.clone())
                .unwrap_or_default();
            (store.state.completed.contains(&key), name)
        };
        if known {
            return reply(&mut send, &Msg::Done).await;
        }

        let existing = self
            .jobs
            .lock()
            .unwrap()
            .iter()
            .find(|j| !j.outgoing && j.peer == peer && j.id == offer.id)
            .cloned();
        let job = match existing {
            Some(job) => {
                if job.cancel.is_cancelled() {
                    let _ = send.reset(RESET_CANCELLED);
                    let _ = recv.stop(RESET_CANCELLED);
                    return Ok(());
                }
                job
            }
            None => {
                let job = Job::incoming(peer, peer_name, &offer);
                self.add_job(job.clone());
                job
            }
        };
        let attempt = job.next_attempt();
        // Waits until the previous attempt has flushed what it had.
        let _running = job.running.lock().await;
        if self.store.lock().unwrap().state.completed.contains(&key) {
            return reply(&mut send, &Msg::Done).await;
        }
        if job.cancel.is_cancelled() {
            let _ = recv.stop(RESET_CANCELLED);
            let _ = send.reset(RESET_CANCELLED);
            let _ = std::fs::remove_dir_all(files::partial_dir(&self.config.download_dir, &key));
            let _ = std::fs::remove_dir(self.config.download_dir.join(files::PARTIAL_DIR));
            job.set_phase(self, Phase::Cancelled);
            return Ok(());
        }

        let work = self.receive_files(conn, &job, &key, &offer, &attempt, &mut send, &mut recv);
        let result = match work.await {
            Err(Stop::Link(_)) if job.cancel.is_cancelled() => Err(Stop::Cancelled),
            other => other,
        };
        match result {
            Ok(saved) => {
                {
                    let mut store = self.store.lock().unwrap();
                    store.complete(&key);
                    store.save_logged();
                }
                job.update(self, |t| {
                    t.phase = Phase::Done;
                    t.saved = saved;
                    t.error = None;
                });
                info!(id = job.id, "received");
                reply(&mut send, &Msg::Done).await
            }
            Err(Stop::Cancelled) => {
                let _ = recv.stop(RESET_CANCELLED);
                let _ = send.reset(RESET_CANCELLED);
                let _ =
                    std::fs::remove_dir_all(files::partial_dir(&self.config.download_dir, &key));
                let _ = std::fs::remove_dir(self.config.download_dir.join(files::PARTIAL_DIR));
                job.cancel.cancel();
                job.update(self, |t| t.phase = Phase::Cancelled);
                Ok(())
            }
            Err(Stop::Fatal(reason)) => {
                job.fail(self, reason.clone());
                let _ = reply(&mut send, &Msg::Reject { reason }).await;
                let _ = recv.stop(proto::CLOSE_NORMAL);
                Ok(())
            }
            Err(Stop::Link(e)) => {
                job.set_phase(self, Phase::Waiting);
                Err(e)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn receive_files(
        self: &Arc<Self>,
        conn: &Connection,
        job: &Arc<Job>,
        key: &str,
        offer: &Offer,
        attempt: &CancellationToken,
        send: &mut SendStream,
        recv: &mut RecvStream,
    ) -> Result<Vec<PathBuf>, Stop> {
        if offer.files.is_empty() {
            return Ok(Vec::new());
        }
        for file in &offer.files {
            files::sanitize(&file.path).map_err(|e| Stop::Fatal(format!("{e:#}")))?;
        }
        let download_dir = &self.config.download_dir;
        let dir = files::partial_dir(download_dir, key);
        std::fs::create_dir_all(&dir).map_err(|e| {
            Stop::Fatal(format!(
                "Could not write to {}: {e}",
                download_dir.display()
            ))
        })?;
        let offsets: Vec<u64> = offer
            .files
            .iter()
            .enumerate()
            .map(|(i, f)| match std::fs::metadata(dir.join(i.to_string())) {
                Ok(m) if m.len() <= f.size => m.len(),
                _ => 0,
            })
            .collect();
        let total = offer
            .files
            .iter()
            .map(|f| f.size)
            .fold(0, u64::saturating_add);
        let have: u64 = offsets.iter().sum();
        let missing = total.saturating_sub(have);
        if files::free_space(download_dir)
            .is_some_and(|free| free < missing.saturating_add(SPACE_MARGIN))
        {
            return Err(Stop::Fatal(
                "There is not enough free space on the receiving device".into(),
            ));
        }

        job.moved.store(have, Ordering::Relaxed);
        job.update(self, |t| {
            t.phase = Phase::Active;
            t.error = None;
            t.direct = is_direct(conn);
        });
        proto::write_msg(
            send,
            &Msg::Accept {
                offsets: offsets.clone(),
            },
        )
        .await?;

        let (tx, rx) = mpsc::channel::<Vec<Bytes>>(32);
        let sizes: Vec<_> = offer.files.iter().map(|f| f.size).zip(offsets).collect();
        let writer = {
            let dir = dir.clone();
            tokio::task::spawn_blocking(move || write_files(&dir, &sizes, rx))
        };
        let mut left = missing;
        let read = async {
            let mut bufs = vec![Bytes::new(); 64];
            while left > 0 {
                let n = match recv.read_many_chunks(&mut bufs).await {
                    Ok(Some(n)) => n,
                    Ok(None) => return Err(Stop::Link(anyhow!("the stream ended early"))),
                    Err(ReadError::Reset(code)) if code == RESET_CANCELLED => {
                        return Err(Stop::Cancelled);
                    }
                    Err(e) => return Err(Stop::Link(e.into())),
                };
                let batch: Vec<Bytes> = bufs[..n].iter_mut().map(std::mem::take).collect();
                let len = batch.iter().map(|b| b.len() as u64).sum::<u64>();
                if len > left {
                    return Err(Stop::Fatal(
                        "The other device sent more than it announced".into(),
                    ));
                }
                left -= len;
                if tx.send(batch).await.is_err() {
                    // The writer has the reason.
                    break;
                }
                job.progress(self, len);
                self.refresh_direct(conn, job);
            }
            Ok(())
        };
        let read = tokio::select! {
            biased;
            _ = job.cancel.cancelled() => Err(Stop::Cancelled),
            _ = self.shutdown.cancelled() => Err(Stop::Link(anyhow!("shutting down"))),
            _ = attempt.cancelled() => Err(Stop::Link(anyhow!("replaced by a newer attempt"))),
            r = read => r,
        };
        drop(tx);
        let written = writer.await.context("writer stopped").map_err(Stop::Link)?;
        read?;
        written.map_err(|e| Stop::Fatal(format!("Could not save the files: {e}")))?;

        let (download_dir, files) = (download_dir.clone(), offer.files.clone());
        tokio::task::spawn_blocking(move || files::commit(&download_dir, &dir, &files))
            .await
            .context("saving stopped")
            .map_err(Stop::Link)?
            .map_err(|e| Stop::Fatal(format!("{e:#}")))
    }
}

async fn reply(send: &mut SendStream, msg: &Msg) -> Result<()> {
    proto::write_msg(send, msg).await?;
    send.finish()?;
    // Dropping the stream is fine, but the engine may shut down right after.
    let _ = tokio::time::timeout(Duration::from_secs(5), send.stopped()).await;
    Ok(())
}

/// Splits the byte stream back into files. Ends early without an error when
/// the sender goes away; what arrived is flushed and counts for the next try.
fn write_files(
    dir: &Path,
    files: &[(u64, u64)],
    mut rx: mpsc::Receiver<Vec<Bytes>>,
) -> std::io::Result<()> {
    let mut queue = std::collections::VecDeque::<Bytes>::new();
    for (index, &(size, offset)) in files.iter().enumerate() {
        let file = File::options()
            .create(true)
            .write(true)
            .truncate(false)
            .open(dir.join(index.to_string()))?;
        file.set_len(offset)?;
        let mut left = size - offset;
        let mut out = BufWriter::with_capacity(1024 * 1024, file);
        std::io::Seek::seek(&mut out, std::io::SeekFrom::Start(offset))?;
        while left > 0 {
            let Some(mut chunk) = queue.pop_front() else {
                match rx.blocking_recv() {
                    Some(batch) => {
                        queue.extend(batch);
                        continue;
                    }
                    None => return out.flush(),
                }
            };
            let part = if chunk.len() as u64 > left {
                let part = chunk.split_to(left as usize);
                queue.push_front(chunk);
                part
            } else {
                chunk
            };
            out.write_all(&part)?;
            left -= part.len() as u64;
        }
        out.flush()?;
    }
    Ok(())
}
