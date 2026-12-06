//! How to start an app, read from the `config/launch` section of its app info.
//!
//! Each entry names an executable relative to the install folder, with
//! arguments, a working folder and the platforms it is for. [`parse`] keeps
//! every entry that applies to the public branch. [`for_platform`] then picks
//! those for the build that is installed.

use std::path::PathBuf;

use crate::depots::{Platform, has_os};
use crate::vdf::Vdf;

/// One way to start an app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchOption {
    /// Relative to the install folder, as Steam wrote it (may use `\`).
    pub executable: String,
    pub arguments: String,
    /// Relative to the install folder; empty for the install folder itself.
    pub workingdir: String,
    /// Shown when there is more than one option; may be empty.
    pub description: String,
    /// Lowercase `type`: `default`, `option1`, `vr`, `server`, … or empty.
    pub kind: String,
    /// Lowercase comma-separated platforms; empty for all of them.
    pub oslist: String,
    /// `osarch`: 32 or 64, or 0 when not given.
    pub arch: u8,
}

impl LaunchOption {
    /// Whether this is the app's main way to start.
    pub fn is_default(&self) -> bool {
        matches!(self.kind.as_str(), "" | "default" | "none")
    }

    /// The executable as a relative path for this OS.
    pub fn executable_path(&self) -> PathBuf {
        relative_path(&self.executable)
    }

    /// The working folder as a relative path for this OS; empty for the install folder.
    pub fn workingdir_path(&self) -> PathBuf {
        relative_path(&self.workingdir)
    }

    /// The name to show for this option.
    pub fn label(&self) -> &str {
        if !self.description.is_empty() {
            &self.description
        } else {
            &self.executable
        }
    }
}

/// Every launch entry of `app` (the root of its app info) for the public branch,
/// in the order Steam lists them.
pub fn parse(app: &Vdf) -> Vec<LaunchOption> {
    let Some(launch) = app.path(&["config", "launch"]) else {
        return Vec::new();
    };
    let mut entries: Vec<(i64, LaunchOption)> = launch
        .entries()
        .iter()
        .filter_map(|(key, entry)| Some((key.parse().unwrap_or(i64::MAX), option(entry)?)))
        .collect();
    entries.sort_by_key(|(n, _)| *n);
    entries.into_iter().map(|(_, o)| o).collect()
}

/// The Steam Linux Runtime a native Linux build runs inside, from
/// `config/app_mappings` (e.g. `SteamLinuxRuntime_sniper`). `None` if the
/// game runs directly on the system.
pub fn linux_runtime(app: &Vdf) -> Option<String> {
    app.path(&["config", "app_mappings"])?
        .entries()
        .iter()
        .map(|(_, mapping)| mapping)
        .filter(|m| {
            m.get("platform")
                .and_then(Vdf::as_str)
                .is_some_and(|p| p.eq_ignore_ascii_case("linux"))
        })
        .find_map(|m| Some(m.get("tool")?.as_str()?.trim().to_owned()))
        .filter(|tool| !tool.is_empty())
}

/// The options that start the `platform` build of an app, the default ones first.
///
/// On Linux and macOS, `platform` is [`Platform::Windows`] when the Windows
/// build was installed.
pub fn for_platform(options: &[LaunchOption], platform: Platform) -> Vec<&LaunchOption> {
    let mut found: Vec<&LaunchOption> = options
        .iter()
        .filter(|o| o.oslist.is_empty() || has_os(&o.oslist, platform))
        .filter(|o| !o.executable.trim().is_empty())
        .filter(|o| fits_platform(&o.executable, platform))
        .collect();
    // Where Steam lists a 64-bit and a 32-bit option, it starts the 64-bit one.
    if found.iter().any(|o| o.arch == 64) {
        found.retain(|o| o.arch != 32);
    }
    // Some apps list the same command twice (e.g. once per arch, without osarch).
    let mut seen = std::collections::HashSet::new();
    found.retain(|o| seen.insert((&o.executable, &o.arguments, &o.workingdir)));
    found.sort_by_key(|o| !o.is_default());
    found
}

fn option(entry: &Vdf) -> Option<LaunchOption> {
    let text = |node: Option<&Vdf>, name: &str| {
        node.and_then(|n| n.get(name))
            .and_then(Vdf::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_owned()
    };
    let config = entry.get("config");
    // A beta key ties the entry to that beta branch; installs are the public branch.
    if !text(config, "betakey").is_empty() {
        return None;
    }
    let arch = match config.and_then(|c| c.get("osarch")).and_then(Vdf::as_i64) {
        Some(32) => 32,
        Some(64) => 64,
        _ => 0,
    };
    Some(LaunchOption {
        executable: text(Some(entry), "executable"),
        arguments: text(Some(entry), "arguments"),
        workingdir: text(Some(entry), "workingdir"),
        description: text(Some(entry), "description"),
        kind: text(Some(entry), "type").to_ascii_lowercase(),
        oslist: text(config, "oslist").to_ascii_lowercase(),
        arch,
    })
}

/// Entries without an oslist apply everywhere, but their file type can still
/// tell which build they belong to.
fn fits_platform(executable: &str, platform: Platform) -> bool {
    let lower = executable.trim().to_ascii_lowercase();
    let windows_only = [".exe", ".bat", ".cmd"].iter().any(|ext| lower.ends_with(ext));
    match platform {
        Platform::Windows => !lower.ends_with(".sh"),
        Platform::Linux | Platform::MacOs => !windows_only,
    }
}

/// `executable`/`workingdir` as Steam writes them (`\` or `/`, maybe with a
/// leading `.\`) as a relative path. `..` and absolute parts are dropped, so
/// the path stays inside the install folder.
fn relative_path(path: &str) -> PathBuf {
    path.split(['\\', '/'])
        .filter(|part| !part.is_empty() && *part != "." && *part != "..")
        .filter(|part| !part.ends_with(':'))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vdf::parse_text;

    fn app(launch: &str) -> Vdf {
        let text =
            format!(r#""appinfo" {{ "appid" "10" "config" {{ "installdir" "Example" "launch" {{ {launch} }} }} }}"#);
        parse_text(&text).unwrap().1
    }

    fn exes(options: &[&LaunchOption]) -> Vec<String> {
        options.iter().map(|o| o.executable.clone()).collect()
    }

    #[test]
    fn windows_only_game() {
        // Old Windows-only games list no oslist at all.
        let a = app(r#""0" { "executable" "Game.exe" "arguments" "-windowed" "type" "default" }"#);
        let options = parse(&a);
        assert_eq!(
            options,
            [LaunchOption {
                executable: "Game.exe".into(),
                arguments: "-windowed".into(),
                workingdir: String::new(),
                description: String::new(),
                kind: "default".into(),
                oslist: String::new(),
                arch: 0,
            }]
        );
        assert_eq!(exes(&for_platform(&options, Platform::Windows)), ["Game.exe"]);
        // The Windows build installed on Linux is started as Windows.
        assert!(for_platform(&options, Platform::Linux).is_empty());
    }

    #[test]
    fn native_and_windows_builds() {
        // Steam escapes backslashes in text app info.
        let a = app(r#"
            "0" { "executable" "bin\\win64\\game.exe" "config" { "oslist" "windows" "osarch" "64" } }
            "1" { "executable" "bin\\win32\\game.exe" "config" { "oslist" "windows" "osarch" "32" } }
            "2" { "executable" "game.sh" "config" { "oslist" "linux" } }
            "3" { "executable" "Game.app" "config" { "oslist" "macos" } }
        "#);
        let options = parse(&a);
        assert_eq!(options.len(), 4);
        assert_eq!(exes(&for_platform(&options, Platform::Linux)), ["game.sh"]);
        assert_eq!(
            exes(&for_platform(&options, Platform::Windows)),
            [r"bin\win64\game.exe"]
        );
        assert_eq!(exes(&for_platform(&options, Platform::MacOs)), ["Game.app"]);
    }

    #[test]
    fn several_options_default_first() {
        let a = app(r#"
            "1" { "executable" "editor.exe" "type" "option1" "description" "Level editor" }
            "0" { "executable" "game.exe" "type" "default" }
            "2" { "executable" "game_vr.exe" "type" "vr" "description" "VR mode" }
            "3" { "executable" "" "type" "option2" }
        "#);
        let options = parse(&a);
        // Listed in key order, not file order.
        assert_eq!(options[0].executable, "game.exe");
        let found = for_platform(&options, Platform::Windows);
        assert_eq!(exes(&found), ["game.exe", "editor.exe", "game_vr.exe"]);
        assert_eq!(found[1].label(), "Level editor");
        assert_eq!(found[0].label(), "game.exe");
    }

    #[test]
    fn duplicates_dropped() {
        let a = app(r#"
            "0" { "executable" "game.x86_64" "config" { "oslist" "linux" } }
            "1" { "executable" "game.x86_64" "config" { "oslist" "linux" } }
            "2" { "executable" "game.x86_64" "arguments" "-vr" "config" { "oslist" "linux" } }
        "#);
        let options = parse(&a);
        let found = for_platform(&options, Platform::Linux);
        assert_eq!(found.len(), 2);
        assert_eq!(found[1].arguments, "-vr");
    }

    #[test]
    fn beta_only_entries_dropped() {
        let a = app(r#"
            "0" { "executable" "game.exe" }
            "1" { "executable" "game_beta.exe" "config" { "betakey" "experimental" } }
        "#);
        assert_eq!(exes(&parse(&a).iter().collect::<Vec<_>>()), ["game.exe"]);
    }

    #[test]
    fn runtime_for_native_build() {
        let text = r#""appinfo" { "config" { "app_mappings" {
            "0" { "platform" "windows" "tool" "something" }
            "1" { "platform" "linux" "tool" "SteamLinuxRuntime_sniper" "comment" "sniper SLR" }
        } } }"#;
        let a = parse_text(text).unwrap().1;
        assert_eq!(linux_runtime(&a).as_deref(), Some("SteamLinuxRuntime_sniper"));
        assert_eq!(linux_runtime(&app("")), None);
    }

    #[test]
    fn no_launch_section() {
        let a = parse_text(r#""appinfo" { "appid" "10" "config" { "installdir" "X" } }"#)
            .unwrap()
            .1;
        assert!(parse(&a).is_empty());
    }

    #[test]
    fn paths_are_relative() {
        let o = LaunchOption {
            executable: r".\bin\Win64\Game.exe".into(),
            workingdir: r"C:\..\bin\".into(),
            arguments: String::new(),
            description: String::new(),
            kind: String::new(),
            oslist: String::new(),
            arch: 0,
        };
        assert_eq!(o.executable_path(), PathBuf::from("bin").join("Win64").join("Game.exe"));
        assert_eq!(o.workingdir_path(), PathBuf::from("bin"));
        assert_eq!(relative_path("/etc/passwd"), PathBuf::from("etc").join("passwd"));
        assert_eq!(relative_path(""), PathBuf::new());
    }
}
