//! Per-user folders of the OS, looked up by hand (the `dirs` crates pull in
//! a license `deny.toml` doesn't allow).

use std::path::PathBuf;

/// Where caches go: `~/.cache`, `~/Library/Caches`, `%LOCALAPPDATA%`.
pub fn cache_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        env_dir("LOCALAPPDATA")
    } else if cfg!(target_os = "macos") {
        env_dir("HOME").map(|home| home.join("Library/Caches"))
    } else {
        env_dir("XDG_CACHE_HOME").or_else(|| env_dir("HOME").map(|home| home.join(".cache")))
    }
}

/// Where app data goes: `~/.local/share`, `~/Library/Application Support`,
/// `%LOCALAPPDATA%` (games are large and belong to this machine, so not the roaming folder).
pub fn data_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        env_dir("LOCALAPPDATA")
    } else if cfg!(target_os = "macos") {
        env_dir("HOME").map(|home| home.join("Library/Application Support"))
    } else {
        env_dir("XDG_DATA_HOME").or_else(|| env_dir("HOME").map(|home| home.join(".local/share")))
    }
}

/// rusty-vapor's own data folder: `<data dir>/rusty-vapor`.
pub fn app_data_dir() -> Option<PathBuf> {
    Some(data_dir()?.join("rusty-vapor"))
}

/// The folder games are installed into: `RUSTY_VAPOR_LIBRARY` if set,
/// else `<data dir>/rusty-vapor/library`.
pub fn library_dir() -> Option<PathBuf> {
    env_dir("RUSTY_VAPOR_LIBRARY").or_else(|| Some(app_data_dir()?.join("library")))
}

fn env_dir(var: &str) -> Option<PathBuf> {
    std::env::var_os(var).map(PathBuf::from).filter(|p| p.is_absolute())
}
