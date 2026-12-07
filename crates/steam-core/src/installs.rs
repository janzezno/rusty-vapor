//! The library folder games are installed into, laid out like the official
//! client's:
//!
//! ```text
//! <library>/steamapps/appmanifest_<appid>.acf   what is installed (text VDF)
//! <library>/steamapps/common/<installdir>/      the game files
//! <library>/steamapps/depotcache/<depot>_<manifest>.manifest
//!                                               installed manifests, to diff updates against
//! <library>/steamapps/downloading/<appid>.rvstate
//!                                               progress of an unfinished install
//! ```
//!
//! Everything here blocks: from async code, run it in `spawn_blocking`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use steam_content::Manifest;

use crate::vdf::{self, Vdf};

/// `StateFlags` of a finished install.
const STATE_INSTALLED: i64 = 4;
/// `StateFlags` while installing or updating (update required + started).
const STATE_UPDATING: i64 = 1026;

#[derive(Debug, Clone)]
pub struct LibraryFolder {
    root: PathBuf,
}

/// One app's `appmanifest_<appid>.acf`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledApp {
    pub appid: u32,
    pub name: String,
    pub installdir: String,
    pub buildid: u32,
    /// `false` while an install or update is unfinished.
    pub complete: bool,
    pub depots: Vec<InstalledDepot>,
    pub size_on_disk: u64,
    /// The Windows build, installed on another OS.
    pub windows_build: bool,
    pub last_updated: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InstalledDepot {
    pub id: u32,
    pub manifest: u64,
    pub size: u64,
}

/// How far an unfinished install got: per depot, the target manifest and the
/// indices of its files already in place.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Progress {
    pub depots: BTreeMap<u32, DepotProgress>,
    /// A check of the installed files, not an install: each depot's `done`
    /// holds the files found intact or already repaired.
    pub verify: bool,
    /// For a check: how many files its repair has written so far, over
    /// every run of it. Directories and links it made aren't counted.
    pub repaired: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DepotProgress {
    pub manifest: u64,
    pub done: HashSet<usize>,
    /// Every file of the depot is in place.
    pub complete: bool,
}

impl LibraryFolder {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        LibraryFolder { root: root.into() }
    }

    /// The default folder (see [`crate::dirs::library_dir`]).
    pub fn default_location() -> Option<Self> {
        crate::dirs::library_dir().map(Self::new)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn steamapps(&self) -> PathBuf {
        self.root.join("steamapps")
    }

    /// Where an app's files go. Fails if `installdir` would lead elsewhere.
    pub fn install_path(&self, installdir: &str) -> io::Result<PathBuf> {
        let rel = steam_content::install::safe_path(installdir)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, format!("unsafe installdir {installdir:?}")))?;
        Ok(self.steamapps().join("common").join(rel))
    }

    fn acf_path(&self, appid: u32) -> PathBuf {
        self.steamapps().join(format!("appmanifest_{appid}.acf"))
    }

    fn progress_path(&self, appid: u32) -> PathBuf {
        self.steamapps().join("downloading").join(format!("{appid}.rvstate"))
    }

    fn manifest_path(&self, depot: u32, manifest: u64) -> PathBuf {
        self.steamapps()
            .join("depotcache")
            .join(format!("{depot}_{manifest}.manifest"))
    }

    /// Every app with an `.acf` in this folder.
    pub fn scan(&self) -> HashMap<u32, InstalledApp> {
        let Ok(entries) = std::fs::read_dir(self.steamapps()) else {
            return HashMap::new();
        };
        entries
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().into_string().ok()?;
                let appid: u32 = name.strip_prefix("appmanifest_")?.strip_suffix(".acf")?.parse().ok()?;
                let app = self.read_acf(appid);
                if app.is_none() {
                    tracing::warn!(file = %e.path().display(), "unreadable app manifest");
                }
                app.map(|app| (appid, app))
            })
            .collect()
    }

    pub fn read_acf(&self, appid: u32) -> Option<InstalledApp> {
        let text = std::fs::read_to_string(self.acf_path(appid)).ok()?;
        let (_, root) = vdf::parse_text(&text).ok()?;
        let num = |v: Option<&Vdf>| v.and_then(Vdf::as_i64).unwrap_or_default();
        let depots = root
            .get("InstalledDepots")
            .map(|d| {
                d.entries()
                    .iter()
                    .filter_map(|(id, depot)| {
                        Some(InstalledDepot {
                            id: id.parse().ok()?,
                            manifest: depot.get("manifest")?.as_str()?.parse().ok()?,
                            size: num(depot.get("size")) as u64,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        Some(InstalledApp {
            appid: num(root.get("appid")) as u32,
            name: root.get("name").and_then(Vdf::as_str).unwrap_or_default().to_owned(),
            installdir: root.get("installdir").and_then(Vdf::as_str)?.to_owned(),
            buildid: num(root.get("buildid")) as u32,
            complete: num(root.get("StateFlags")) == STATE_INSTALLED,
            depots,
            size_on_disk: num(root.get("SizeOnDisk")) as u64,
            windows_build: root
                .path(&["UserConfig", "platform_override_source"])
                .and_then(Vdf::as_str)
                == Some("windows"),
            last_updated: num(root.get("LastUpdated")) as u64,
        })
    }

    pub fn write_acf(&self, app: &InstalledApp) -> io::Result<()> {
        let s = |v: &dyn ToString| Vdf::Str(v.to_string());
        let mut user_config = vec![("language".to_owned(), s(&"english"))];
        if app.windows_build {
            user_config.push((
                "platform_override_dest".into(),
                s(&crate::depots::Platform::current().name()),
            ));
            user_config.push(("platform_override_source".into(), s(&"windows")));
        }
        let state = if app.complete { STATE_INSTALLED } else { STATE_UPDATING };
        let root = Vdf::Map(vec![
            ("appid".into(), s(&app.appid)),
            ("Universe".into(), s(&1)),
            ("name".into(), s(&app.name)),
            ("StateFlags".into(), s(&state)),
            ("installdir".into(), s(&app.installdir)),
            ("LastUpdated".into(), s(&app.last_updated)),
            ("SizeOnDisk".into(), s(&app.size_on_disk)),
            ("buildid".into(), s(&app.buildid)),
            (
                "InstalledDepots".into(),
                Vdf::Map(
                    app.depots
                        .iter()
                        .map(|d| {
                            (
                                d.id.to_string(),
                                Vdf::Map(vec![("manifest".into(), s(&d.manifest)), ("size".into(), s(&d.size))]),
                            )
                        })
                        .collect(),
                ),
            ),
            ("UserConfig".into(), Vdf::Map(user_config.clone())),
            ("MountedConfig".into(), Vdf::Map(user_config)),
        ]);
        write_atomic(&self.acf_path(app.appid), vdf::to_text("AppState", &root).as_bytes())
    }

    pub fn read_progress(&self, appid: u32) -> Option<Progress> {
        let text = std::fs::read_to_string(self.progress_path(appid)).ok()?;
        let (_, root) = vdf::parse_text(&text).ok()?;
        let depots = root
            .get("depots")?
            .entries()
            .iter()
            .filter_map(|(id, d)| {
                let done = d.get("done").and_then(Vdf::as_str).unwrap_or_default();
                Some((
                    id.parse().ok()?,
                    DepotProgress {
                        manifest: d.get("manifest")?.as_str()?.parse().ok()?,
                        done: done.split(',').filter_map(|i| i.parse().ok()).collect(),
                        complete: d.get("complete").and_then(Vdf::as_i64) == Some(1),
                    },
                ))
            })
            .collect();
        let verify = root.get("verify").and_then(Vdf::as_i64) == Some(1);
        let repaired = root
            .get("repaired")
            .and_then(Vdf::as_i64)
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(0);
        Some(Progress {
            depots,
            verify,
            repaired,
        })
    }

    pub fn write_progress(&self, appid: u32, progress: &Progress) -> io::Result<()> {
        let depots = progress
            .depots
            .iter()
            .map(|(id, d)| {
                let mut done: Vec<usize> = d.done.iter().copied().collect();
                done.sort_unstable();
                let done: Vec<String> = done.iter().map(usize::to_string).collect();
                (
                    id.to_string(),
                    Vdf::Map(vec![
                        ("manifest".into(), Vdf::Str(d.manifest.to_string())),
                        ("complete".into(), Vdf::Str(u8::from(d.complete).to_string())),
                        ("done".into(), Vdf::Str(done.join(","))),
                    ]),
                )
            })
            .collect();
        let mut root = vec![("depots".into(), Vdf::Map(depots))];
        if progress.verify {
            root.push(("verify".into(), Vdf::Str("1".into())));
            root.push(("repaired".into(), Vdf::Str(progress.repaired.to_string())));
        }
        let root = Vdf::Map(root);
        write_atomic(&self.progress_path(appid), vdf::to_text("rvstate", &root).as_bytes())
    }

    pub fn has_progress(&self, appid: u32) -> bool {
        self.progress_path(appid).exists()
    }

    pub fn clear_progress(&self, appid: u32) -> io::Result<()> {
        remove_file(&self.progress_path(appid))
    }

    /// A manifest kept from an earlier install, if there is one.
    pub fn read_manifest(&self, depot: u32, manifest: u64) -> Option<Manifest> {
        let bytes = std::fs::read(self.manifest_path(depot, manifest)).ok()?;
        Manifest::parse(&bytes, None)
            .inspect_err(|err| tracing::warn!(depot, manifest, %err, "unreadable cached manifest"))
            .ok()
    }

    pub fn write_manifest(&self, manifest: &Manifest) -> io::Result<()> {
        write_atomic(
            &self.manifest_path(manifest.depot_id, manifest.gid),
            &manifest.to_bytes(),
        )
    }

    pub fn remove_manifest(&self, depot: u32, manifest: u64) -> io::Result<()> {
        remove_file(&self.manifest_path(depot, manifest))
    }

    /// Deletes an app's files, its `.acf`, any unfinished progress and the
    /// manifests kept for it.
    pub fn uninstall(&self, app: &InstalledApp) -> io::Result<()> {
        let dir = self.install_path(&app.installdir)?;
        match std::fs::remove_dir_all(&dir) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
            _ => {}
        }
        for depot in &app.depots {
            self.remove_manifest(depot.id, depot.manifest)?;
        }
        if let Some(progress) = self.read_progress(app.appid) {
            for (&id, depot) in &progress.depots {
                self.remove_manifest(id, depot.manifest)?;
            }
        }
        self.clear_progress(app.appid)?;
        remove_file(&self.acf_path(app.appid))
    }
}

/// Seconds since the Unix epoch, for `LastUpdated`.
pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}

fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

fn remove_file(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> InstalledApp {
        InstalledApp {
            appid: 10,
            name: "Counter \"Strike\"".into(),
            installdir: "Half-Life".into(),
            buildid: 4242,
            complete: true,
            depots: vec![
                InstalledDepot {
                    id: 11,
                    manifest: 7_604_377_918_839_582_995,
                    size: 100,
                },
                InstalledDepot {
                    id: 12,
                    manifest: 1,
                    size: 0,
                },
            ],
            size_on_disk: 100,
            windows_build: true,
            last_updated: 1_765_000_000,
        }
    }

    #[test]
    fn acf_round_trip_and_scan() {
        let dir = tempfile::tempdir().unwrap();
        let lib = LibraryFolder::new(dir.path());
        let app = sample();
        lib.write_acf(&app).unwrap();
        assert_eq!(lib.read_acf(10), Some(app.clone()));

        let unfinished = InstalledApp {
            appid: 20,
            complete: false,
            windows_build: false,
            ..app.clone()
        };
        lib.write_acf(&unfinished).unwrap();
        std::fs::write(dir.path().join("steamapps/appmanifest_30.acf"), "garbage").unwrap();
        let found = lib.scan();
        assert_eq!(found.len(), 2);
        assert_eq!(found[&20], unfinished);

        let text = std::fs::read_to_string(dir.path().join("steamapps/appmanifest_10.acf")).unwrap();
        assert!(text.contains("\t\"StateFlags\"\t\t\"4\"\n"), "{text}");
        assert!(text.contains("\"platform_override_source\"\t\t\"windows\""));
    }

    #[test]
    fn progress_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let lib = LibraryFolder::new(dir.path());
        assert_eq!(lib.read_progress(10), None);
        let progress = Progress {
            depots: BTreeMap::from([
                (
                    11,
                    DepotProgress {
                        manifest: 99,
                        done: HashSet::from([0, 5, 2]),
                        complete: false,
                    },
                ),
                (
                    12,
                    DepotProgress {
                        manifest: 98,
                        done: HashSet::new(),
                        complete: true,
                    },
                ),
            ]),
            verify: false,
            repaired: 0,
        };
        lib.write_progress(10, &progress).unwrap();
        assert!(lib.has_progress(10));
        assert_eq!(lib.read_progress(10), Some(progress.clone()));
        let checking = Progress {
            verify: true,
            repaired: 3,
            ..progress
        };
        lib.write_progress(10, &checking).unwrap();
        assert_eq!(lib.read_progress(10), Some(checking));
        lib.clear_progress(10).unwrap();
        assert!(!lib.has_progress(10));
    }

    #[test]
    fn uninstall_removes_everything_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let lib = LibraryFolder::new(dir.path());
        let app = sample();
        let game = lib.install_path(&app.installdir).unwrap();
        std::fs::create_dir_all(game.join("bin")).unwrap();
        std::fs::write(game.join("bin/game"), b"x").unwrap();
        let other = lib.install_path("Other Game").unwrap();
        std::fs::create_dir_all(&other).unwrap();
        lib.write_acf(&app).unwrap();
        let manifest = Manifest {
            depot_id: 11,
            gid: app.depots[0].manifest,
            creation_time: 0,
            files: vec![],
        };
        lib.write_manifest(&manifest).unwrap();
        assert_eq!(lib.read_manifest(11, manifest.gid), Some(manifest.clone()));

        lib.uninstall(&app).unwrap();
        assert!(!game.exists());
        assert!(other.exists());
        assert!(lib.read_acf(10).is_none());
        assert!(lib.read_manifest(11, manifest.gid).is_none());
    }

    #[test]
    fn rejects_unsafe_installdir() {
        let lib = LibraryFolder::new("/lib");
        assert!(lib.install_path("../..").is_err());
        assert!(lib.install_path("/home").is_err());
        assert!(lib.install_path("").is_err());
        assert!(lib.install_path("Portal 2").is_ok());
    }
}
