//! Wire messages. Every exchange is one bidirectional QUIC stream that starts
//! with a length-prefixed JSON message; file bytes follow raw. QUIC already
//! encrypts and authenticates, so there is no second layer of hashing.

use anyhow::{Context, Result, bail};
use iroh::{
    EndpointAddr,
    endpoint::{RecvStream, SendStream, VarInt},
};
use serde::{Deserialize, Serialize};

/// Transfers between devices that are already paired.
pub const ALPN_LINK: &[u8] = b"wisp-link/1";
/// First contact, authorised by the secret in the pairing link.
pub const ALPN_PAIR: &[u8] = b"wisp-pair/1";

/// Connection close codes.
pub const CLOSE_NORMAL: VarInt = VarInt::from_u32(0);
pub const CLOSE_NOT_PAIRED: VarInt = VarInt::from_u32(1);
/// Stream reset code: the user cancelled, as opposed to the link failing.
pub const RESET_CANCELLED: VarInt = VarInt::from_u32(1);

const MAX_MESSAGE: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceKind {
    Phone,
    Tablet,
    Laptop,
    Desktop,
}

/// Where to push a wake-up so a sleeping phone starts listening. It is a
/// Web Push subscription plus the key that signs for it, so holding one is
/// what allows a device to wake its owner. Only paired devices receive it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WakeTarget {
    pub url: String,
    pub p256dh: String,
    pub auth: String,
    pub vapid_pkcs8: String,
}

impl std::fmt::Debug for WakeTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WakeTarget(..)")
    }
}

/// What a device tells its peers about itself, on every connection.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub name: String,
    pub kind: DeviceKind,
    pub addr: EndpointAddr,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake: Option<WakeTarget>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OfferFile {
    /// Relative path with `/` separators.
    pub path: String,
    pub size: u64,
    /// Seconds since the Unix epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mtime: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Offer {
    /// Stable across retries, which is what makes resuming safe: the same id
    /// always means the same files.
    pub id: String,
    #[serde(default)]
    pub files: Vec<OfferFile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Msg {
    Hello {
        device: DeviceInfo,
    },
    Offer(Offer),
    /// How many bytes of each file the receiver already has.
    Accept {
        offsets: Vec<u64>,
    },
    Reject {
        reason: String,
    },
    /// Everything is on the receiver's disk under its final name.
    Done,
    Pair {
        secret: String,
        device: DeviceInfo,
    },
    Paired {
        device: DeviceInfo,
    },
    Unpair,
}

/// Body of a wake-up push.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Wake {
    pub from: EndpointAddr,
    /// `false`: I have something for you. `true`: I am reachable again, so
    /// send me anything you were holding.
    #[serde(default)]
    pub ready: bool,
}

pub async fn write_msg(send: &mut SendStream, msg: &Msg) -> Result<()> {
    let body = serde_json::to_vec(msg)?;
    if body.len() > MAX_MESSAGE {
        bail!("too many files for one transfer");
    }
    let mut frame = Vec::with_capacity(4 + body.len());
    frame.extend_from_slice(&(body.len() as u32).to_be_bytes());
    frame.extend_from_slice(&body);
    send.write_all(&frame).await?;
    Ok(())
}

pub async fn read_msg(recv: &mut RecvStream) -> Result<Msg> {
    let mut len = [0u8; 4];
    recv.read_exact(&mut len).await?;
    let len = u32::from_be_bytes(len) as usize;
    if len > MAX_MESSAGE {
        bail!("message too large");
    }
    let mut body = vec![0u8; len];
    recv.read_exact(&mut body).await?;
    serde_json::from_slice(&body).context("unreadable message")
}
