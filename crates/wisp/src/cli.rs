use std::{
    io::{IsTerminal, Read, Write},
    path::PathBuf,
    process::ExitCode,
};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use futures_util::StreamExt;
use zbus::proxy;

use crate::{
    bus::{DeviceRow, Dict},
    daemon,
};

#[proxy(
    interface = "io.github.fariszr.Wisp1",
    default_service = "io.github.fariszr.Wisp",
    default_path = "/io/github/fariszr/Wisp"
)]
trait Wisp {
    fn list_devices(&self) -> zbus::Result<Vec<DeviceRow>>;
    fn send(&self, device: &str, files: &[String]) -> zbus::Result<String>;
    fn send_text(&self, device: &str, text: &str) -> zbus::Result<String>;
    fn cancel(&self, transfer: &str) -> zbus::Result<()>;
    fn start_pairing(&self) -> zbus::Result<(String, u32, Vec<u8>)>;
    fn stop_pairing(&self) -> zbus::Result<()>;
    fn pair(&self, link: &str) -> zbus::Result<String>;
    fn unpair(&self, device: &str) -> zbus::Result<()>;
    #[zbus(signal)]
    fn paired(&self, name: String) -> zbus::Result<()>;
    #[zbus(signal)]
    fn transfer_changed(&self, transfer: Dict) -> zbus::Result<()>;
}

/// Send files to your paired devices.
#[derive(Parser)]
#[command(name = "wisp", version)]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Send files and folders
    Send {
        /// Name of the device; not needed when only one is paired
        #[arg(short, long)]
        device: Option<String>,
        /// Return at once and deliver in the background
        #[arg(short, long)]
        background: bool,
        #[arg(required = true)]
        files: Vec<PathBuf>,
    },
    /// Send text or a link; reads standard input when none is given
    Text {
        #[arg(short, long)]
        device: Option<String>,
        text: Option<String>,
    },
    /// List paired devices
    Devices,
    /// Show a code for another device, or pair with the link it shows
    Pair { link: Option<String> },
    /// Forget a device
    Unpair { device: String },
    /// Run the background service (normally started for you)
    Daemon,
}

pub fn main() -> ExitCode {
    let args = Args::parse();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "warn,iroh=error,wisp=info,wisp_engine=info".into()),
        )
        .with_writer(std::io::stderr)
        .without_time()
        .init();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("the async runtime starts");
    match runtime.block_on(run(args.command)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let text = match e.downcast_ref::<zbus::Error>() {
                // The daemon's own words, without the D-Bus error name.
                Some(zbus::Error::MethodError(_, Some(text), _)) => text.clone(),
                _ => format!("{e:#}"),
            };
            eprintln!("{text}");
            ExitCode::FAILURE
        }
    }
}

async fn run(command: Command) -> Result<()> {
    if let Command::Daemon = command {
        return daemon::run().await;
    }
    let bus = zbus::Connection::session()
        .await
        .context("there is no desktop session")?;
    let wisp = WispProxy::new(&bus).await?;
    match command {
        Command::Daemon => unreachable!(),
        Command::Send {
            device,
            background,
            files,
        } => {
            let (id, name) = pick(&wisp, device).await?;
            let files = files
                .iter()
                .map(|f| {
                    let path = std::path::absolute(f)?;
                    let path = path.into_os_string().into_string();
                    path.map_err(|_| anyhow::anyhow!("{} has an unreadable name", f.display()))
                })
                .collect::<Result<Vec<_>>>()?;
            // Subscribed first, so that a fast transfer is not missed.
            let changes = wisp.receive_transfer_changed().await?;
            let transfer = wisp.send(&id, &files).await?;
            if background {
                return Ok(());
            }
            follow(changes, &transfer, &name).await
        }
        Command::Text { device, text } => {
            let (id, name) = pick(&wisp, device).await?;
            let text = match text {
                Some(text) => text,
                None => {
                    let mut text = String::new();
                    std::io::stdin().read_to_string(&mut text)?;
                    text
                }
            };
            let changes = wisp.receive_transfer_changed().await?;
            let transfer = wisp.send_text(&id, &text).await?;
            follow(changes, &transfer, &name).await
        }
        Command::Devices => {
            let devices = wisp.list_devices().await?;
            if devices.is_empty() {
                println!("No devices yet. Run `wisp pair` to add one.");
            }
            for (_, name, kind, connected) in devices {
                println!(
                    "{name}  ({kind}{})",
                    if connected { ", connected" } else { "" }
                );
            }
            Ok(())
        }
        Command::Pair { link: Some(link) } => {
            println!("Paired with {}", wisp.pair(&link).await?);
            Ok(())
        }
        Command::Pair { link: None } => {
            let mut paired = wisp.receive_paired().await?;
            let (link, width, modules) = wisp.start_pairing().await?;
            print_code(width as usize, &modules);
            println!("Scan this with Wisp on the other device, or open this link there:\n{link}");
            tokio::select! {
                Some(signal) = paired.next() => {
                    println!("\nPaired with {}", signal.args()?.name);
                }
                _ = tokio::signal::ctrl_c() => wisp.stop_pairing().await?,
            }
            Ok(())
        }
        Command::Unpair { device } => {
            let (id, name) = pick(&wisp, Some(device)).await?;
            wisp.unpair(&id).await?;
            println!("Forgot {name}");
            Ok(())
        }
    }
}

async fn pick(wisp: &WispProxy<'_>, wanted: Option<String>) -> Result<(String, String)> {
    let devices = wisp.list_devices().await?;
    let names = |d: &[DeviceRow]| {
        d.iter()
            .map(|d| d.1.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let matching: Vec<_> = match &wanted {
        None => devices.iter().collect(),
        Some(wanted) => {
            let wanted = wanted.to_lowercase();
            let exact: Vec<_> = devices
                .iter()
                .filter(|(id, name, ..)| name.to_lowercase() == wanted || *id == wanted)
                .collect();
            if exact.is_empty() {
                devices
                    .iter()
                    .filter(|d| d.1.to_lowercase().contains(&wanted))
                    .collect()
            } else {
                exact
            }
        }
    };
    match matching.as_slice() {
        [(id, name, ..)] => Ok((id.clone(), name.clone())),
        [] if devices.is_empty() => bail!("No devices yet. Run `wisp pair` to add one."),
        [] => bail!("No device has that name. Paired: {}", names(&devices)),
        _ => bail!("Choose a device with --device: {}", names(&devices)),
    }
}

async fn follow(mut changes: TransferChangedStream, transfer: &str, device: &str) -> Result<()> {
    let live = std::io::stderr().is_terminal();
    let mut waiting = false;
    while let Some(signal) = changes.next().await {
        let t = signal.args()?.transfer;
        let text = |key: &str| {
            t.get(key)
                .and_then(|v| <&str>::try_from(v).ok())
                .unwrap_or_default()
        };
        let number = |key: &str| {
            t.get(key)
                .and_then(|v| u64::try_from(v).ok())
                .unwrap_or_default()
        };
        if text("id") != transfer {
            continue;
        }
        let status = |line: String| {
            if live {
                eprint!("\r\x1b[K{line}");
                let _ = std::io::stderr().flush();
            }
        };
        match text("phase") {
            "connecting" if !waiting => status(format!("Connecting to {device}…")),
            "waiting" if !waiting => {
                waiting = true;
                status(format!("Waiting for {device}. Ctrl+C leaves it queued"));
            }
            "active" => {
                let (done, total) = (number("done"), number("total").max(1));
                status(format!("{}% of {}", done * 100 / total, size(total)));
            }
            "done" => {
                status(String::new());
                println!("Sent to {device}");
                return Ok(());
            }
            "failed" => {
                status(String::new());
                bail!("{}", text("error"));
            }
            "cancelled" => {
                status(String::new());
                bail!("Cancelled");
            }
            _ => {}
        }
    }
    bail!("the Wisp service stopped")
}

fn size(bytes: u64) -> String {
    let (mut value, mut unit) = (bytes as f64, "B");
    for next in ["kB", "MB", "GB", "TB"] {
        if value < 1000.0 {
            break;
        }
        (value, unit) = (value / 1000.0, next);
    }
    if unit == "B" {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {unit}")
    }
}

/// Two modules per character, dark on light in any terminal theme.
fn print_code(width: usize, modules: &[u8]) {
    let dark = |x: isize, y: isize| {
        let w = width as isize;
        (0..w).contains(&x) && (0..w).contains(&y) && modules[(y * w + x) as usize] == 1
    };
    let end = width as isize + 2;
    for y in (-2..end).step_by(2) {
        print!("\x1b[30;107m");
        for x in -2..end {
            print!(
                "{}",
                match (dark(x, y), dark(x, y + 1)) {
                    (true, true) => '█',
                    (true, false) => '▀',
                    (false, true) => '▄',
                    (false, false) => ' ',
                }
            );
        }
        println!("\x1b[0m");
    }
}
