//! A private `~/.steam` for games, so that they load our `steamclient` shim.
//!
//! The Steamworks API in a game looks for a running client through two files
//! under `$HOME/.steam`: `steam.pid` (a process that must exist) and
//! `sdk64/steamclient.so` (which it loads). Proton's bridge loads the same
//! `sdk64/steamclient.so`. That folder belongs to the official client, so we
//! never write there. Instead we build our own folder, `<data dir>/client`,
//! and [`runner::spawn`](crate::runner::spawn) mounts it over `~/.steam` in
//! a mount namespace that only the game sees:
//!
//! ```text
//! steam.pid                  rusty-vapor's pid
//! sdk64/steamclient.so    -> the shim
//! linux64/steamclient.so  -> the shim
//! sdk32                   -> the official client's sdk32, if installed (no 32-bit shim yet)
//! root -> .   steam -> .
//! ```

use std::io;
use std::path::{Path, PathBuf};

/// Overrides where the shim is looked for.
pub const SHIM_ENV: &str = "RUSTY_VAPOR_STEAMCLIENT";
/// The shim's file name as cargo builds it.
pub const SHIM_FILE: &str = "libsteamclient.so";

/// Our `~/.steam`, ready to mount.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SteamHome {
    /// The folder built by [`SteamHome::prepare`].
    pub dir: PathBuf,
    /// The folder it is mounted over, normally `$HOME/.steam`.
    pub target: PathBuf,
}

/// The shim to give games: [`SHIM_ENV`] if set, else [`SHIM_FILE`] next to
/// the running program (where `cargo build` puts both). `None` where there
/// is no shim (only Linux on x86-64 has one) or it wasn't built.
pub fn find_shim() -> Option<PathBuf> {
    if !cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        return None;
    }
    let path = match std::env::var_os(SHIM_ENV) {
        Some(path) => PathBuf::from(path),
        None => std::env::current_exe().ok()?.parent()?.join(SHIM_FILE),
    };
    path.is_file().then(|| path.canonicalize().unwrap_or(path))
}

impl SteamHome {
    /// Builds `<data>/client` around `shim`, to be mounted over `$HOME/.steam`.
    /// Blocks.
    pub fn prepare(data: &Path, shim: &Path) -> io::Result<SteamHome> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|h| h.is_absolute())
            .ok_or_else(|| io::Error::other("HOME is not set"))?;
        Self::prepare_in(&data.join("client"), &home.join(".steam"), shim)
    }

    /// [`SteamHome::prepare`] with the folders given. Creates `target` (empty)
    /// if it doesn't exist, as a mount needs somewhere to go.
    pub fn prepare_in(dir: &Path, target: &Path, shim: &Path) -> io::Result<SteamHome> {
        std::fs::create_dir_all(dir)?;
        std::fs::write(dir.join("steam.pid"), std::process::id().to_string())?;
        for sub in ["sdk64", "linux64"] {
            std::fs::create_dir_all(dir.join(sub))?;
            replace_link(shim, &dir.join(sub).join("steamclient.so"))?;
        }
        for name in ["root", "steam"] {
            replace_link(Path::new("."), &dir.join(name))?;
        }
        // 32-bit games keep the official client's library (and so keep needing
        // it running), as before. Resolved now: inside the mount, `target`
        // shows our folder.
        match target.join("sdk32").canonicalize() {
            Ok(sdk32) if !sdk32.starts_with(dir) => replace_link(&sdk32, &dir.join("sdk32"))?,
            _ => remove_link(&dir.join("sdk32"))?,
        }
        if !target.exists() {
            std::fs::create_dir_all(target)?;
        }
        Ok(SteamHome {
            dir: dir.to_path_buf(),
            target: target.to_path_buf(),
        })
    }
}

#[cfg(unix)]
fn replace_link(to: &Path, link: &Path) -> io::Result<()> {
    remove_link(link)?;
    std::os::unix::fs::symlink(to, link)
}

#[cfg(not(unix))]
fn replace_link(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::Error::other("only on Unix"))
}

fn remove_link(link: &Path) -> io::Result<()> {
    match std::fs::remove_file(link) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn builds_the_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let shim = tmp.path().join("libsteamclient.so");
        std::fs::write(&shim, b"").unwrap();
        let official = tmp.path().join("official");
        std::fs::create_dir_all(official.join("linux32")).unwrap();
        let target = tmp.path().join("dot-steam");
        std::fs::create_dir_all(&target).unwrap();
        std::os::unix::fs::symlink(official.join("linux32"), target.join("sdk32")).unwrap();
        let dir = tmp.path().join("data/client");

        // Twice: preparing again replaces what's there.
        SteamHome::prepare_in(&dir, &target, &shim).unwrap();
        let home = SteamHome::prepare_in(&dir, &target, &shim).unwrap();
        assert_eq!(home.dir, dir);
        assert_eq!(
            std::fs::read_to_string(dir.join("steam.pid")).unwrap(),
            std::process::id().to_string()
        );
        for sub in ["sdk64", "linux64", "root/sdk64", "steam/linux64"] {
            assert_eq!(std::fs::read_link(dir.join(sub).join("steamclient.so")).unwrap(), shim);
        }
        assert_eq!(
            dir.join("sdk32").canonicalize().unwrap(),
            official.join("linux32").canonicalize().unwrap()
        );
        // The real folder is left alone.
        let names: Vec<_> = std::fs::read_dir(&target)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["sdk32"]);
    }

    #[test]
    fn creates_a_missing_target() {
        let tmp = tempfile::tempdir().unwrap();
        let shim = tmp.path().join("shim.so");
        std::fs::write(&shim, b"").unwrap();
        let target = tmp.path().join("dot-steam");
        SteamHome::prepare_in(&tmp.path().join("client"), &target, &shim).unwrap();
        assert!(target.is_dir());
        assert!(!tmp.path().join("client/sdk32").exists());
    }
}
