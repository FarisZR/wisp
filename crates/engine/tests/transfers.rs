//! Real engines talking over loopback.

use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use tempfile::TempDir;
use wisp_engine::{Config, DeviceKind, Direction, Engine, Event, Network, Phase, Transfer};

struct Device {
    engine: Engine,
    home: TempDir,
}

impl Device {
    async fn new(name: &str) -> Self {
        let home = tempfile::tempdir().unwrap();
        Self {
            engine: start(name, home.path()).await,
            home,
        }
    }

    async fn restart(&mut self, name: &str) {
        self.engine.shutdown().await;
        self.engine = start(name, self.home.path()).await;
    }

    fn received(&self, name: &str) -> std::path::PathBuf {
        self.home.path().join("in").join(name)
    }

    fn file(&self, name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = self.home.path().join("out").join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, bytes).unwrap();
        path
    }

    async fn until(&self, what: &str, check: impl Fn(&Transfer) -> bool) -> Arc<Transfer> {
        let mut events = self.engine.events();
        let work = async {
            loop {
                if let Some(t) = self.engine.transfers().into_iter().find(|t| check(t)) {
                    return t;
                }
                let _ = tokio::time::timeout(Duration::from_millis(100), events.recv()).await;
            }
        };
        match tokio::time::timeout(Duration::from_secs(30), work).await {
            Ok(t) => t,
            Err(_) => panic!("timed out: {what}; have {:#?}", self.engine.transfers()),
        }
    }
}

async fn start(name: &str, home: &Path) -> Engine {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_test_writer()
        .try_init();
    Engine::start(Config {
        data_dir: home.join("data"),
        download_dir: home.join("in"),
        default_name: name.into(),
        kind: DeviceKind::Laptop,
        network: Network::Local,
        resident: true,
    })
    .await
    .unwrap()
}

async fn paired() -> (Device, Device) {
    let (a, b) = tokio::join!(Device::new("Ana"), Device::new("Ben"));
    let link = a.engine.start_pairing().await.unwrap();
    let peer = b.engine.pair(&link).await.unwrap();
    assert_eq!(peer.name, "Ana");
    for _ in 0..50 {
        if !a.engine.peers().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(a.engine.peers()[0].name, "Ben");
    (a, b)
}

/// Bytes that differ everywhere, so a misplaced chunk is noticed.
fn noise(len: usize) -> Vec<u8> {
    let mut x = 0x9e37_79b9_7f4a_7c15u64;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn sends_files_folders_and_text_both_ways() {
    let (a, b) = paired().await;
    let big = noise(5_000_000);
    let paths = [
        a.file("photo.jpg", &big),
        a.file("empty.txt", b""),
        a.file("trip/day 1/a.txt", b"one")
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_owned(),
    ];
    a.engine.send_paths(b.engine.id(), &paths).unwrap();
    let got = b.until("received", |t| t.phase == Phase::Done).await;
    assert_eq!(got.names, ["photo.jpg", "empty.txt", "trip"]);
    assert_eq!(got.saved.len(), 3);
    assert_eq!(std::fs::read(b.received("photo.jpg")).unwrap(), big);
    assert_eq!(std::fs::read(b.received("empty.txt")).unwrap(), b"");
    assert_eq!(
        std::fs::read(b.received("trip/day 1/a.txt")).unwrap(),
        b"one"
    );
    let sent = a.until("sent", |t| t.phase == Phase::Done).await;
    assert_eq!((sent.bytes_done, sent.direct), (5_000_003, true));

    b.engine
        .send_text(a.engine.id(), "https://example.com".into())
        .unwrap();
    let text = a
        .until("text", |t| {
            t.direction == Direction::Receive && t.phase == Phase::Done
        })
        .await;
    assert_eq!(text.text.as_deref(), Some("https://example.com"));
}

#[tokio::test(flavor = "multi_thread")]
async fn resumes_after_the_receiver_restarts() {
    let (a, mut b) = paired().await;
    let data = noise(300_000_000);
    let path = a.file("film.mkv", &data);
    let id = a.engine.send_paths(b.engine.id(), &[path]).unwrap();
    b.until("halfway", |t| t.bytes_done > 20_000_000).await;
    b.restart("Ben").await;
    let partial = walk_size(&b.received(".wisp-partial"));
    assert!(
        partial > 10_000_000 && partial < 300_000_000,
        "kept {partial}"
    );

    b.engine.probe();
    b.until("finished", |t| t.phase == Phase::Done).await;
    a.until("confirmed", |t| t.id == id && t.phase == Phase::Done)
        .await;
    assert!(std::fs::read(b.received("film.mkv")).unwrap() == data);
    assert!(!b.received(".wisp-partial").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn resumes_after_the_sender_restarts() {
    let (mut a, b) = paired().await;
    let data = noise(300_000_000);
    let path = a.file("film.mkv", &data);
    a.engine.send_paths(b.engine.id(), &[path]).unwrap();
    b.until("halfway", |t| t.bytes_done > 20_000_000).await;
    a.restart("Ana").await;
    // The receiver kept what it had: the first thing it reports is not zero.
    let resumed = b
        .until("resumed", |t| {
            t.phase == Phase::Active || t.phase == Phase::Done
        })
        .await;
    assert!(resumed.bytes_done > 10_000_000, "{resumed:?}");
    b.until("finished", |t| t.phase == Phase::Done).await;
    assert_eq!(b.engine.transfers().len(), 1);
    assert!(std::fs::read(b.received("film.mkv")).unwrap() == data);
}

#[test]
fn notices_a_receiver_that_vanished() {
    let runtime = || {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap()
    };
    let (sender, receiver) = (runtime(), runtime());
    let home = tempfile::tempdir().unwrap();
    let a = sender.block_on(Device::new("Ana"));
    let b = receiver.block_on(start("Ben", home.path()));
    let link = sender.block_on(a.engine.start_pairing()).unwrap();
    receiver.block_on(async {
        b.pair(&link).await.unwrap();
        b.send_text(a.engine.id(), "hello".into()).unwrap();
        a.until("linked", |t| t.phase == Phase::Done).await;
    });
    // Like a killed app: nothing is closed and nobody is told.
    receiver.shutdown_background();
    std::mem::forget(b);

    sender.block_on(async {
        assert!(a.engine.peers()[0].connected);
        let peer = a.engine.peers()[0].id;
        a.engine.send_text(peer, "still there?".into()).unwrap();
        let sent = Instant::now();
        while a.engine.peers()[0].connected {
            assert!(
                sent.elapsed() < Duration::from_secs(4),
                "trusts a dead link"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let b = start("Ben", home.path()).await;
        b.probe();
        a.until("delivered", |t| {
            t.direction == Direction::Send && t.phase == Phase::Done
        })
        .await;
        assert!(
            sent.elapsed() < Duration::from_secs(8),
            "{:?}",
            sent.elapsed()
        );
    });
}

fn walk_size(dir: &Path) -> u64 {
    std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| {
            let meta = e.metadata().unwrap();
            if meta.is_dir() {
                walk_size(&e.path())
            } else {
                meta.len()
            }
        })
        .sum()
}

#[tokio::test(flavor = "multi_thread")]
async fn queue_survives_a_sender_restart() {
    let (mut a, b) = paired().await;
    let ben = b.engine.id();
    let home = b.home;
    b.engine.shutdown().await;
    let path = a.file("note.txt", b"later");
    a.engine.send_paths(ben, &[path]).unwrap();
    assert!(a.engine.transfers()[0].phase != Phase::Done);
    a.restart("Ana").await;
    assert_eq!(a.engine.transfers().len(), 1);

    // Ports changed on both sides, so Ana's record of Ben is refreshed first.
    let b = Device {
        engine: start("Ben", home.path()).await,
        home,
    };
    let link = b.engine.start_pairing().await.unwrap();
    a.engine.pair(&link).await.unwrap();
    b.until("delivered", |t| t.phase == Phase::Done).await;
    assert_eq!(std::fs::read(b.received("note.txt")).unwrap(), b"later");
    a.until("confirmed", |t| t.phase == Phase::Done).await;
    a.restart("Ana").await;
    assert!(a.engine.transfers().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn borrowed_files_are_kept_when_parked() {
    let (mut a, b) = paired().await;
    let ben = b.engine.id();
    let home = b.home;
    b.engine.shutdown().await;
    let path = a.file("lent.txt", b"lent by another app");
    let file = std::fs::File::open(&path).unwrap();
    let source = wisp_engine::Source::from_file(file, "lent.txt".into(), None).unwrap();
    a.engine.send(ben, vec![source]).unwrap();
    std::fs::remove_file(&path).unwrap();
    a.engine.park();
    a.restart("Ana").await;
    assert!(wisp_engine::queued_for_anyone(&a.home.path().join("data")));

    let b = Device {
        engine: start("Ben", home.path()).await,
        home,
    };
    let link = b.engine.start_pairing().await.unwrap();
    a.engine.pair(&link).await.unwrap();
    b.until("delivered", |t| t.phase == Phase::Done).await;
    assert_eq!(
        std::fs::read(b.received("lent.txt")).unwrap(),
        b"lent by another app"
    );
    a.until("confirmed", |t| t.phase == Phase::Done).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        std::fs::read_dir(a.engine.spool_dir()).map_or(0, |d| d.count()),
        0
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn either_side_can_cancel() {
    for receiver_cancels in [false, true] {
        let (a, b) = paired().await;
        let path = a.file("big.bin", &noise(300_000_000));
        let id = a.engine.send_paths(b.engine.id(), &[path]).unwrap();
        let incoming = b.until("started", |t| t.bytes_done > 1_000_000).await;
        if receiver_cancels {
            b.engine.cancel(&incoming.id);
        } else {
            a.engine.cancel(&id);
        }
        a.until("sender stopped", |t| t.phase == Phase::Cancelled)
            .await;
        b.until("receiver stopped", |t| t.phase == Phase::Cancelled)
            .await;
        assert!(!b.received("big.bin").exists());
        assert_eq!(
            std::fs::read_dir(b.received(".wisp-partial")).map_or(0, |d| d.count()),
            0
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_codes_work_once_and_strangers_are_refused() {
    let (a, b) = paired().await;
    let stranger = Device::new("Mallory").await;
    let link = a.engine.start_pairing().await.unwrap();
    a.engine.stop_pairing();
    assert!(stranger.engine.pair(&link).await.is_err());
    let link = a.engine.start_pairing().await.unwrap();
    b.engine.pair(&link).await.unwrap();
    assert!(
        stranger.engine.pair(&link).await.is_err(),
        "a code must not work twice"
    );
    assert_eq!(a.engine.peers().len(), 1);
    assert!(a.engine.pair(&link).await.is_err(), "own code");
    assert!(a.engine.pair("https://example.com").await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn unpairing_reaches_the_other_side() {
    // Connected: both forget at once.
    let (a, b) = paired().await;
    a.engine.send_text(b.engine.id(), "hi".into()).unwrap();
    b.until("linked", |t| t.phase == Phase::Done).await;
    a.engine.unpair(b.engine.id()).await;
    assert!(a.engine.peers().is_empty());
    let deadline = Instant::now() + Duration::from_secs(5);
    while !b.engine.peers().is_empty() {
        assert!(Instant::now() < deadline, "b still lists a");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Not connected: the sender learns when it tries.
    let (a, b) = paired().await;
    a.engine.unpair(b.engine.id()).await;
    b.engine
        .send_text(a.engine.id(), "still there?".into())
        .unwrap();
    let failed = b.until("refused", |t| t.phase == Phase::Failed).await;
    assert!(failed.error.as_ref().unwrap().contains("no longer paired"));
    assert!(a.engine.transfers().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn renaming_reaches_peers() {
    let (a, b) = paired().await;
    a.engine.send_text(b.engine.id(), "hi".into()).unwrap();
    b.until("linked", |t| t.phase == Phase::Done).await;
    let mut events = b.engine.events();
    a.engine.set_name("Ana's laptop");
    tokio::time::timeout(Duration::from_secs(5), async {
        while b.engine.peers()[0].name != "Ana's laptop" {
            let _: Result<Event, _> = events.recv().await;
        }
    })
    .await
    .unwrap();
}
