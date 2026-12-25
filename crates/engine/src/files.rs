//! Reading what is sent and placing what is received.

use std::{
    fs::File,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};

use crate::proto::OfferFile;

/// Unfinished downloads live next to the finished ones, so completing a file
/// is a rename and never a copy.
pub const PARTIAL_DIR: &str = ".wisp-partial";
const PARTIAL_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 3600);

/// One file to send, opened up front so that later changes to permissions or
/// names do not break a transfer that is already queued.
#[derive(Debug)]
pub struct Source {
    pub file: File,
    pub name: String,
    pub size: u64,
    pub mtime: Option<u64>,
    /// Set when the file can be reopened after a restart.
    pub path: Option<PathBuf>,
}

impl Source {
    pub fn from_file(file: File, name: String, path: Option<PathBuf>) -> Result<Self> {
        let meta = file.metadata()?;
        if !meta.is_file() {
            bail!("{name} is not a regular file");
        }
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs());
        Ok(Self {
            size: meta.len(),
            file,
            name,
            mtime,
            path,
        })
    }

    pub fn open(path: &Path, name: String) -> Result<Self> {
        let file =
            File::open(path).with_context(|| format!("could not open {}", path.display()))?;
        Self::from_file(file, name, Some(path.to_owned()))
    }

    pub fn offer(&self) -> OfferFile {
        OfferFile {
            path: self.name.clone(),
            size: self.size,
            mtime: self.mtime,
        }
    }
}

/// Opens files and walks folders. Symbolic links inside folders are skipped.
pub fn collect(paths: &[PathBuf]) -> Result<Vec<Source>> {
    let mut out = Vec::new();
    for path in paths {
        let path = std::path::absolute(path)?;
        let name = path
            .file_name()
            .with_context(|| format!("cannot send {}", path.display()))?
            .to_string_lossy()
            .into_owned();
        if path.is_dir() {
            walk(&path, &name, &mut out)?;
        } else {
            out.push(Source::open(&path, name)?);
        }
    }
    if out.is_empty() {
        bail!("there are no files to send");
    }
    Ok(out)
}

fn walk(dir: &Path, prefix: &str, out: &mut Vec<Source>) -> Result<()> {
    let mut entries = std::fs::read_dir(dir)
        .with_context(|| format!("could not read {}", dir.display()))?
        .collect::<io::Result<Vec<_>>>()?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let kind = entry.file_type()?;
        let name = format!("{prefix}/{}", entry.file_name().to_string_lossy());
        if kind.is_dir() {
            walk(&entry.path(), &name, out)?;
        } else if kind.is_file() {
            out.push(Source::open(&entry.path(), name)?);
        }
    }
    Ok(())
}

/// Reads at an absolute position so retries never depend on a shared cursor.
pub fn read_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    #[cfg(unix)]
    return std::os::unix::fs::FileExt::read_at(file, buf, offset);
    #[cfg(windows)]
    return std::os::windows::fs::FileExt::seek_read(file, buf, offset);
}

/// Copies something that is not a plain file (a pipe from a content provider)
/// or that will not outlive this process into `dir`.
pub fn spool(reader: &mut dyn Read, dir: &Path, name: &str) -> Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let mut n = 0;
    let (path, mut file) = loop {
        let path = dir.join(format!("{n}-{}", sanitize(name)?.replace('/', "_")));
        match File::options().write(true).create_new(true).open(&path) {
            Ok(file) => break (path, file),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => n += 1,
            Err(e) => return Err(e.into()),
        }
    };
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => return Ok(path),
            Ok(n) => file.write_all(&buf[..n])?,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
}

/// Turns a peer-supplied path into one that stays inside the download folder
/// and is valid on every platform.
pub fn sanitize(path: &str) -> Result<String> {
    let mut parts = Vec::new();
    for part in path.split(['/', '\\']) {
        let clean: String = part
            .chars()
            .map(|c| {
                if c.is_control() || r#"<>:"|?*"#.contains(c) {
                    '_'
                } else {
                    c
                }
            })
            .collect();
        let clean = clean.trim_end_matches(['.', ' ']).trim_start();
        if clean.is_empty() {
            // Also covers "." and "..".
            continue;
        }
        parts.push(shorten(clean, 200));
    }
    if parts.is_empty() {
        bail!("a file has no usable name");
    }
    Ok(parts.join("/"))
}

fn shorten(name: &str, max: usize) -> String {
    if name.len() <= max {
        return name.to_owned();
    }
    let (stem, ext) = split_ext(name);
    let ext = if ext.len() > 20 { "" } else { ext };
    let mut end = max - ext.len();
    while !stem.is_char_boundary(end.min(stem.len())) {
        end -= 1;
    }
    format!("{}{ext}", &stem[..end.min(stem.len())])
}

fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 => name.split_at(i),
        _ => (name, ""),
    }
}

pub fn partial_dir(download_dir: &Path, id: &str) -> PathBuf {
    download_dir.join(PARTIAL_DIR).join(id)
}

/// Moves finished files into place. Existing files are never overwritten: the
/// new top-level name gets a number instead. Returns the top-level results.
pub fn commit(download_dir: &Path, partial: &Path, files: &[OfferFile]) -> Result<Vec<PathBuf>> {
    let mut roots: Vec<(String, PathBuf)> = Vec::new();
    for (index, file) in files.iter().enumerate() {
        let name = sanitize(&file.path)?;
        let (top, rest) = match name.split_once('/') {
            Some((top, rest)) => (top, Some(rest)),
            None => (name.as_str(), None),
        };
        let existing = rest
            .and_then(|_| roots.iter().find(|(t, _)| t == top))
            .map(|(_, p)| p.clone());
        let root = match existing {
            Some(root) => root,
            None => {
                let root = free_name(download_dir, top, rest.is_some());
                roots.push((
                    if rest.is_some() {
                        top.to_owned()
                    } else {
                        String::new()
                    },
                    root.clone(),
                ));
                root
            }
        };
        let target = match rest {
            Some(rest) => {
                let target = root.join(rest);
                std::fs::create_dir_all(target.parent().context("no parent folder")?)?;
                if target.exists() {
                    free_name(
                        target.parent().context("no parent folder")?,
                        &target.file_name().context("no name")?.to_string_lossy(),
                        false,
                    )
                } else {
                    target
                }
            }
            None => root,
        };
        let from = partial.join(index.to_string());
        if let Some(mtime) = file.mtime
            && let Ok(handle) = File::options().write(true).open(&from)
        {
            // Cosmetic, and some filesystems refuse it.
            let _ = handle.set_modified(UNIX_EPOCH + Duration::from_secs(mtime));
        }
        std::fs::rename(&from, &target)
            .with_context(|| format!("could not save {}", target.display()))?;
    }
    let _ = std::fs::remove_dir_all(partial);
    let _ = std::fs::remove_dir(download_dir.join(PARTIAL_DIR));
    Ok(roots.into_iter().map(|(_, path)| path).collect())
}

fn free_name(dir: &Path, name: &str, is_dir: bool) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let (stem, ext) = if is_dir { (name, "") } else { split_ext(name) };
    (1..)
        .map(|n| dir.join(format!("{stem} ({n}){ext}")))
        .find(|p| !p.exists())
        .expect("unbounded range")
}

/// Drops downloads whose sender never came back.
pub fn clean_partials(download_dir: &Path) {
    let dir = download_dir.join(PARTIAL_DIR);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| SystemTime::now().duration_since(t).ok())
            .is_some_and(|age| age > PARTIAL_MAX_AGE);
        if old {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
    let _ = std::fs::remove_dir(dir);
}

/// Free bytes on the filesystem holding `dir`, if the platform says.
pub fn free_space(dir: &Path) -> Option<u64> {
    #[cfg(unix)]
    return rustix::fs::statvfs(dir)
        .ok()
        .map(|s| s.f_bavail.saturating_mul(s.f_frsize));
    #[cfg(not(unix))]
    {
        let _ = dir;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hostile_paths_stay_inside() {
        assert_eq!(sanitize("../../etc/passwd").unwrap(), "etc/passwd");
        assert_eq!(sanitize("/abs/file").unwrap(), "abs/file");
        assert_eq!(sanitize("a\\..\\b.txt").unwrap(), "a/b.txt");
        assert_eq!(sanitize("what?.txt").unwrap(), "what_.txt");
        assert!(sanitize("..").is_err());
        assert!(sanitize("").is_err());
        let long = format!("{}.jpeg", "ü".repeat(300));
        let short = sanitize(&long).unwrap();
        assert!(short.len() <= 200 && short.ends_with(".jpeg"));
    }

    fn offer(path: &str) -> OfferFile {
        OfferFile {
            path: path.into(),
            size: 1,
            mtime: Some(1_000_000_000),
        }
    }

    #[test]
    fn commit_never_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "old").unwrap();
        std::fs::create_dir(dir.path().join("trip")).unwrap();
        let partial = partial_dir(dir.path(), "t1");
        std::fs::create_dir_all(&partial).unwrap();
        let files = [
            offer("a.txt"),
            offer("trip/1.jpg"),
            offer("trip/day 2/2.jpg"),
            offer("a.txt"),
        ];
        for i in 0..files.len() {
            std::fs::write(partial.join(i.to_string()), i.to_string()).unwrap();
        }
        let saved = commit(dir.path(), &partial, &files).unwrap();
        let read = |p: &str| std::fs::read_to_string(dir.path().join(p)).unwrap();
        assert_eq!(read("a.txt"), "old");
        assert_eq!(read("a (1).txt"), "0");
        assert_eq!(read("trip (1)/1.jpg"), "1");
        assert_eq!(read("trip (1)/day 2/2.jpg"), "2");
        assert_eq!(read("a (2).txt"), "3");
        assert_eq!(saved.len(), 3);
        assert!(!dir.path().join(PARTIAL_DIR).exists());
    }
}
