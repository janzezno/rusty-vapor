//! The account's library, kept on disk between starts.
//!
//! It lets the app show the library before it is online, and lets
//! [`library::refresh`](crate::library::refresh) fetch only what changed.
//!
//! The file is a small versioned binary format. A missing, damaged or
//! outdated file is treated as "no cache"; the library is then loaded in full.
//! Reads and writes block: from async code, run them in `spawn_blocking`.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};

use crate::library::{AppKind, OwnedApp};

const MAGIC: &[u8; 4] = b"RVLC";
const VERSION: u32 = 1;

/// What the cache knows about one account's library.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LibraryCache {
    /// PICS change number the cache is up to date with; 0 when empty.
    pub change_number: u32,
    /// Licensed packages, with the apps each one grants.
    pub packages: HashMap<u32, CachedPackage>,
    /// Owned apps that have usable info.
    pub apps: HashMap<u32, CachedApp>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedPackage {
    pub change_number: u32,
    pub appids: Vec<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedApp {
    pub change_number: u32,
    pub name: String,
    pub kind: AppKind,
}

impl LibraryCache {
    pub fn is_empty(&self) -> bool {
        self.packages.is_empty() && self.apps.is_empty()
    }

    /// The owned apps, sorted by name.
    pub fn apps(&self) -> Vec<OwnedApp> {
        let mut apps: Vec<OwnedApp> = self
            .apps
            .iter()
            .map(|(&appid, app)| OwnedApp {
                appid,
                name: app.name.clone(),
                kind: app.kind,
            })
            .collect();
        apps.sort_by_cached_key(|a| (a.name.to_lowercase(), a.appid));
        apps
    }
}

/// Reads the cache for `account`. `None` if there is none or it is unusable.
pub fn load(account: &str) -> Option<LibraryCache> {
    load_from(&path_for(account)?)
}

/// Writes the cache for `account`, replacing the old file in one step.
pub fn save(account: &str, cache: &LibraryCache) -> io::Result<()> {
    let path = path_for(account).ok_or_else(|| io::Error::other("no cache directory"))?;
    save_to(&path, cache)
}

/// Deletes the cache for `account`, if there is one.
pub fn clear(account: &str) -> io::Result<()> {
    let Some(path) = path_for(account) else { return Ok(()) };
    match std::fs::remove_file(path) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

fn load_from(path: &Path) -> Option<LibraryCache> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) => {
            if err.kind() != io::ErrorKind::NotFound {
                tracing::warn!(path = %path.display(), %err, "could not read library cache");
            }
            return None;
        }
    };
    let cache = decode(&bytes);
    if cache.is_none() {
        tracing::warn!(path = %path.display(), "library cache is damaged or outdated, ignoring it");
    }
    cache
}

fn save_to(path: &Path, cache: &LibraryCache) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, encode(cache))?;
    std::fs::rename(&tmp, path)
}

fn path_for(account: &str) -> Option<PathBuf> {
    // Steam account names are [a-z0-9_]; keep the file name safe regardless.
    let name: String = account
        .to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    if name.is_empty() {
        return None;
    }
    Some(cache_dir()?.join("rusty-vapor").join(format!("library-{name}.bin")))
}

/// The per-user cache directory of the OS.
fn cache_dir() -> Option<PathBuf> {
    let env_dir = |var: &str| std::env::var_os(var).map(PathBuf::from).filter(|p| p.is_absolute());
    if cfg!(windows) {
        env_dir("LOCALAPPDATA")
    } else if cfg!(target_os = "macos") {
        env_dir("HOME").map(|home| home.join("Library/Caches"))
    } else {
        env_dir("XDG_CACHE_HOME").or_else(|| env_dir("HOME").map(|home| home.join(".cache")))
    }
}

fn kind_to_u8(kind: AppKind) -> u8 {
    match kind {
        AppKind::Game => 0,
        AppKind::Application => 1,
        AppKind::Tool => 2,
        AppKind::Demo => 3,
        AppKind::Dlc => 4,
        AppKind::Other => 5,
    }
}

fn kind_from_u8(byte: u8) -> AppKind {
    match byte {
        0 => AppKind::Game,
        1 => AppKind::Application,
        2 => AppKind::Tool,
        3 => AppKind::Demo,
        4 => AppKind::Dlc,
        _ => AppKind::Other,
    }
}

// Layout, all integers little-endian:
//   "RVLC" u32:version u32:change_number
//   u32:count { u32:packageid u32:change_number u32:count { u32:appid } }
//   u32:count { u32:appid u32:change_number u8:kind u32:len bytes:name }

fn encode(cache: &LibraryCache) -> Vec<u8> {
    let mut out = Vec::with_capacity(16 + cache.packages.len() * 16 + cache.apps.len() * 32);
    let put = |out: &mut Vec<u8>, v: u32| out.extend_from_slice(&v.to_le_bytes());
    out.extend_from_slice(MAGIC);
    put(&mut out, VERSION);
    put(&mut out, cache.change_number);

    put(&mut out, cache.packages.len() as u32);
    for (&id, package) in &cache.packages {
        put(&mut out, id);
        put(&mut out, package.change_number);
        put(&mut out, package.appids.len() as u32);
        for &appid in &package.appids {
            put(&mut out, appid);
        }
    }

    put(&mut out, cache.apps.len() as u32);
    for (&id, app) in &cache.apps {
        put(&mut out, id);
        put(&mut out, app.change_number);
        out.push(kind_to_u8(app.kind));
        put(&mut out, app.name.len() as u32);
        out.extend_from_slice(app.name.as_bytes());
    }
    out
}

fn decode(bytes: &[u8]) -> Option<LibraryCache> {
    let mut r = Reader(bytes);
    if r.take(4)? != MAGIC || r.u32()? != VERSION {
        return None;
    }
    let change_number = r.u32()?;

    let count = r.u32()? as usize;
    // Counts come from the file: cap preallocation by what the bytes can hold.
    let mut packages = HashMap::with_capacity(count.min(r.0.len() / 12));
    for _ in 0..count {
        let id = r.u32()?;
        let change_number = r.u32()?;
        let n = r.u32()? as usize;
        let mut appids = Vec::with_capacity(n.min(r.0.len() / 4));
        for _ in 0..n {
            appids.push(r.u32()?);
        }
        packages.insert(id, CachedPackage { change_number, appids });
    }

    let count = r.u32()? as usize;
    let mut apps = HashMap::with_capacity(count.min(r.0.len() / 13));
    for _ in 0..count {
        let id = r.u32()?;
        let change_number = r.u32()?;
        let kind = kind_from_u8(r.take(1)?[0]);
        let len = r.u32()? as usize;
        let name = std::str::from_utf8(r.take(len)?).ok()?.to_owned();
        apps.insert(
            id,
            CachedApp {
                change_number,
                name,
                kind,
            },
        );
    }

    r.0.is_empty().then_some(LibraryCache {
        change_number,
        packages,
        apps,
    })
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if self.0.len() < n {
            return None;
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Some(head)
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> LibraryCache {
        LibraryCache {
            change_number: 31_000_000,
            packages: HashMap::from([
                (
                    17906,
                    CachedPackage {
                        change_number: 5,
                        appids: vec![10, 20],
                    },
                ),
                (
                    1,
                    CachedPackage {
                        change_number: 0,
                        appids: vec![],
                    },
                ),
            ]),
            apps: HashMap::from([
                (
                    10,
                    CachedApp {
                        change_number: 7,
                        name: "Žluťoučký kůň".into(),
                        kind: AppKind::Game,
                    },
                ),
                (
                    20,
                    CachedApp {
                        change_number: 8,
                        name: "a tool".into(),
                        kind: AppKind::Tool,
                    },
                ),
            ]),
        }
    }

    #[test]
    fn round_trip() {
        let cache = sample();
        assert_eq!(decode(&encode(&cache)), Some(cache));
        assert_eq!(decode(&encode(&LibraryCache::default())), Some(LibraryCache::default()));
    }

    #[test]
    fn rejects_damaged_or_outdated() {
        let bytes = encode(&sample());
        for len in 0..bytes.len() {
            assert_eq!(decode(&bytes[..len]), None, "truncated to {len}");
        }
        let mut longer = bytes.clone();
        longer.push(0);
        assert_eq!(decode(&longer), None);

        let mut newer = bytes.clone();
        newer[4..8].copy_from_slice(&(VERSION + 1).to_le_bytes());
        assert_eq!(decode(&newer), None);

        let mut wrong_magic = bytes;
        wrong_magic[0] = b'X';
        assert_eq!(decode(&wrong_magic), None);
    }

    #[test]
    fn huge_count_does_not_allocate() {
        let mut bytes = MAGIC.to_vec();
        bytes.extend_from_slice(&VERSION.to_le_bytes());
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(decode(&bytes), None);
    }

    #[test]
    fn apps_sorted_by_name() {
        let names: Vec<String> = sample().apps().into_iter().map(|a| a.name).collect();
        assert_eq!(names, ["a tool", "Žluťoučký kůň"]);
    }

    #[test]
    fn save_and_load_file() {
        let dir = std::env::temp_dir().join(format!("rusty-vapor-cache-test-{}", std::process::id()));
        let path = dir.join("nested").join("library-test.bin");
        let cache = sample();
        save_to(&path, &cache).unwrap();
        assert_eq!(load_from(&path), Some(cache.clone()));
        assert!(!path.with_extension("tmp").exists());

        // Saving again replaces the file.
        let empty = LibraryCache::default();
        save_to(&path, &empty).unwrap();
        assert_eq!(load_from(&path), Some(empty));

        std::fs::write(&path, b"garbage").unwrap();
        assert_eq!(load_from(&path), None);
        assert_eq!(load_from(&dir.join("missing.bin")), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn file_name_is_safe() {
        let Some(path) = path_for("Some/../User") else { return };
        assert!(path.ends_with("rusty-vapor/library-someuser.bin"));
        assert_eq!(path_for("../"), None);
    }
}
