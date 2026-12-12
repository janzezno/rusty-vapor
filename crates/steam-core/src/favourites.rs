//! The games the player marked as favourites, kept on disk.
//!
//! The official client keeps these in Steam's cloud-synced collections; here
//! they stay on this machine. The file is `favourites.vdf` in rusty-vapor's
//! data folder, next to `played.vdf` and shared the same way: the library only
//! shows games the account owns, so another account's favourites don't show.

use std::collections::{BTreeSet, HashSet};
use std::io;
use std::path::Path;

use crate::vdf::{self, Vdf};

/// The file in the data folder that holds the favourites.
pub const FILE_NAME: &str = "favourites.vdf";

/// The apps marked as favourites.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Favourites {
    apps: BTreeSet<u32>,
}

impl Favourites {
    /// Reads `path`; empty if it is missing or unreadable.
    pub fn load_from(path: &Path) -> Self {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) => {
                if err.kind() != io::ErrorKind::NotFound {
                    tracing::warn!(path = %path.display(), %err, "could not read the favourite games");
                }
                return Self::default();
            }
        };
        let Ok((_, root)) = vdf::parse_text(&text) else {
            tracing::warn!(path = %path.display(), "unreadable record of the favourite games");
            return Self::default();
        };
        let apps = root.entries().iter().filter_map(|(id, _)| id.parse().ok()).collect();
        Favourites { apps }
    }

    /// Writes `path`, replacing the old file in one step.
    pub fn save_to(&self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let root = Vdf::Map(
            self.apps
                .iter()
                .map(|id| (id.to_string(), Vdf::Str("1".into())))
                .collect(),
        );
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, vdf::to_text("Favourites", &root))?;
        std::fs::rename(&tmp, path)
    }

    /// Marks or unmarks `appid`. Returns whether that changed anything.
    pub fn set(&mut self, appid: u32, favourite: bool) -> bool {
        if favourite {
            self.apps.insert(appid)
        } else {
            self.apps.remove(&appid)
        }
    }

    /// Every favourite, for the UI.
    pub fn to_set(&self) -> HashSet<u32> {
        self.apps.iter().copied().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_and_load() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("nested").join(FILE_NAME);
        assert_eq!(Favourites::load_from(&path), Favourites::default());

        let mut favourites = Favourites::default();
        assert!(favourites.set(404410, true));
        assert!(favourites.set(10, true));
        assert!(!favourites.set(10, true));
        assert!(favourites.set(404410, false));
        assert!(!favourites.set(404410, false));
        favourites.save_to(&path).unwrap();
        assert!(!path.with_extension("tmp").exists());

        let loaded = Favourites::load_from(&path);
        assert_eq!(loaded, favourites);
        assert_eq!(loaded.to_set(), HashSet::from([10]));
    }

    #[test]
    fn bad_entries_are_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(FILE_NAME);
        std::fs::write(&path, "\"Favourites\"\n{\n\t\"10\"\t\"1\"\n\t\"x\"\t\"1\"\n}\n").unwrap();
        assert_eq!(Favourites::load_from(&path).to_set(), HashSet::from([10]));

        std::fs::write(&path, "garbage {").unwrap();
        assert_eq!(Favourites::load_from(&path), Favourites::default());
    }
}
