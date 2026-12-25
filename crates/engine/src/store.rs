//! What a device remembers: its key, its peers, and transfers still to deliver.

use std::{
    collections::VecDeque,
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use iroh::{EndpointAddr, EndpointId, SecretKey};
use serde::{Deserialize, Serialize};

use crate::{
    proto::{DeviceKind, WakeTarget},
    wake,
};

const REMEMBER_COMPLETED: usize = 256;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerRecord {
    pub id: EndpointId,
    pub name: String,
    pub kind: DeviceKind,
    pub addr: EndpointAddr,
    #[serde(default)]
    pub wake: Option<WakeTarget>,
    /// This peer has our current wake target.
    #[serde(default)]
    pub informed: bool,
}

/// An outgoing transfer that survives a restart.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Queued {
    pub id: String,
    pub peer: EndpointId,
    #[serde(default)]
    pub files: Vec<QueuedFile>,
    #[serde(default)]
    pub text: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueuedFile {
    pub path: PathBuf,
    pub name: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct State {
    /// Set when the user picks a name; otherwise the system name is used.
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub peers: Vec<PeerRecord>,
    #[serde(default)]
    pub queue: Vec<Queued>,
    /// Ids of received transfers, so a sender that missed our confirmation
    /// does not deliver twice.
    #[serde(default)]
    pub completed: VecDeque<String>,
    #[serde(default)]
    pub vapid_pkcs8: Option<String>,
    #[serde(default)]
    pub wake: Option<WakeTarget>,
}

pub struct Store {
    path: PathBuf,
    pub state: State,
}

impl Store {
    pub fn open(dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join("state.json");
        let state = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("{} is damaged", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => State::default(),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        Ok(Self { path, state })
    }

    pub fn save(&self) -> Result<()> {
        write_private(&self.path, &serde_json::to_vec_pretty(&self.state)?)
    }

    /// Saves, and only logs a failure: the in-memory state stays correct.
    pub fn save_logged(&self) {
        if let Err(e) = self.save() {
            tracing::error!("could not save state: {e:#}");
        }
    }

    pub fn peer(&self, id: &EndpointId) -> Option<&PeerRecord> {
        self.state.peers.iter().find(|p| p.id == *id)
    }

    pub fn peer_mut(&mut self, id: &EndpointId) -> Option<&mut PeerRecord> {
        self.state.peers.iter_mut().find(|p| p.id == *id)
    }

    pub fn complete(&mut self, id: &str) {
        self.state.completed.push_back(id.to_owned());
        while self.state.completed.len() > REMEMBER_COMPLETED {
            self.state.completed.pop_front();
        }
    }

    pub fn vapid(&mut self) -> Result<String> {
        if let Some(key) = &self.state.vapid_pkcs8 {
            return Ok(key.clone());
        }
        let key = wake::generate_vapid()?;
        self.state.vapid_pkcs8 = Some(key.clone());
        self.save()?;
        Ok(key)
    }
}

pub fn load_or_create_key(dir: &Path) -> Result<SecretKey> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join("identity.key");
    match std::fs::read(&path) {
        Ok(bytes) => {
            let bytes: [u8; 32] = bytes
                .try_into()
                .map_err(|_| anyhow::anyhow!("{} is damaged", path.display()))?;
            Ok(SecretKey::from_bytes(&bytes))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let key = SecretKey::generate();
            write_private(&path, &key.to_bytes())?;
            Ok(key)
        }
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// Replaces a file atomically, readable only by the current user.
fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("tmp");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}
