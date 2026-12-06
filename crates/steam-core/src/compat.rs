//! Proton builds that are already on this machine, for running Windows games on Linux.
//!
//! rusty-vapor doesn't install Proton itself. It finds what the official
//! client installed (Valve's Proton apps in its library folders, and tools
//! like GE-Proton in `compatibilitytools.d`), plus anything put in
//! `<data dir>/rusty-vapor/compat`. It only reads those folders.
//!
//! Each tool has a `toolmanifest.vdf` with the command to run it. Newer
//! Proton builds also name a Steam Linux Runtime (`require_tool_appid`), a
//! container the command must run inside. That runtime is found the same way
//! and its command goes in front.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

use crate::installs::LibraryFolder;
use crate::vdf::{self, Vdf};

/// A Proton build that can run Windows games.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompatTool {
    /// The name to show, as the official client shows it; also the saved choice.
    pub name: String,
    pub dir: PathBuf,
    /// Build time from the tool's `version` file (Unix seconds); 0 if unknown.
    pub build_time: u64,
    command: Vec<String>,
    /// The runtime the tool runs inside, if it needs one.
    runtime: Option<Requirement>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Requirement {
    Found(Box<Tool>),
    Missing(u32),
}

/// A runtime (or any tool) found by app id.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Tool {
    dir: PathBuf,
    command: Vec<String>,
    runtime: Option<Requirement>,
}

impl CompatTool {
    /// The app id of a runtime this tool needs but that isn't installed.
    pub fn missing_runtime(&self) -> Option<u32> {
        let mut req = self.runtime.as_ref();
        while let Some(r) = req {
            match r {
                Requirement::Missing(appid) => return Some(*appid),
                Requirement::Found(tool) => req = tool.runtime.as_ref(),
            }
        }
        None
    }

    /// The command that runs a Windows program with this tool, `verb` being
    /// e.g. `waitforexitandrun`. The program and its arguments go after it.
    ///
    /// Fails with the app id of a missing runtime.
    pub fn command(&self, verb: &str) -> Result<Vec<OsString>, u32> {
        let mut out = Vec::new();
        let mut layers = Vec::new();
        let mut req = self.runtime.as_ref();
        while let Some(r) = req {
            match r {
                Requirement::Missing(appid) => return Err(*appid),
                Requirement::Found(tool) => {
                    layers.push(tool);
                    req = tool.runtime.as_ref();
                }
            }
        }
        // The outermost runtime comes first.
        for tool in layers.iter().rev() {
            out.extend(expand(&tool.dir, &tool.command, verb));
        }
        out.extend(expand(&self.dir, &self.command, verb));
        Ok(out)
    }

    /// This tool's folder and the folders of the runtimes it runs inside.
    pub fn dirs(&self) -> Vec<&Path> {
        let mut out = vec![self.dir.as_path()];
        let mut req = self.runtime.as_ref();
        while let Some(Requirement::Found(tool)) = req {
            out.push(&tool.dir);
            req = tool.runtime.as_ref();
        }
        out
    }

    /// Whether this is a test build (Experimental, Hotfix) rather than a release.
    fn is_testing(&self) -> bool {
        let name = self.name.to_ascii_lowercase();
        name.contains("experimental") || name.contains("hotfix")
    }
}

/// A manifest `commandline` like `/proton %verb%`: the first word is a path in
/// the tool's folder.
fn expand(dir: &Path, command: &[String], verb: &str) -> Vec<OsString> {
    command
        .iter()
        .enumerate()
        .map(|(i, word)| {
            let word = word.replace("%verb%", verb);
            if i == 0 {
                dir.join(word.trim_start_matches('/')).into_os_string()
            } else {
                word.into()
            }
        })
        .collect()
}

/// The Proton builds on this machine, the [default](default_tool) first. Empty
/// on other OSes than Linux. Reads the disk: from async code, run it in `spawn_blocking`.
pub fn detect() -> Vec<CompatTool> {
    if !cfg!(target_os = "linux") {
        return Vec::new();
    }
    let own = crate::dirs::app_data_dir().map(|d| d.join("compat"));
    let own_library = crate::dirs::library_dir();
    detect_in(&official_client_roots(), own.as_slice(), own_library.as_slice())
}

/// Where the official client may live on Linux (several of these are
/// symlinks to the same folder).
fn official_client_roots() -> Vec<PathBuf> {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return Vec::new();
    };
    let mut roots = vec![home.join(".steam/root"), home.join(".steam/steam")];
    roots.extend(crate::dirs::data_dir().map(|d| d.join("Steam")));
    roots.push(home.join(".local/share/Steam"));
    roots.push(home.join(".var/app/com.valvesoftware.Steam/data/Steam"));
    roots
}

/// The official client's folder, which Proton reads a few files from
/// (`STEAM_COMPAT_CLIENT_INSTALL_PATH`). `None` if it isn't installed.
pub fn official_client_root() -> Option<PathBuf> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    official_client_roots()
        .into_iter()
        .find(|r| r.join("steamapps").is_dir())
        .and_then(|r| r.canonicalize().ok())
}

/// Detection over the given folders: `steam_roots` are official client
/// installs, `tool_dirs` hold tools like `compatibilitytools.d`, and
/// `libraries` are more library folders (rusty-vapor's own).
pub(crate) fn detect_in(steam_roots: &[PathBuf], tool_dirs: &[PathBuf], libraries: &[PathBuf]) -> Vec<CompatTool> {
    let roots = unique_dirs(steam_roots.iter().cloned());
    let by_appid = tool_apps(&roots, libraries);

    let mut found: Vec<(String, PathBuf, Manifest)> = by_appid
        .values()
        .filter(|(_, dir, _)| is_proton(dir))
        .cloned()
        .collect();
    let tool_dirs = unique_dirs(
        roots
            .iter()
            .map(|r| r.join("compatibilitytools.d"))
            .chain(tool_dirs.iter().cloned()),
    );
    for parent in &tool_dirs {
        let Ok(entries) = std::fs::read_dir(parent) else {
            continue;
        };
        for dir in entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()) {
            if let (Some(manifest), true) = (read_manifest(&dir), is_proton(&dir)) {
                let name = display_name(&dir).unwrap_or_else(|| file_name(&dir));
                found.push((name, dir, manifest));
            }
        }
    }

    let mut seen = HashSet::new();
    let mut tools: Vec<CompatTool> = found
        .into_iter()
        .filter(|(_, dir, _)| seen.insert(dir.canonicalize().unwrap_or_else(|_| dir.clone())))
        .map(|(name, dir, manifest)| CompatTool {
            build_time: build_time(&dir),
            runtime: requirement(manifest.requires, &by_appid, 0),
            command: manifest.command,
            name,
            dir,
        })
        .collect();
    tools.sort_by_cached_key(|t| t.name.to_lowercase());
    if let Some(i) = default_index(&tools) {
        let default = tools.remove(i);
        tools.insert(0, default);
    }
    tools
}

/// Every app in the library folders that is a tool (has a `toolmanifest.vdf`),
/// by app id: its name, folder and manifest.
fn tool_apps(roots: &[PathBuf], libraries: &[PathBuf]) -> HashMap<u32, (String, PathBuf, Manifest)> {
    let library_dirs = unique_dirs(
        roots
            .iter()
            .flat_map(|root| library_folders(root))
            .chain(libraries.iter().cloned()),
    );
    let mut by_appid = HashMap::new();
    for lib in &library_dirs {
        let folder = LibraryFolder::new(lib);
        for (appid, app) in folder.scan() {
            let Ok(dir) = folder.install_path(&app.installdir) else {
                continue;
            };
            if let Some(manifest) = read_manifest(&dir) {
                by_appid.entry(appid).or_insert((app.name, dir, manifest));
            }
        }
    }
    by_appid
}

/// The Steam Linux Runtime named `name` in a game's `config/app_mappings`
/// (e.g. `SteamLinuxRuntime_sniper`, which is also its install folder's name),
/// for running a native Linux game inside it. `None` if it isn't installed,
/// and on other OSes than Linux. Reads the disk.
pub fn find_runtime(name: &str) -> Option<CompatTool> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    find_runtime_in(&official_client_roots(), crate::dirs::library_dir().as_slice(), name)
}

pub(crate) fn find_runtime_in(steam_roots: &[PathBuf], libraries: &[PathBuf], name: &str) -> Option<CompatTool> {
    let roots = unique_dirs(steam_roots.iter().cloned());
    let by_appid = tool_apps(&roots, libraries);
    let (_, (title, dir, manifest)) = by_appid
        .iter()
        .filter(|(_, (_, dir, _))| !is_proton(dir) && file_name(dir).eq_ignore_ascii_case(name))
        .min_by_key(|(appid, _)| **appid)?;
    Some(CompatTool {
        name: title.clone(),
        dir: dir.clone(),
        build_time: build_time(dir),
        command: manifest.command.clone(),
        runtime: requirement(manifest.requires, &by_appid, 0),
    })
}

/// The tool a game gets when the user hasn't picked one: the newest release
/// whose runtime is installed, else the newest of any kind.
pub fn default_tool(tools: &[CompatTool]) -> Option<&CompatTool> {
    default_index(tools).map(|i| &tools[i])
}

fn default_index(tools: &[CompatTool]) -> Option<usize> {
    tools
        .iter()
        .enumerate()
        .max_by_key(|(_, t)| (t.missing_runtime().is_none(), !t.is_testing(), t.build_time))
        .map(|(i, _)| i)
}

fn requirement(
    requires: Option<u32>,
    by_appid: &HashMap<u32, (String, PathBuf, Manifest)>,
    depth: u8,
) -> Option<Requirement> {
    let appid = requires?;
    // Runtimes don't nest deeply; stop on a loop in broken manifests.
    if depth > 4 {
        return Some(Requirement::Missing(appid));
    }
    Some(match by_appid.get(&appid) {
        Some((_, dir, manifest)) => Requirement::Found(Box::new(Tool {
            dir: dir.clone(),
            command: manifest.command.clone(),
            runtime: requirement(manifest.requires, by_appid, depth + 1),
        })),
        None => Requirement::Missing(appid),
    })
}

#[derive(Debug, Clone)]
struct Manifest {
    command: Vec<String>,
    requires: Option<u32>,
}

fn read_manifest(dir: &Path) -> Option<Manifest> {
    let text = std::fs::read_to_string(dir.join("toolmanifest.vdf")).ok()?;
    let (_, root) = vdf::parse_text(&text).ok()?;
    let command: Vec<String> = root
        .get("commandline")?
        .as_str()?
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    if command.is_empty() {
        return None;
    }
    let requires = root
        .get("require_tool_appid")
        .and_then(Vdf::as_i64)
        .and_then(|id| u32::try_from(id).ok())
        .filter(|&id| id != 0);
    Some(Manifest { command, requires })
}

fn is_proton(dir: &Path) -> bool {
    dir.join("proton").is_file()
}

/// `display_name` from a tool's `compatibilitytool.vdf`.
fn display_name(dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(dir.join("compatibilitytool.vdf")).ok()?;
    let (_, root) = vdf::parse_text(&text).ok()?;
    let (_, tool) = root.get("compat_tools")?.entries().first()?;
    Some(tool.get("display_name")?.as_str()?.to_owned()).filter(|n| !n.trim().is_empty())
}

/// The first field of the `version` file, e.g. `1785139158 proton-10.0-4b`.
fn build_time(dir: &Path) -> u64 {
    std::fs::read_to_string(dir.join("version"))
        .ok()
        .and_then(|v| v.split_whitespace().next()?.parse().ok())
        .unwrap_or(0)
}

/// The library folders listed in an official client's `libraryfolders.vdf`,
/// which include the client's own folder.
fn library_folders(root: &Path) -> Vec<PathBuf> {
    let mut out = vec![root.to_path_buf()];
    let Ok(text) = std::fs::read_to_string(root.join("steamapps/libraryfolders.vdf")) else {
        return out;
    };
    let Ok((_, list)) = vdf::parse_text(&text) else {
        return out;
    };
    out.extend(
        list.entries()
            .iter()
            .filter_map(|(_, folder)| folder.get("path")?.as_str())
            .map(PathBuf::from)
            .filter(|p| p.is_absolute()),
    );
    out
}

fn unique_dirs(dirs: impl Iterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    dirs.filter_map(|d| d.canonicalize().ok())
        .filter(|d| d.is_dir() && seen.insert(d.clone()))
        .collect()
}

fn file_name(dir: &Path) -> String {
    dir.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Which tool the user picked for each game, kept in `<data dir>/rusty-vapor/compat.vdf`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CompatChoices {
    by_app: BTreeMap<u32, String>,
}

impl CompatChoices {
    /// The saved choices; none if the file is missing or unreadable.
    pub fn load() -> Self {
        crate::dirs::app_data_dir()
            .map(|d| Self::load_from(&d.join("compat.vdf")))
            .unwrap_or_default()
    }

    pub fn save(&self) -> io::Result<()> {
        let dir = crate::dirs::app_data_dir().ok_or_else(|| io::Error::other("no data directory"))?;
        self.save_to(&dir.join("compat.vdf"))
    }

    fn load_from(path: &Path) -> Self {
        let Ok(text) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        let Ok((_, root)) = vdf::parse_text(&text) else {
            tracing::warn!(path = %path.display(), "unreadable compat tool choices");
            return Self::default();
        };
        let by_app = root
            .entries()
            .iter()
            .filter_map(|(id, name)| Some((id.parse().ok()?, name.as_str()?.to_owned())))
            .collect();
        CompatChoices { by_app }
    }

    fn save_to(&self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let root = Vdf::Map(
            self.by_app
                .iter()
                .map(|(id, name)| (id.to_string(), Vdf::Str(name.clone())))
                .collect(),
        );
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, vdf::to_text("CompatToolMapping", &root))?;
        std::fs::rename(&tmp, path)
    }

    /// Every game with a picked tool, and the tool's name.
    pub fn iter(&self) -> impl Iterator<Item = (u32, &str)> {
        self.by_app.iter().map(|(&appid, name)| (appid, name.as_str()))
    }

    /// The tool picked for `appid`, by name.
    pub fn get(&self, appid: u32) -> Option<&str> {
        self.by_app.get(&appid).map(String::as_str)
    }

    /// Picks `tool` for `appid`; `None` goes back to the default.
    pub fn set(&mut self, appid: u32, tool: Option<String>) {
        match tool {
            Some(name) => self.by_app.insert(appid, name),
            None => self.by_app.remove(&appid),
        };
    }

    /// The tool `appid` runs with: the one picked if it is still there,
    /// else the default.
    pub fn tool_for<'a>(&self, tools: &'a [CompatTool], appid: u32) -> Option<&'a CompatTool> {
        self.get(appid)
            .and_then(|name| tools.iter().find(|t| t.name == name))
            .or_else(|| default_tool(tools))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROTON_MANIFEST: &str = r#""manifest" { "commandline" "/proton %verb%" "require_tool_appid" "RUNTIME" }"#;
    const RUNTIME_MANIFEST: &str = r#""manifest" { "commandline" "/_v2-entry-point --verb=%verb% --" }"#;

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// An app installed in an official-client-style library folder.
    fn app(lib: &Path, appid: u32, name: &str, manifest: &str, proton: bool, version: &str) -> PathBuf {
        write(
            &lib.join(format!("steamapps/appmanifest_{appid}.acf")),
            &format!(r#""AppState" {{ "appid" "{appid}" "name" "{name}" "installdir" "{name}" }}"#),
        );
        let dir = lib.join("steamapps/common").join(name);
        write(&dir.join("toolmanifest.vdf"), manifest);
        if proton {
            write(&dir.join("proton"), "#!/usr/bin/env python3\n");
        }
        if !version.is_empty() {
            write(&dir.join("version"), version);
        }
        dir
    }

    fn proton(runtime: u32) -> String {
        PROTON_MANIFEST.replace("RUNTIME", &runtime.to_string())
    }

    /// A fake official client with a second library folder and two tools
    /// in compatibilitytools.d.
    fn machine(root: &Path) -> (PathBuf, PathBuf) {
        let steam = root.join("Steam");
        let other = root.join("games");
        write(
            &steam.join("steamapps/libraryfolders.vdf"),
            &format!(
                r#""libraryfolders" {{ "0" {{ "path" "{}" }} "1" {{ "path" "{}" }} }}"#,
                vdf_path(&steam),
                vdf_path(&other)
            ),
        );
        app(&steam, 1628350, "SteamLinuxRuntime_sniper", RUNTIME_MANIFEST, false, "");
        app(
            &steam,
            3658110,
            "Proton 10.0",
            &proton(1628350),
            true,
            "1785139158 proton-10.0-4b",
        );
        app(
            &other,
            1493710,
            "Proton - Experimental",
            &proton(1628350),
            true,
            "1796320464 experimental",
        );
        app(
            &steam,
            2348590,
            "Proton 8.0",
            &proton(1628350),
            true,
            "1731350438 proton-8.0-5d",
        );
        let ge = steam.join("compatibilitytools.d/GE-Proton11-1");
        write(&ge.join("toolmanifest.vdf"), &proton(4183110)); // SLR 4, not installed
        write(&ge.join("proton"), "");
        write(&ge.join("version"), "1799999999 GE-Proton11-1");
        write(
            &ge.join("compatibilitytool.vdf"),
            r#""compatibilitytools" { "compat_tools" { "GE-Proton11-1" { "install_path" "." "display_name" "GE-Proton 11-1" } } }"#,
        );
        let plain = steam.join("compatibilitytools.d/my-proton");
        write(
            &plain.join("toolmanifest.vdf"),
            r#""manifest" { "commandline" "/proton %verb%" }"#,
        );
        write(&plain.join("proton"), "");
        // Not a tool: no manifest.
        std::fs::create_dir_all(steam.join("compatibilitytools.d/junk")).unwrap();
        (steam, other)
    }

    /// A path as a VDF string: backslashes (Windows) are escaped.
    fn vdf_path(path: &Path) -> String {
        path.display().to_string().replace('\\', "\\\\")
    }

    fn names(tools: &[CompatTool]) -> Vec<&str> {
        tools.iter().map(|t| t.name.as_str()).collect()
    }

    #[test]
    fn finds_tools_and_runtimes() {
        let tmp = tempfile::tempdir().unwrap();
        let (steam, _) = machine(tmp.path());
        let tools = detect_in(std::slice::from_ref(&steam), &[], &[]);
        // GE is newest but its runtime is missing; Experimental is a test build.
        assert_eq!(
            names(&tools),
            [
                "Proton 10.0",
                "GE-Proton 11-1",
                "my-proton",
                "Proton - Experimental",
                "Proton 8.0"
            ]
        );

        let proton10 = &tools[0];
        let sniper = steam
            .canonicalize()
            .unwrap()
            .join("steamapps/common/SteamLinuxRuntime_sniper");
        let command = proton10.command("waitforexitandrun").unwrap();
        assert_eq!(
            command,
            [
                sniper.join("_v2-entry-point").into_os_string(),
                "--verb=waitforexitandrun".into(),
                "--".into(),
                proton10.dir.join("proton").into_os_string(),
                "waitforexitandrun".into(),
            ]
        );
        assert_eq!(proton10.dirs(), [proton10.dir.as_path(), sniper.as_path()]);
        assert_eq!(proton10.missing_runtime(), None);

        let ge = &tools[1];
        assert_eq!(ge.missing_runtime(), Some(4183110));
        assert_eq!(ge.command("run"), Err(4183110));

        let plain = tools.iter().find(|t| t.name == "my-proton").unwrap();
        assert_eq!(
            plain.command("run").unwrap(),
            [plain.dir.join("proton").into_os_string(), "run".into()]
        );
    }

    #[test]
    fn same_folder_through_symlink_counted_once() {
        let tmp = tempfile::tempdir().unwrap();
        let (steam, _) = machine(tmp.path());
        let link = tmp.path().join("dot-steam-root");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&steam, &link).unwrap();
        #[cfg(not(unix))]
        let link = steam.clone();
        let tools = detect_in(&[link, steam.clone()], &[steam.join("compatibilitytools.d")], &[steam]);
        assert_eq!(tools.len(), 5);
    }

    #[test]
    fn finds_runtime_by_folder_name() {
        let tmp = tempfile::tempdir().unwrap();
        let (steam, _) = machine(tmp.path());
        let sniper = find_runtime_in(std::slice::from_ref(&steam), &[], "steamlinuxruntime_sniper").unwrap();
        assert_eq!(sniper.name, "SteamLinuxRuntime_sniper");
        let command = sniper.command("waitforexitandrun").unwrap();
        assert_eq!(
            command,
            [
                sniper.dir.join("_v2-entry-point").into_os_string(),
                "--verb=waitforexitandrun".into(),
                "--".into()
            ]
        );
        // Proton is a tool too, but not a runtime; unknown names find nothing.
        assert_eq!(find_runtime_in(std::slice::from_ref(&steam), &[], "Proton 10.0"), None);
        assert_eq!(find_runtime_in(&[steam], &[], "SteamLinuxRuntime_soldier"), None);
    }

    #[test]
    fn nothing_installed() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(detect_in(&[tmp.path().join("missing")], &[], &[]).is_empty());
        assert_eq!(default_tool(&[]), None);
    }

    #[test]
    fn choices_round_trip_and_fallback() {
        let tmp = tempfile::tempdir().unwrap();
        let (steam, _) = machine(tmp.path());
        let tools = detect_in(&[steam], &[], &[]);

        let path = tmp.path().join("data/compat.vdf");
        let mut choices = CompatChoices::load_from(&path);
        assert_eq!(choices, CompatChoices::default());
        choices.set(10, Some("Proton 8.0".into()));
        choices.set(20, Some("Removed Proton".into()));
        choices.save_to(&path).unwrap();

        let loaded = CompatChoices::load_from(&path);
        assert_eq!(loaded, choices);
        assert_eq!(loaded.tool_for(&tools, 10).unwrap().name, "Proton 8.0");
        // A picked tool that is gone falls back to the default.
        assert_eq!(loaded.tool_for(&tools, 20).unwrap().name, "Proton 10.0");
        assert_eq!(loaded.tool_for(&tools, 30).unwrap().name, "Proton 10.0");

        choices.set(10, None);
        assert_eq!(choices.get(10), None);
    }
}
