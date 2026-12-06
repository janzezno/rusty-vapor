//! When each game was last started from rusty-vapor, kept on disk.
//!
//! Steam's app info has no playtime, so the library's "Recently played" row
//! and a game's "Last played" come from here. Only starts from this machine
//! are known. The file is `played.vdf` in rusty-vapor's data folder, shared by
//! every account on this machine (like the Proton choices): the library only
//! shows games the account owns, so another account's games don't show.

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::vdf::{self, Vdf};

pub const FILE_NAME: &str = "played.vdf";

/// The last start of each game, as Unix seconds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LastPlayed {
    by_app: BTreeMap<u32, u64>,
}

impl LastPlayed {
    /// Reads `path`; empty if it is missing or unreadable.
    pub fn load_from(path: &Path) -> Self {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) => {
                if err.kind() != io::ErrorKind::NotFound {
                    tracing::warn!(path = %path.display(), %err, "could not read when games were last played");
                }
                return Self::default();
            }
        };
        let Ok((_, root)) = vdf::parse_text(&text) else {
            tracing::warn!(path = %path.display(), "unreadable record of when games were last played");
            return Self::default();
        };
        let by_app = root
            .entries()
            .iter()
            .filter_map(|(id, when)| Some((id.parse().ok()?, u64::try_from(when.as_i64()?).ok()?)))
            .collect();
        LastPlayed { by_app }
    }

    /// Writes `path`, replacing the old file in one step.
    pub fn save_to(&self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let root = Vdf::Map(
            self.by_app
                .iter()
                .map(|(id, when)| (id.to_string(), Vdf::Str(when.to_string())))
                .collect(),
        );
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, vdf::to_text("LastPlayed", &root))?;
        std::fs::rename(&tmp, path)
    }

    /// Notes that `appid` was started at `when` (Unix seconds).
    pub fn record(&mut self, appid: u32, when: u64) {
        self.by_app.insert(appid, when);
    }

    pub fn get(&self, appid: u32) -> Option<u64> {
        self.by_app.get(&appid).copied()
    }

    /// Every game started so far, for the UI.
    pub fn to_map(&self) -> HashMap<u32, u64> {
        self.by_app.iter().map(|(&appid, &when)| (appid, when)).collect()
    }
}

/// The current time as Unix seconds.
pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_and_load() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("nested").join(FILE_NAME);
        assert_eq!(LastPlayed::load_from(&path), LastPlayed::default());

        let mut played = LastPlayed::default();
        played.record(404410, 1_765_000_000);
        played.record(10, 1_700_000_000);
        played.record(10, 1_765_000_500);
        played.save_to(&path).unwrap();
        assert!(!path.with_extension("tmp").exists());

        let loaded = LastPlayed::load_from(&path);
        assert_eq!(loaded, played);
        assert_eq!(loaded.get(10), Some(1_765_000_500));
        assert_eq!(loaded.get(20), None);
        assert_eq!(loaded.to_map().len(), 2);
    }

    #[test]
    fn bad_entries_are_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(FILE_NAME);
        std::fs::write(
            &path,
            "\"LastPlayed\"\n{\n\t\"10\"\t\"1765000000\"\n\t\"x\"\t\"1\"\n\t\"20\"\t\"-5\"\n\t\"30\"\t\"soon\"\n}\n",
        )
        .unwrap();
        assert_eq!(
            LastPlayed::load_from(&path).to_map(),
            HashMap::from([(10, 1_765_000_000)])
        );

        std::fs::write(&path, "garbage {").unwrap();
        assert_eq!(LastPlayed::load_from(&path), LastPlayed::default());
    }
}
