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

use crate::art::{AppArt, LogoPin, LogoPosition};
use crate::auto_cloud::{AutoCloud, RootOverride, SaveRule};
use crate::launch::LaunchOption;
use crate::library::{AppKind, OwnedApp};

const MAGIC: &[u8; 4] = b"RVLC";
const VERSION: u32 = 6;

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
    /// Every launch option for the public branch, from `config/launch`.
    pub launch: Vec<LaunchOption>,
    /// The Steam Linux Runtime the native Linux build runs inside, if any.
    pub linux_runtime: Option<String>,
    /// For DLC and demos, the game it belongs to.
    pub parent: Option<u32>,
    /// Where its pictures are on Steam's CDN.
    pub art: AppArt,
    /// Its Auto-Cloud rules.
    pub auto_cloud: AutoCloud,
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
                launch: app.launch.clone(),
                linux_runtime: app.linux_runtime.clone(),
                parent: app.parent,
                art: app.art.clone(),
                auto_cloud: app.auto_cloud.clone(),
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
    Some(
        crate::dirs::cache_dir()?
            .join("rusty-vapor")
            .join(format!("library-{name}.bin")),
    )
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
//   u32:count { u32:appid u32:change_number u8:kind str:name
//               u32:count { str:executable str:arguments str:workingdir
//                           str:description str:kind str:oslist u8:arch }
//               str:linux_runtime (empty for none) u32:parent (0 for none)
//               str:cover str:hero str:logo str:icon (empty for none)
//               u8:logo_pin u16:logo_width u16:logo_height
//               u32:count { str:root str:path str:pattern u8:recursive
//                           u32:count { str:platform } }
//               u32:count { str:root str:os u8:equal str:use_instead str:add_path
//                           u32:count { str:find str:replace } } }
//   str = u32:len bytes (UTF-8)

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
        put_str(&mut out, &app.name);
        put(&mut out, app.launch.len() as u32);
        for o in &app.launch {
            for text in [
                &o.executable,
                &o.arguments,
                &o.workingdir,
                &o.description,
                &o.kind,
                &o.oslist,
            ] {
                put_str(&mut out, text);
            }
            out.push(o.arch);
        }
        put_str(&mut out, app.linux_runtime.as_deref().unwrap_or_default());
        put(&mut out, app.parent.unwrap_or(0));
        let art = &app.art;
        for path in [&art.cover, &art.hero, &art.logo, &art.icon] {
            put_str(&mut out, path.as_deref().unwrap_or_default());
        }
        out.push(art.logo_position.pin.to_u8());
        out.extend_from_slice(&art.logo_position.width.to_le_bytes());
        out.extend_from_slice(&art.logo_position.height.to_le_bytes());
        let auto = &app.auto_cloud;
        put(&mut out, auto.rules.len() as u32);
        for rule in &auto.rules {
            for text in [&rule.root, &rule.path, &rule.pattern] {
                put_str(&mut out, text);
            }
            out.push(u8::from(rule.recursive));
            put(&mut out, rule.platforms.len() as u32);
            for platform in &rule.platforms {
                put_str(&mut out, platform);
            }
        }
        put(&mut out, auto.overrides.len() as u32);
        for o in &auto.overrides {
            put_str(&mut out, &o.root);
            put_str(&mut out, &o.os);
            out.push(u8::from(o.equal));
            put_str(&mut out, &o.use_instead);
            put_str(&mut out, &o.add_path);
            put(&mut out, o.transforms.len() as u32);
            for (find, replace) in &o.transforms {
                put_str(&mut out, find);
                put_str(&mut out, replace);
            }
        }
    }
    out
}

fn put_str(out: &mut Vec<u8>, text: &str) {
    out.extend_from_slice(&(text.len() as u32).to_le_bytes());
    out.extend_from_slice(text.as_bytes());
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
    let mut apps = HashMap::with_capacity(count.min(r.0.len() / 17));
    for _ in 0..count {
        let id = r.u32()?;
        let change_number = r.u32()?;
        let kind = kind_from_u8(r.take(1)?[0]);
        let name = r.string()?;
        let n = r.u32()? as usize;
        let mut launch = Vec::with_capacity(n.min(r.0.len() / 25));
        for _ in 0..n {
            launch.push(LaunchOption {
                executable: r.string()?,
                arguments: r.string()?,
                workingdir: r.string()?,
                description: r.string()?,
                kind: r.string()?,
                oslist: r.string()?,
                arch: r.take(1)?[0],
            });
        }
        let linux_runtime = Some(r.string()?).filter(|s| !s.is_empty());
        let parent = Some(r.u32()?).filter(|&p| p != 0);
        let mut path = || Some(Some(r.string()?).filter(|s| !s.is_empty()));
        let (cover, hero, logo, icon) = (path()?, path()?, path()?, path()?);
        let logo_position = LogoPosition {
            pin: LogoPin::from_u8(r.take(1)?[0]),
            width: r.u16()?,
            height: r.u16()?,
        };
        let art = AppArt {
            cover,
            hero,
            logo,
            icon,
            logo_position,
        };
        let auto_cloud = r.auto_cloud()?;
        apps.insert(
            id,
            CachedApp {
                change_number,
                name,
                kind,
                launch,
                linux_runtime,
                parent,
                art,
                auto_cloud,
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

    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?))
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    /// Up to `n` items of the smallest size `min`, read by `item`: the count
    /// comes from the file, so preallocation is capped by what is left.
    fn list<T>(&mut self, min: usize, mut item: impl FnMut(&mut Self) -> Option<T>) -> Option<Vec<T>> {
        let n = self.u32()? as usize;
        let mut out = Vec::with_capacity(n.min(self.0.len() / min));
        for _ in 0..n {
            out.push(item(self)?);
        }
        Some(out)
    }

    fn auto_cloud(&mut self) -> Option<AutoCloud> {
        let rules = self.list(17, |r| {
            Some(SaveRule {
                root: r.string()?,
                path: r.string()?,
                pattern: r.string()?,
                recursive: r.take(1)?[0] != 0,
                platforms: r.list(4, Reader::string)?,
            })
        })?;
        let overrides = self.list(22, |r| {
            Some(RootOverride {
                root: r.string()?,
                os: r.string()?,
                equal: r.take(1)?[0] != 0,
                use_instead: r.string()?,
                add_path: r.string()?,
                transforms: r.list(8, |r| Some((r.string()?, r.string()?)))?,
            })
        })?;
        Some(AutoCloud { rules, overrides })
    }

    fn string(&mut self) -> Option<String> {
        let len = self.u32()? as usize;
        Some(std::str::from_utf8(self.take(len)?).ok()?.to_owned())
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
                        launch: vec![
                            LaunchOption {
                                executable: r"bin\game.exe".into(),
                                arguments: "-novid".into(),
                                workingdir: "bin".into(),
                                description: "Hrát".into(),
                                kind: "default".into(),
                                oslist: "windows".into(),
                                arch: 64,
                            },
                            LaunchOption {
                                executable: "game.sh".into(),
                                arguments: String::new(),
                                workingdir: String::new(),
                                description: String::new(),
                                kind: String::new(),
                                oslist: String::new(),
                                arch: 0,
                            },
                        ],
                        linux_runtime: Some("SteamLinuxRuntime_sniper".into()),
                        parent: None,
                        art: AppArt {
                            cover: Some("480bd879/library_600x900.jpg".into()),
                            hero: Some("library_hero.jpg".into()),
                            logo: None,
                            icon: Some("823158b3".into()),
                            logo_position: LogoPosition {
                                pin: LogoPin::BottomCenter,
                                width: 691,
                                height: 1000,
                            },
                        },
                        auto_cloud: AutoCloud {
                            rules: vec![SaveRule {
                                root: "WinAppDataRoaming".into(),
                                path: "Hra/{64BitSteamID}".into(),
                                pattern: "*.sav".into(),
                                recursive: true,
                                platforms: vec!["Windows".into(), "Linux".into()],
                            }],
                            overrides: vec![RootOverride {
                                root: "WinAppDataRoaming".into(),
                                os: "Linux".into(),
                                equal: true,
                                use_instead: "LinuxXdgDataHome".into(),
                                add_path: "hra".into(),
                                transforms: vec![("Hra".into(), "hra".into())],
                            }],
                        },
                    },
                ),
                (
                    20,
                    CachedApp {
                        change_number: 8,
                        name: "a DLC".into(),
                        kind: AppKind::Dlc,
                        launch: vec![],
                        linux_runtime: None,
                        parent: Some(10),
                        art: AppArt::default(),
                        auto_cloud: AutoCloud::default(),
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
        assert_eq!(names, ["a DLC", "Žluťoučký kůň"]);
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
