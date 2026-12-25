//! The D-Bus interface between the daemon and everything with a face: the
//! command line, the app window, the GNOME Shell extension and the file
//! manager menu.

use std::{collections::HashMap, path::PathBuf};

use wisp_engine::{DeviceKind, Direction, EndpointId, Engine, Phase, Transfer};
use zbus::{OwnedVariant, Variant, fdo, interface, object_server::SignalEmitter};

pub const NAME: &str = "io.github.fariszr.Wisp";
pub const PATH: &str = "/io/github/fariszr/Wisp";

pub type Dict = HashMap<String, OwnedVariant>;
/// Id, name, kind, connected.
pub type DeviceRow = (String, String, String, bool);

pub struct Service {
    pub engine: Engine,
}

fn failed(e: anyhow::Error) -> fdo::Error {
    fdo::Error::Failed(e.to_string())
}

fn device(id: &str) -> fdo::Result<EndpointId> {
    id.parse()
        .map_err(|_| fdo::Error::InvalidArgs("unknown device".into()))
}

#[interface(name = "io.github.fariszr.Wisp1")]
impl Service {
    fn list_devices(&self) -> Vec<DeviceRow> {
        self.engine
            .peers()
            .into_iter()
            .map(|p| (p.id.to_string(), p.name, kind(p.kind).into(), p.connected))
            .collect()
    }

    fn list_transfers(&self) -> Vec<Dict> {
        self.engine
            .transfers()
            .iter()
            .map(|t| describe(t))
            .collect()
    }

    /// Sends files and folders, given as `file://` addresses or paths.
    async fn send(&self, device_id: &str, files: Vec<String>) -> fdo::Result<String> {
        let id = device(device_id)?;
        let paths = files
            .iter()
            .map(|f| to_path(f))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| fdo::Error::InvalidArgs("only local files can be sent".into()))?;
        // Walking a large folder must not hold up the bus.
        let engine = self.engine.clone();
        let handle = tokio::runtime::Handle::current();
        tokio::task::spawn_blocking(move || {
            let _guard = handle.enter();
            engine.send_paths(id, &paths)
        })
        .await
        .map_err(|e| fdo::Error::Failed(e.to_string()))?
        .map_err(failed)
    }

    fn send_text(&self, device_id: &str, text: String) -> fdo::Result<String> {
        self.engine
            .send_text(device(device_id)?, text)
            .map_err(failed)
    }

    fn cancel(&self, transfer: &str) {
        self.engine.cancel(transfer);
    }

    fn clear_finished(&self) {
        self.engine.clear_finished();
    }

    /// Returns the pairing link, and the same as a QR code: its width and one
    /// byte per module, 1 for dark.
    async fn start_pairing(&self) -> fdo::Result<(String, u32, Vec<u8>)> {
        let link = self.engine.start_pairing().await.map_err(failed)?;
        let code = qrcode::QrCode::with_error_correction_level(&link, qrcode::EcLevel::L)
            .map_err(|e| fdo::Error::Failed(e.to_string()))?;
        let modules = code
            .to_colors()
            .iter()
            .map(|c| u8::from(*c == qrcode::Color::Dark))
            .collect();
        Ok((link, code.width() as u32, modules))
    }

    fn stop_pairing(&self) {
        self.engine.stop_pairing();
    }

    /// Pairs with the device showing `link` and returns its name.
    async fn pair(&self, link: &str) -> fdo::Result<String> {
        self.engine.pair(link).await.map(|p| p.name).map_err(failed)
    }

    async fn unpair(&self, device_id: &str) -> fdo::Result<()> {
        self.engine.unpair(device(device_id)?).await;
        Ok(())
    }

    #[zbus(property)]
    fn device_name(&self) -> String {
        self.engine.name()
    }

    #[zbus(property)]
    fn set_device_name(&mut self, name: String) {
        self.engine.set_name(&name);
    }

    #[zbus(property)]
    fn download_folder(&self) -> String {
        self.engine.download_dir().to_string_lossy().into_owned()
    }

    #[zbus(signal)]
    pub async fn devices_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    pub async fn paired(emitter: &SignalEmitter<'_>, name: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    pub async fn transfer_changed(emitter: &SignalEmitter<'_>, transfer: Dict) -> zbus::Result<()>;

    /// The user chose "Copy" on a received text. Only the shell may set the
    /// clipboard at any time, so the extension answers this.
    #[zbus(signal)]
    pub async fn copy_requested(emitter: &SignalEmitter<'_>, text: &str) -> zbus::Result<()>;
}

pub fn kind(kind: DeviceKind) -> &'static str {
    match kind {
        DeviceKind::Phone => "phone",
        DeviceKind::Tablet => "tablet",
        DeviceKind::Laptop => "laptop",
        DeviceKind::Desktop => "desktop",
    }
}

fn phase(phase: Phase) -> &'static str {
    match phase {
        Phase::Connecting => "connecting",
        Phase::Waiting => "waiting",
        Phase::Active => "active",
        Phase::Done => "done",
        Phase::Failed => "failed",
        Phase::Cancelled => "cancelled",
    }
}

pub fn describe(t: &Transfer) -> Dict {
    let saved: Vec<String> = t
        .saved
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    let fields: [(&str, Variant<'_>); 12] = [
        ("id", t.id.as_str().into()),
        ("device", t.peer.to_string().into()),
        ("device-name", t.peer_name.as_str().into()),
        ("incoming", (t.direction == Direction::Receive).into()),
        ("phase", phase(t.phase).into()),
        ("title", title(t).into()),
        ("text", t.text.clone().unwrap_or_default().into()),
        ("done", t.bytes_done.into()),
        ("total", t.bytes_total.into()),
        ("direct", t.direct.into()),
        ("saved", saved.into()),
        ("error", t.error.clone().unwrap_or_default().into()),
    ];
    fields
        .into_iter()
        .map(|(k, v)| {
            (
                k.to_owned(),
                v.try_into().expect("plain values contain no descriptors"),
            )
        })
        .collect()
}

/// "photo.jpg", "3 files", "Text".
pub fn title(t: &Transfer) -> String {
    match (t.names.as_slice(), &t.text) {
        ([], Some(_)) => "Text".into(),
        ([one], _) => one.clone(),
        (many, _) => format!("{} files", many.len()),
    }
}

fn to_path(file: &str) -> Option<PathBuf> {
    let Some(rest) = file.strip_prefix("file://") else {
        return file.starts_with('/').then(|| PathBuf::from(file));
    };
    let rest = &rest[rest.find('/')?..];
    let mut bytes = Vec::with_capacity(rest.len());
    let mut input = rest.bytes();
    while let Some(b) = input.next() {
        if b == b'%' {
            let hex = [input.next()?, input.next()?];
            bytes.push(u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?);
        } else {
            bytes.push(b);
        }
    }
    Some(PathBuf::from(
        <std::ffi::OsString as std::os::unix::ffi::OsStringExt>::from_vec(bytes),
    ))
}

#[cfg(test)]
mod tests {
    use super::to_path;

    #[test]
    fn understands_file_addresses() {
        let path = |s: &str| to_path(s).map(|p| p.to_string_lossy().into_owned());
        assert_eq!(path("file:///a/b%20c%C3%BC.txt").unwrap(), "/a/b cü.txt");
        assert_eq!(path("file://host/a").unwrap(), "/a");
        assert_eq!(path("/a/100%.txt").unwrap(), "/a/100%.txt");
        assert!(path("smb://nas/a").is_none());
        assert!(path("a.txt").is_none());
        assert!(path("file:///bad%2").is_none());
    }
}
