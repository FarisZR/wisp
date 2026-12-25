//! Sends files between devices that were paired once.
//!
//! Two paired devices keep each other's public key. To send, the engine finds
//! a live connection to the peer, or dials it, or pushes a wake-up so that the
//! peer dials back; whichever happens first wins. A transfer keeps its id
//! across attempts, so an interrupted one continues where it stopped, and one
//! for an unreachable device waits in a queue that survives restarts.

mod engine;
mod files;
mod pairing;
mod proto;
mod store;
mod transfer;
mod wake;

use std::{path::PathBuf, sync::Arc};

pub use engine::{Engine, needs_sync, queued_for_anyone, wake_is_ready_notice};
pub use files::{Source, spool};
pub use iroh::{EndpointId, RelayUrl};
pub use proto::DeviceKind;

pub struct Config {
    /// Private to this user: holds the device key.
    pub data_dir: PathBuf,
    pub download_dir: PathBuf,
    /// Used until the user picks a name.
    pub default_name: String,
    pub kind: DeviceKind,
    pub network: Network,
    /// The engine runs all day, as in a daemon: it lets idle connections go
    /// and asks around on the local network rarely, though it still answers
    /// at once. An app that starts an engine only when needed says `false`.
    pub resident: bool,
}

pub enum Network {
    /// Find peers anywhere, through the public iroh relays or your own.
    Internet { relays: Vec<RelayUrl> },
    /// Direct addresses only.
    Local,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    pub id: EndpointId,
    pub name: String,
    pub kind: DeviceKind,
    pub connected: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Send,
    Receive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Connecting,
    /// The other device cannot be reached right now. Continues by itself.
    Waiting,
    Active,
    Done,
    Failed,
    Cancelled,
}

impl Phase {
    pub fn is_final(self) -> bool {
        matches!(self, Self::Done | Self::Failed | Self::Cancelled)
    }
}

#[derive(Debug, Clone)]
pub struct Transfer {
    pub id: String,
    pub peer: EndpointId,
    pub peer_name: String,
    pub direction: Direction,
    pub phase: Phase,
    /// Top-level names: one entry per file or folder the user picked.
    pub names: Vec<String>,
    pub file_count: usize,
    pub text: Option<String>,
    pub bytes_done: u64,
    pub bytes_total: u64,
    /// Bytes are flowing device to device rather than through a relay.
    pub direct: bool,
    /// Where received files ended up.
    pub saved: Vec<PathBuf>,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub enum Event {
    PeersChanged,
    Paired(Peer),
    /// The device key for wake-ups was replaced; register for push again.
    WakeKeyChanged,
    Transfer(Arc<Transfer>),
}
