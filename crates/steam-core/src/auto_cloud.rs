//! Auto-Cloud: save files Steam syncs from ordinary folders, by the rules in
//! an app info's `ufs` section, for games that never call the Cloud API.
//!
//! The cloud names these files by a root and a path under it, as in
//! `%WinAppDataRoaming%Balatro/1/meta.jkr`. [`AutoCloud::folders`] works out
//! where each root is on this machine: the real home and XDG folders for a
//! native Linux build, the Wine prefix's user folders under Proton, and the
//! user's own folders for a Windows build on Windows. A root with no folder
//! here is left out, and its files with it.
//!
//! Root overrides change only where a root is on disk. The cloud name keeps
//! the rule's own root and path, so the same file syncs between platforms.

use std::path::{Path, PathBuf};

use crate::cloud::Platform;
use crate::vdf::Vdf;

/// The Wine user every Proton prefix has.
const PROTON_USER: &str = "drive_c/users/steamuser";

#[cfg(windows)]
#[repr(C)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

#[cfg(windows)]
const DOCUMENTS: Guid = Guid {
    data1: 0xfdd39ad0,
    data2: 0x238f,
    data3: 0x46af,
    data4: [0xad, 0xb4, 0x6c, 0x85, 0x48, 0x03, 0x69, 0xc7],
};
#[cfg(windows)]
const LOCAL_APP_DATA: Guid = Guid {
    data1: 0xf1b32785,
    data2: 0x6fba,
    data3: 0x4fcf,
    data4: [0x9d, 0x55, 0x7b, 0x8e, 0x7f, 0x15, 0x70, 0x91],
};
#[cfg(windows)]
const LOCAL_APP_DATA_LOW: Guid = Guid {
    data1: 0xa520a1a4,
    data2: 0x1780,
    data3: 0x4ff6,
    data4: [0xbd, 0x18, 0x16, 0x73, 0x43, 0xc5, 0xaf, 0x16],
};
#[cfg(windows)]
const ROAMING_APP_DATA: Guid = Guid {
    data1: 0x3eb685db,
    data2: 0x65f9,
    data3: 0x4cf6,
    data4: [0xa0, 0x3a, 0xe3, 0xef, 0x65, 0x72, 0x9f, 0x3d],
};
#[cfg(windows)]
const SAVED_GAMES: Guid = Guid {
    data1: 0x4c5c32ff,
    data2: 0xbb9d,
    data3: 0x43b0,
    data4: [0xb5, 0xb4, 0x2d, 0x72, 0xe5, 0x4e, 0xaa, 0xa4],
};
#[cfg(windows)]
const PROGRAM_DATA: Guid = Guid {
    data1: 0x62ab5d82,
    data2: 0xfdc1,
    data3: 0x4dc3,
    data4: [0xa9, 0xdd, 0x07, 0x0d, 0x1d, 0x49, 0x5d, 0x97],
};

#[cfg(windows)]
#[link(name = "shell32")]
unsafe extern "system" {
    #[link_name = "SHGetKnownFolderPath"]
    fn sh_get_known_folder_path(id: *const Guid, flags: u32, token: *mut std::ffi::c_void, path: *mut *mut u16) -> i32;
}

#[cfg(windows)]
#[link(name = "ole32")]
unsafe extern "system" {
    #[link_name = "CoTaskMemFree"]
    fn co_task_mem_free(ptr: *mut std::ffi::c_void);
}

#[cfg(windows)]
fn known_folder(id: &Guid) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;

    let mut raw = std::ptr::null_mut();
    // SHGetKnownFolderPath allocates the UTF-16 string with CoTaskMemAlloc;
    // it must be freed even when the call fails. See Microsoft's API contract.
    // https://learn.microsoft.com/windows/win32/api/shlobj_core/nf-shlobj_core-shgetknownfolderpath
    // SAFETY: `id` is a live GUID, a null token means the current user, and
    // `raw` is a valid place for the returned pointer.
    let result = unsafe { sh_get_known_folder_path(id, 0, std::ptr::null_mut(), &mut raw) };
    if raw.is_null() {
        return None;
    }
    let path = if result == 0 {
        let mut len = 0;
        // SAFETY: a successful call returns a valid, NUL-terminated UTF-16
        // string, so every unit up to and including the NUL can be read.
        while unsafe { *raw.add(len) } != 0 {
            len += 1;
        }
        // SAFETY: the `len` units before the NUL were just read, and the string
        // stays allocated until it is freed below, after `wide` is last used.
        let wide = unsafe { std::slice::from_raw_parts(raw, len) };
        Some(PathBuf::from(std::ffi::OsString::from_wide(wide)))
    } else {
        None
    };
    // SAFETY: `raw` came from SHGetKnownFolderPath, is freed only here, and
    // nothing borrows it any more.
    unsafe { co_task_mem_free(raw.cast()) };
    path.filter(|path| path.is_absolute())
}

/// How a sync's temporary files in an Auto-Cloud folder start. [`list`]
/// skips them, so one left by a crash is never synced.
pub const PARTIAL_PREFIX: &str = ".rusty-vapor-partial-";

/// An app's Auto-Cloud rules, as its app info gives them. Empty for an app
/// without Auto-Cloud.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AutoCloud {
    /// The folders and file patterns to sync.
    pub rules: Vec<SaveRule>,
    /// Roots that are somewhere else on some platforms.
    pub overrides: Vec<RootOverride>,
}

/// One `ufs/savefiles` entry: files under a root to sync.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveRule {
    /// The root's name, such as `WinAppDataRoaming`, in any case.
    pub root: String,
    /// The folder under the root, with `/` or `\` between parts. May hold
    /// `{64BitSteamID}` or `{Steam3AccountID}`.
    pub path: String,
    /// The file names to sync, with `*` and `?` as wildcards.
    pub pattern: String,
    /// Whether files in folders below `path` count too.
    pub recursive: bool,
    /// The platforms the rule is for, by Steam's names (`Windows`, `Linux`,
    /// `MacOS`, `All`); empty for all of them.
    pub platforms: Vec<String>,
}

/// One `ufs/rootoverrides` entry: on the platforms it names, files of
/// `root` are kept under `use_instead` instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootOverride {
    /// The root it moves.
    pub root: String,
    /// The platform it compares with, by Steam's name.
    pub os: String,
    /// Whether it applies on `os` (`=`) or everywhere but there (`!=`).
    pub equal: bool,
    /// The root that holds the files there.
    pub use_instead: String,
    /// A folder put before each rule's path there.
    pub add_path: String,
    /// Text replaced in each rule's path there: (find, replace).
    pub transforms: Vec<(String, String)>,
}

/// Where this machine keeps what the roots name, for one game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Places {
    /// The platform the game runs as.
    pub platform: Platform,
    /// The game's install folder.
    pub install_dir: PathBuf,
    /// The user's home folder; `None` leaves the Linux roots out.
    pub home: Option<PathBuf>,
    /// `$XDG_DATA_HOME`, or `~/.local/share`.
    pub xdg_data: Option<PathBuf>,
    /// `$XDG_CONFIG_HOME`, or `~/.config`.
    pub xdg_config: Option<PathBuf>,
    /// Where the Windows roots are; `None` leaves them out.
    pub windows: Option<WindowsUser>,
    /// The account's SteamID, for the `{...}` names in rule paths.
    pub steamid: u64,
}

impl Places {
    /// The places for a game installed in `install_dir`, running as
    /// `platform`, with its Wine prefix (if any) at `prefix`. The Linux
    /// folders come from the environment. On Windows without a prefix, the
    /// Windows folders are the system's known folders for this user.
    pub fn new(platform: Platform, install_dir: PathBuf, prefix: Option<PathBuf>, steamid: u64) -> Places {
        let env_dir = |var: &str| std::env::var_os(var).map(PathBuf::from).filter(|p| p.is_absolute());
        let home = env_dir("HOME");
        let under_home = |rel: &str| home.as_ref().map(|h| h.join(rel));
        Places {
            platform,
            install_dir,
            xdg_data: env_dir("XDG_DATA_HOME").or_else(|| under_home(".local/share")),
            xdg_config: env_dir("XDG_CONFIG_HOME").or_else(|| under_home(".config")),
            home,
            windows: match prefix {
                Some(prefix) => Some(WindowsUser::in_prefix(&prefix)),
                None if cfg!(windows) => WindowsUser::native(),
                None => None,
            },
            steamid,
        }
    }

    /// The folder `root` is here, if it has one.
    fn root_dir(&self, root: &str) -> Option<PathBuf> {
        let root = root.to_ascii_lowercase();
        if root == "gameinstall" {
            return Some(self.install_dir.clone());
        }
        match self.platform {
            Platform::Windows => {
                let windows = self.windows.as_ref()?;
                match root.as_str() {
                    "winmydocuments" => windows.documents.clone(),
                    "winappdatalocal" => windows.local_app_data.clone(),
                    "winappdatalocallow" => windows.local_low_app_data.clone(),
                    "winappdataroaming" => windows.roaming_app_data.clone(),
                    "winsavedgames" => windows.saved_games.clone(),
                    "winprogramdata" => windows.program_data.clone(),
                    _ => None,
                }
            }
            Platform::Linux => match root.as_str() {
                "linuxhome" => self.home.clone(),
                "linuxxdgdatahome" => self.xdg_data.clone(),
                "linuxxdgconfighome" => self.xdg_config.clone(),
                _ => None,
            },
        }
    }

    /// Steam's name for the platform, as rules and overrides spell it.
    fn os_name(&self) -> &'static str {
        match self.platform {
            Platform::Windows => "Windows",
            Platform::Linux => "Linux",
        }
    }
}

/// The Windows folders the `Win...` roots are under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsUser {
    /// The user's Documents folder.
    pub documents: Option<PathBuf>,
    /// The user's local application data folder.
    pub local_app_data: Option<PathBuf>,
    /// The user's low-integrity local application data folder.
    pub local_low_app_data: Option<PathBuf>,
    /// The user's roaming application data folder.
    pub roaming_app_data: Option<PathBuf>,
    /// The user's Saved Games folder.
    pub saved_games: Option<PathBuf>,
    /// The machine's ProgramData folder.
    pub program_data: Option<PathBuf>,
}

impl WindowsUser {
    /// The Wine user's folders in the Proton prefix `prefix` (`.../pfx`),
    /// whether or not it exists yet.
    pub fn in_prefix(prefix: &Path) -> WindowsUser {
        let profile = prefix.join(PROTON_USER);
        WindowsUser {
            documents: Some(profile.join("Documents")),
            local_app_data: Some(profile.join("AppData/Local")),
            local_low_app_data: Some(profile.join("AppData/LocalLow")),
            roaming_app_data: Some(profile.join("AppData/Roaming")),
            saved_games: Some(profile.join("Saved Games")),
            program_data: Some(prefix.join("drive_c/ProgramData")),
        }
    }

    /// The native Windows known folders, including redirected user folders.
    /// `None` outside Windows; an unavailable folder is left out by itself.
    pub fn native() -> Option<WindowsUser> {
        #[cfg(windows)]
        {
            Some(WindowsUser {
                documents: known_folder(&DOCUMENTS),
                local_app_data: known_folder(&LOCAL_APP_DATA),
                local_low_app_data: known_folder(&LOCAL_APP_DATA_LOW),
                roaming_app_data: known_folder(&ROAMING_APP_DATA),
                saved_games: known_folder(&SAVED_GAMES),
                program_data: known_folder(&PROGRAM_DATA),
            })
        }
        #[cfg(not(windows))]
        {
            None
        }
    }
}

/// A rule worked out for this machine: which files it covers and where they are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folder {
    /// The start of the cloud names of its files: `%Root%path/`, or
    /// `%Root%` when the path is empty.
    pub cloud_prefix: String,
    /// The root, lowercase, for matching.
    root_key: String,
    /// The path's parts, lowercase, for matching.
    path_key: Vec<String>,
    /// Where its files are on disk.
    pub dir: PathBuf,
    /// File names it covers; see [`SaveRule::pattern`].
    pub pattern: String,
    /// Whether files in folders below `dir` count too.
    pub recursive: bool,
}

impl Folder {
    /// Where the file `name` is under [`Folder::dir`], as parts, if this
    /// folder covers a file of that cloud name.
    pub fn covers<'n>(&self, name: &'n str) -> Option<Vec<&'n str>> {
        let (root, rest) = split_root(name)?;
        if !root.eq_ignore_ascii_case(&self.root_key) {
            return None;
        }
        let parts = path_parts(rest)?;
        let below = parts.len().checked_sub(self.path_key.len())?;
        let same_path = parts.iter().zip(&self.path_key).all(|(a, b)| a.to_lowercase() == *b);
        if !same_path || below == 0 || (below > 1 && !self.recursive) {
            return None;
        }
        let file = parts.last()?;
        glob(&self.pattern, file).then(|| parts[self.path_key.len()..].to_vec())
    }

    /// Whether a file found at `rel` (parts under [`Folder::dir`]) is one it covers.
    pub fn wants(&self, rel: &[&str]) -> bool {
        match rel {
            [] => false,
            [.., file] => (rel.len() == 1 || self.recursive) && glob(&self.pattern, file),
        }
    }
}

/// Reads the `ufs` section of an app's info; empty when it has none.
pub fn parse(app_info: &Vdf) -> AutoCloud {
    let Some(ufs) = app_info.get("ufs") else {
        return AutoCloud::default();
    };
    let text = |node: &Vdf, key: &str| node.get(key).and_then(Vdf::as_str).unwrap_or_default().to_owned();
    let list = |node: Option<&Vdf>| -> Vec<String> {
        match node {
            Some(Vdf::Str(s)) => s
                .split(',')
                .map(|p| p.trim().to_owned())
                .filter(|p| !p.is_empty())
                .collect(),
            Some(map) => map
                .entries()
                .iter()
                .filter_map(|(_, v)| v.as_str())
                .map(str::to_owned)
                .collect(),
            None => Vec::new(),
        }
    };
    let rules = ufs
        .get("savefiles")
        .map(Vdf::entries)
        .unwrap_or_default()
        .iter()
        .filter_map(|(_, rule)| {
            Some(SaveRule {
                root: rule.get("root")?.as_str()?.to_owned(),
                path: text(rule, "path"),
                pattern: rule.get("pattern")?.as_str()?.to_owned(),
                recursive: rule.get("recursive").and_then(Vdf::as_i64).unwrap_or(0) != 0,
                platforms: list(rule.get("platforms")),
            })
        })
        .collect();
    let overrides = ufs
        .get("rootoverrides")
        .map(Vdf::entries)
        .unwrap_or_default()
        .iter()
        .filter_map(|(_, o)| {
            Some(RootOverride {
                root: o.get("root")?.as_str()?.to_owned(),
                os: o.get("os")?.as_str()?.to_owned(),
                equal: o.get("oscompare").and_then(Vdf::as_str).unwrap_or("=").trim() != "!=",
                use_instead: o.get("useinstead")?.as_str()?.to_owned(),
                add_path: text(o, "addpath"),
                transforms: o
                    .get("pathtransforms")
                    .map(Vdf::entries)
                    .unwrap_or_default()
                    .iter()
                    .filter_map(|(_, t)| Some((t.get("find")?.as_str()?.to_owned(), text(t, "replace"))))
                    .filter(|(find, _)| !find.is_empty())
                    .collect(),
            })
        })
        .collect();
    AutoCloud { rules, overrides }
}

impl AutoCloud {
    /// Whether the app has no Auto-Cloud files.
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// The rules that apply here, worked out for `places`. A rule for another
    /// platform is left out; so is one whose root has no folder here, or
    /// whose path can't be a folder, with a log line naming it.
    pub fn folders(&self, places: &Places) -> Vec<Folder> {
        let os = places.os_name();
        self.rules
            .iter()
            .filter(|rule| {
                rule.platforms.is_empty()
                    || rule
                        .platforms
                        .iter()
                        .any(|p| p.eq_ignore_ascii_case(os) || p.eq_ignore_ascii_case("all"))
            })
            .filter_map(|rule| {
                let folder = self.folder(rule, places);
                if folder.is_none() {
                    tracing::info!(root = %rule.root, path = %rule.path, "Auto-Cloud files skipped: no folder for them here");
                }
                folder
            })
            .collect()
    }

    fn folder(&self, rule: &SaveRule, places: &Places) -> Option<Folder> {
        let os = places.os_name();
        let path = expand(&rule.path, places.steamid)?;
        let parts = path_parts(&path)?;
        let root = canonical_root(&rule.root)?;
        let moved = self
            .overrides
            .iter()
            .find(|o| o.root.eq_ignore_ascii_case(&rule.root) && o.os.eq_ignore_ascii_case(os) == o.equal);
        let dir = match moved {
            Some(o) => {
                let mut local = path.clone();
                for (find, replace) in &o.transforms {
                    local = local.replacen(find.as_str(), replace, 1);
                }
                let add = expand(&o.add_path, places.steamid)?;
                let mut dir = places.root_dir(&o.use_instead)?;
                for part in path_parts(&add)?.into_iter().chain(path_parts(&local)?) {
                    dir.push(part);
                }
                dir
            }
            None => {
                let mut dir = places.root_dir(&rule.root)?;
                for part in &parts {
                    dir.push(part);
                }
                dir
            }
        };
        let joined = parts.join("/");
        Some(Folder {
            cloud_prefix: if joined.is_empty() {
                format!("%{root}%")
            } else {
                format!("%{root}%{joined}/")
            },
            root_key: root.to_ascii_lowercase(),
            path_key: parts.iter().map(|p| p.to_lowercase()).collect(),
            dir,
            pattern: rule.pattern.clone(),
            recursive: rule.recursive,
        })
    }
}

/// Whether `name` is an Auto-Cloud name: it starts with a `%Root%`.
pub fn is_auto_cloud(name: &str) -> bool {
    name.starts_with('%')
}

/// The folder in `folders` that covers the cloud name `name`, and where the
/// file is on disk: the folder's `dir` and the parts below it.
pub fn locate<'f>(folders: &'f [Folder], name: &str) -> Option<(&'f Folder, PathBuf)> {
    folders.iter().find_map(|f| {
        let parts = f.covers(name)?;
        Some((f, parts.iter().collect()))
    })
}

/// The root and the rest of `%Root%rest`.
fn split_root(name: &str) -> Option<(&str, &str)> {
    let rest = name.strip_prefix('%')?;
    let end = rest.find('%')?;
    Some((&rest[..end], &rest[end + 1..]))
}

/// The parts of a path with `/` or `\` between them, empty and `.` parts
/// dropped. `None` if a part is `..`, which could lead out of the root.
fn path_parts(path: &str) -> Option<Vec<&str>> {
    let mut parts = Vec::new();
    for part in path.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => return None,
            part => parts.push(part),
        }
    }
    Some(parts)
}

/// Steam's spelling of a root it syncs, for cloud names. `None` for one it
/// doesn't know.
fn canonical_root(root: &str) -> Option<&'static str> {
    const ROOTS: &[&str] = &[
        "GameInstall",
        "WinMyDocuments",
        "WinAppDataLocal",
        "WinAppDataLocalLow",
        "WinAppDataRoaming",
        "WinSavedGames",
        "WinProgramData",
        "SteamCloudDocuments",
        "MacHome",
        "MacAppSupport",
        "MacDocuments",
        "LinuxHome",
        "LinuxXdgDataHome",
        "LinuxXdgConfigHome",
    ];
    ROOTS.iter().copied().find(|r| r.eq_ignore_ascii_case(root))
}

/// `path` with the account's ids put in for `{64BitSteamID}` and
/// `{Steam3AccountID}`. `None` if another `{...}` name is left, which can't
/// be filled in.
fn expand(path: &str, steamid: u64) -> Option<String> {
    let mut out = path.to_owned();
    for (name, value) in [
        ("{64BitSteamID}", steamid.to_string()),
        ("{Steam3AccountID}", (steamid as u32).to_string()),
    ] {
        while let Some(at) = out.to_ascii_lowercase().find(&name.to_ascii_lowercase()) {
            out.replace_range(at..at + name.len(), &value);
        }
    }
    (!out.contains('{')).then_some(out)
}

/// Whether `name` matches `pattern`: `*` is any run of characters, `?` one,
/// letters match in either case. `*.*` matches every name, as on Windows.
pub fn glob(pattern: &str, name: &str) -> bool {
    if pattern == "*.*" {
        return true;
    }
    let p: Vec<char> = pattern.chars().flat_map(char::to_lowercase).collect();
    let n: Vec<char> = name.chars().flat_map(char::to_lowercase).collect();
    // Backtracks to the last `*` only, which is enough for `*` and `?`.
    let (mut pi, mut ni, mut star, mut mark) = (0, 0, None, 0);
    while ni < n.len() {
        if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ni;
            pi += 1;
        } else if pi < p.len() && (p[pi] == '?' || p[pi] == n[ni]) {
            pi += 1;
            ni += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ni = mark;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

/// The files under `folder` on disk that it covers, each as its cloud name
/// and path. Symlinks and names that aren't UTF-8 are skipped. A missing
/// folder has no files.
///
/// # Errors
/// When a folder can't be read.
pub fn list(folder: &Folder) -> std::io::Result<Vec<(String, PathBuf)>> {
    fn walk(
        folder: &Folder,
        dir: &Path,
        rel: &mut Vec<String>,
        out: &mut Vec<(String, PathBuf)>,
    ) -> std::io::Result<()> {
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(err),
        };
        for entry in entries {
            let entry = entry?;
            let kind = entry.file_type()?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if name.starts_with(PARTIAL_PREFIX) {
                continue;
            }
            rel.push(name);
            if kind.is_dir() && folder.recursive {
                walk(folder, &entry.path(), rel, out)?;
            } else if kind.is_file() && folder.wants(&rel.iter().map(String::as_str).collect::<Vec<_>>()) {
                out.push((format!("{}{}", folder.cloud_prefix, rel.join("/")), entry.path()));
            }
            rel.pop();
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(folder, &folder.dir, &mut Vec::new(), &mut out)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vdf;

    fn places(platform: Platform) -> Places {
        Places {
            platform,
            install_dir: "/games/x".into(),
            home: Some("/home/u".into()),
            xdg_data: Some("/home/u/.local/share".into()),
            xdg_config: Some("/home/u/.config".into()),
            windows: (platform == Platform::Windows)
                .then(|| WindowsUser::in_prefix(Path::new("/data/compatdata/10/pfx"))),
            steamid: 76561197960265728 + 5,
        }
    }

    fn info(text: &str) -> Vdf {
        vdf::parse_text(text).unwrap().1
    }

    /// Balatro's rules, as Steam sent them on 2026-12-12.
    const BALATRO: &str = r#""appinfo" { "ufs" { "quota" "2097152" "maxnumfiles" "20"
        "savefiles" { "0" { "root" "WinAppDataRoaming" "path" "Balatro" "pattern" "*.jkr" "recursive" "1" } }
        "rootoverrides" { "0" { "root" "WinAppDataRoaming" "os" "MacOS" "oscompare" "=" "useinstead" "MacAppSupport" "addpath" "" } } } }"#;

    #[test]
    fn reads_rules_and_overrides() {
        let auto = parse(&info(BALATRO));
        assert_eq!(
            auto.rules,
            vec![SaveRule {
                root: "WinAppDataRoaming".into(),
                path: "Balatro".into(),
                pattern: "*.jkr".into(),
                recursive: true,
                platforms: vec![],
            }]
        );
        assert_eq!(auto.overrides.len(), 1);
        assert_eq!(
            (auto.overrides[0].os.as_str(), auto.overrides[0].equal),
            ("MacOS", true)
        );
        assert!(parse(&info(r#""appinfo" { "common" { "name" "X" } }"#)).is_empty());
    }

    #[test]
    fn windows_roots_on_windows() {
        let places = Places {
            windows: Some(WindowsUser {
                documents: Some("D:/Moved Documents".into()),
                local_app_data: Some("C:/Users/u/AppData/Local".into()),
                local_low_app_data: Some("C:/Users/u/AppData/LocalLow".into()),
                roaming_app_data: Some("C:/Users/u/AppData/Roaming".into()),
                saved_games: Some("D:/Moved Saved Games".into()),
                program_data: Some("C:/ProgramData".into()),
            }),
            ..places(Platform::Windows)
        };
        let folders = parse(&info(BALATRO)).folders(&places);
        assert_eq!(folders[0].dir, Path::new("C:/Users/u/AppData/Roaming/Balatro"));
        assert_eq!(places.root_dir("WinMyDocuments"), Some("D:/Moved Documents".into()));
        assert_eq!(places.root_dir("WinSavedGames"), Some("D:/Moved Saved Games".into()));
        assert_eq!(places.root_dir("WinProgramData"), Some("C:/ProgramData".into()));
        // Neither a prefix nor Windows: the Windows roots are left out.
        let places = Places {
            windows: None,
            ..places
        };
        assert!(parse(&info(BALATRO)).folders(&places).is_empty());
    }

    #[test]
    fn windows_roots_are_in_the_prefix() {
        let folders = parse(&info(BALATRO)).folders(&places(Platform::Windows));
        assert_eq!(folders.len(), 1);
        let f = &folders[0];
        assert_eq!(f.cloud_prefix, "%WinAppDataRoaming%Balatro/");
        assert_eq!(
            f.dir,
            Path::new("/data/compatdata/10/pfx/drive_c/users/steamuser/AppData/Roaming/Balatro")
        );
        // The Mac override is not for here; a native build has no such folder.
        assert!(parse(&info(BALATRO)).folders(&places(Platform::Linux)).is_empty());
    }

    #[test]
    fn cloud_names_find_their_file() {
        let folders = parse(&info(BALATRO)).folders(&places(Platform::Windows));
        let (_, rel) = locate(&folders, "%WinAppDataRoaming%Balatro/1/meta.jkr").unwrap();
        assert_eq!(rel, Path::new("1/meta.jkr"));
        // Roots and folders match in any case; the file keeps the cloud's spelling.
        let (_, rel) = locate(&folders, "%winappdataroaming%BALATRO/Save.JKR").unwrap();
        assert_eq!(rel, Path::new("Save.JKR"));
        for name in [
            "%WinAppDataRoaming%Balatro/notes.txt",
            "%WinAppDataLocal%Balatro/1/meta.jkr",
            "%WinAppDataRoaming%Other/meta.jkr",
            "%WinAppDataRoaming%Balatro/../meta.jkr",
            "%WinAppDataRoaming%Balatro/",
            "%WinAppDataRoaming%Balatro",
            "Balatro/meta.jkr",
        ] {
            assert!(locate(&folders, name).is_none(), "{name}");
        }
    }

    #[test]
    fn the_install_folder_and_flat_rules() {
        // Satisfactory Modeler's rule: one file at the top of the install.
        let auto = parse(&info(
            r#""appinfo" { "ufs" { "savefiles" { "0" { "root" "gameinstall" "path" "" "pattern" "sync_save.sfmd" } } } }"#,
        ));
        let folders = auto.folders(&places(Platform::Linux));
        assert_eq!(folders[0].cloud_prefix, "%GameInstall%");
        assert_eq!(folders[0].dir, Path::new("/games/x"));
        assert!(locate(&folders, "%GameInstall%sync_save.sfmd").is_some());
        // Not recursive: the same name lower down is not covered.
        assert!(locate(&folders, "%GameInstall%sub/sync_save.sfmd").is_none());
    }

    #[test]
    fn overrides_move_a_root_but_keep_its_name() {
        let auto = parse(&info(
            r#""appinfo" { "ufs" {
                "savefiles" { "0" { "root" "WinAppDataLocalLow" "path" "Studio/Game/{Steam3AccountID}" "pattern" "*" } }
                "rootoverrides" { "0" { "root" "WinAppDataLocalLow" "os" "Linux" "oscompare" "=" "useinstead" "LinuxXdgConfigHome"
                    "addpath" "unity3d" "pathtransforms" { "0" { "find" "Studio/Game" "replace" "studio/game" } } } } } }"#,
        ));
        let folders = auto.folders(&places(Platform::Linux));
        assert_eq!(folders[0].cloud_prefix, "%WinAppDataLocalLow%Studio/Game/5/");
        assert_eq!(folders[0].dir, Path::new("/home/u/.config/unity3d/studio/game/5"));
        // Under Proton the override is not for this platform.
        let folders = auto.folders(&places(Platform::Windows));
        assert_eq!(
            folders[0].dir,
            Path::new("/data/compatdata/10/pfx/drive_c/users/steamuser/AppData/LocalLow/Studio/Game/5")
        );
    }

    #[test]
    fn rules_for_other_platforms_and_unknown_names_are_left_out() {
        let auto = parse(&info(
            r#""appinfo" { "ufs" { "savefiles" {
                "0" { "root" "GameInstall" "path" "a" "pattern" "*" "platforms" { "1" "Windows" } }
                "1" { "root" "GameInstall" "path" "b" "pattern" "*" "platforms" { "1" "All" } }
                "2" { "root" "GameInstall" "path" "{SomethingElse}" "pattern" "*" }
                "3" { "root" "GameInstall" "path" "../c" "pattern" "*" }
                "4" { "root" "MacHome" "path" "d" "pattern" "*" } } } }"#,
        ));
        let folders = auto.folders(&places(Platform::Linux));
        let prefixes: Vec<_> = folders.iter().map(|f| f.cloud_prefix.as_str()).collect();
        assert_eq!(prefixes, ["%GameInstall%b/"]);
        let prefixes: Vec<_> = auto
            .folders(&places(Platform::Windows))
            .iter()
            .map(|f| f.cloud_prefix.clone())
            .collect();
        assert_eq!(prefixes, ["%GameInstall%a/", "%GameInstall%b/"]);
    }

    #[test]
    fn steam_ids_in_paths() {
        let id = 76561197960265728 + 5;
        assert_eq!(expand("S/{64BitSteamID}/x", id).unwrap(), format!("S/{id}/x"));
        assert_eq!(expand("{steam3accountid}", id).unwrap(), "5");
        assert_eq!(expand("{Other}", id), None);
    }

    #[test]
    fn globs() {
        for (pattern, name, hit) in [
            ("*", "anything", true),
            ("*.*", "noext", true),
            ("*.jkr", "meta.jkr", true),
            ("*.jkr", "META.JKR", true),
            ("*.jkr", "meta.jkr.bak", false),
            ("save?.dat", "save1.dat", true),
            ("save?.dat", "save10.dat", false),
            ("a*b*c", "aXXbYYc", true),
            ("a*b*c", "aXXbYY", false),
            ("sync_save.sfmd", "sync_save.sfmd", true),
            ("", "x", false),
        ] {
            assert_eq!(glob(pattern, name), hit, "{pattern} {name}");
        }
    }

    #[test]
    fn lists_covered_files_only() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("pfx").join(PROTON_USER).join("AppData/Roaming/Balatro");
        std::fs::create_dir_all(root.join("1")).unwrap();
        for f in [
            "settings.jkr",
            "1/meta.jkr",
            "1/notes.txt",
            "log.txt",
            ".rusty-vapor-partial-1.jkr",
        ] {
            std::fs::write(root.join(f), f).unwrap();
        }
        let places = Places {
            windows: Some(WindowsUser::in_prefix(&tmp.path().join("pfx"))),
            ..places(Platform::Windows)
        };
        let folders = parse(&info(BALATRO)).folders(&places);
        let mut names: Vec<_> = list(&folders[0]).unwrap().into_iter().map(|(n, _)| n).collect();
        names.sort();
        assert_eq!(
            names,
            [
                "%WinAppDataRoaming%Balatro/1/meta.jkr",
                "%WinAppDataRoaming%Balatro/settings.jkr"
            ]
        );
        // No prefix yet: nothing, and no error.
        let none = Folder {
            dir: tmp.path().join("missing"),
            ..folders[0].clone()
        };
        assert!(list(&none).unwrap().is_empty());
    }
}
