use std::collections::HashSet;

use anyhow::{Context, Result};
use futures_util::StreamExt;
use tokio::{
    signal::unix::{SignalKind, signal},
    sync::broadcast::error::RecvError,
};
use tracing::{info, warn};
use wisp_engine::{Config, Engine, Event, Network, Phase};
use zbus::{Connection, connection, object_server::InterfaceRef, proxy};

use crate::{
    bus::{self, Service},
    notify::Notifier,
    system,
};

#[proxy(
    interface = "org.freedesktop.login1.Manager",
    default_service = "org.freedesktop.login1",
    default_path = "/org/freedesktop/login1"
)]
trait Login {
    #[zbus(signal)]
    fn prepare_for_sleep(&self, start: bool) -> zbus::Result<()>;
}

pub async fn run() -> Result<()> {
    let relays = match std::env::var("WISP_RELAY") {
        Ok(url) if !url.is_empty() => vec![url.parse().context("WISP_RELAY is not a URL")?],
        _ => Vec::new(),
    };
    let engine = Engine::start(Config {
        data_dir: system::data_dir(),
        download_dir: system::download_dir(),
        default_name: system::device_name(),
        kind: system::device_kind(),
        network: Network::Internet { relays },
        drop_idle_links: true,
    })
    .await?;
    let bus = connection::Builder::session()
        .serve_at(
            bus::PATH,
            Service {
                engine: engine.clone(),
            },
        )
        .name(bus::NAME)
        .build()
        .await
        .context("Wisp is already running")?;
    let service: InterfaceRef<Service> = bus.object_server().interface(bus::PATH).await?;
    info!("{} is ready", engine.name());

    let events = tokio::spawn(forward(engine.clone(), bus, service));
    tokio::spawn({
        let engine = engine.clone();
        async move {
            if let Err(e) = watch_sleep(&engine).await {
                warn!("suspend is not tracked: {e}");
            }
        }
    });
    engine.announce_ready();

    let mut terminate = signal(SignalKind::terminate())?;
    tokio::select! {
        _ = terminate.recv() => {}
        _ = tokio::signal::ctrl_c() => {}
        r = events => r??,
    }
    engine.shutdown().await;
    Ok(())
}

/// Turns engine events into D-Bus signals and notifications.
async fn forward(engine: Engine, bus: Connection, service: InterfaceRef<Service>) -> Result<()> {
    let mut events = engine.events();
    let notifier = std::sync::Arc::new(Notifier::new(&bus, service.clone()).await?);
    tokio::spawn({
        let notifier = notifier.clone();
        async move { notifier.run().await }
    });
    let emitter = service.signal_emitter();
    // A phase can be reported more than once; notify about it only once.
    let mut told = HashSet::new();
    loop {
        match events.recv().await {
            Ok(Event::PeersChanged) => Service::devices_changed(emitter).await?,
            Ok(Event::Paired(peer)) => {
                Service::paired(emitter, &peer.name).await?;
                notifier.paired(&peer.name).await;
            }
            Ok(Event::Transfer(t)) => {
                Service::transfer_changed(emitter, bus::describe(&t)).await?;
                let first = match t.phase {
                    Phase::Connecting | Phase::Active => false,
                    phase => told.insert((t.id.clone(), phase as u8)),
                };
                if t.phase.is_final() {
                    told.retain(|(id, _)| *id != t.id);
                    told.insert((t.id.clone(), t.phase as u8));
                }
                if first {
                    notifier.transfer(&t).await;
                }
            }
            Ok(Event::WakeKeyChanged) | Err(RecvError::Lagged(_)) => {}
            Err(RecvError::Closed) => return Ok(()),
        }
    }
}

/// After a suspend every connection is stale and phones may be holding files
/// for us.
async fn watch_sleep(engine: &Engine) -> zbus::Result<()> {
    let system = Connection::system().await?;
    let mut signals = LoginProxy::new(&system)
        .await?
        .receive_prepare_for_sleep()
        .await?;
    while let Some(signal) = signals.next().await {
        if !signal.args()?.start {
            engine.network_changed().await;
            engine.announce_ready();
        }
    }
    Ok(())
}
