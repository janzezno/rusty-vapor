//! Which depots of an app to install, read from its app info.
//!
//! An app's `depots` section lists every depot with its config (`oslist`,
//! `osarch`, `language`, …) and its current public manifest. This module picks
//! the ones for this machine: the platform's own build when the game has
//! one, otherwise the Windows build (to run through Proton later).

use crate::vdf::Vdf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Platform {
    Windows,
    MacOs,
    Linux,
}

impl Platform {
    pub const fn current() -> Platform {
        if cfg!(windows) {
            Platform::Windows
        } else if cfg!(target_os = "macos") {
            Platform::MacOs
        } else {
            Platform::Linux
        }
    }

    /// The name Steam uses in `oslist`.
    pub const fn name(self) -> &'static str {
        match self {
            Platform::Windows => "windows",
            Platform::MacOs => "macos",
            Platform::Linux => "linux",
        }
    }
}

/// One depot to install, at its current public version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DepotRef {
    pub id: u32,
    pub manifest: u64,
}

/// What to install for an app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    /// Folder name under `steamapps/common`.
    pub installdir: String,
    pub buildid: u32,
    /// The build being installed; differs from [`Platform::current`] when
    /// only the Windows build exists.
    pub platform: Platform,
    pub depots: Vec<DepotRef>,
}

/// Picks the depots of `app` (the root of its app info) for `os`.
///
/// `owned` says whether the account owns an app; it filters out depots of
/// DLC the account lacks. `None` if nothing installable is left.
pub fn select(app: &Vdf, os: Platform, owned: impl Fn(u32) -> bool) -> Option<Selection> {
    let depots = app.get("depots")?;
    let appid = app.get("appid").and_then(Vdf::as_i64).unwrap_or_default();
    let installdir = app
        .path(&["config", "installdir"])
        .and_then(Vdf::as_str)
        .filter(|d| !d.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("app_{appid}"));
    let buildid = depots
        .path(&["branches", "public", "buildid"])
        .and_then(Vdf::as_i64)
        .unwrap_or_default() as u32;

    let candidates: Vec<Candidate> = depots.entries().iter().filter_map(candidate).collect();
    let usable = |c: &&Candidate| c.dlc.is_none_or(&owned) && c.language_ok;

    // The game's own platforms; if it lists them and this OS isn't one of
    // them, go straight to Windows.
    let app_oslist = app
        .path(&["common", "oslist"])
        .and_then(Vdf::as_str)
        .unwrap_or_default();
    let mut platforms = vec![os];
    if os != Platform::Windows {
        if !app_oslist.is_empty() && !has_os(app_oslist, os) {
            platforms = vec![Platform::Windows];
        } else {
            platforms.push(Platform::Windows);
        }
    }

    for platform in platforms {
        let for_platform: Vec<&Candidate> = candidates
            .iter()
            .filter(usable)
            .filter(|c| c.oslist.is_empty() || has_os(&c.oslist, platform))
            .collect();
        // Depots without an oslist are shared by every build, so they alone
        // don't prove a build exists. Steam treats unlabeled content as
        // Windows; any other platform has to be named by the game or a depot.
        let named = has_os(app_oslist, platform) || for_platform.iter().any(|c| !c.oslist.is_empty());
        if platform != Platform::Windows && !named {
            continue;
        }
        // Prefer 64-bit: drop 32-bit depots when a 64-bit one exists.
        let has_64 = for_platform.iter().any(|c| c.arch.as_deref() == Some("64"));
        let depots: Vec<DepotRef> = for_platform
            .iter()
            .filter(|c| !has_64 || matches!(c.arch.as_deref(), None | Some("64")))
            .map(|c| DepotRef {
                id: c.id,
                manifest: c.manifest,
            })
            .collect();
        if !depots.is_empty() {
            return Some(Selection {
                installdir,
                buildid,
                platform,
                depots,
            });
        }
    }
    None
}

struct Candidate {
    id: u32,
    manifest: u64,
    oslist: String,
    arch: Option<String>,
    language_ok: bool,
    dlc: Option<u32>,
}

/// A depot entry with a public manifest that a normal install includes.
fn candidate((key, depot): &(String, Vdf)) -> Option<Candidate> {
    let id: u32 = key.parse().ok()?;
    // Shared redistributables (DirectX, VC++ runtimes…) come from other apps.
    if depot.get("depotfromapp").is_some() || depot.get("sharedinstall").is_some() {
        return None;
    }
    let public = depot.path(&["manifests", "public"])?;
    let manifest = public.get("gid").unwrap_or(public).as_str()?.parse().ok()?;
    let config = depot.get("config");
    let text = |name: &str| {
        config
            .and_then(|c| c.get(name))
            .and_then(Vdf::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
    };
    if config.and_then(|c| c.get("lowviolence")).and_then(Vdf::as_i64) == Some(1) {
        return None;
    }
    Some(Candidate {
        id,
        manifest,
        oslist: text("oslist").unwrap_or_default(),
        arch: text("osarch"),
        language_ok: text("language").is_none_or(|l| l == "english"),
        dlc: depot.get("dlcappid").and_then(Vdf::as_i64).map(|d| d as u32),
    })
}

pub(crate) fn has_os(oslist: &str, os: Platform) -> bool {
    oslist.split(',').any(|o| o.trim().eq_ignore_ascii_case(os.name()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vdf::parse_text;

    fn app(common_oslist: &str, depots: &str) -> Vdf {
        let text = format!(
            r#""appinfo" {{
                "appid" "10"
                "common" {{ "name" "Example" "oslist" "{common_oslist}" }}
                "config" {{ "installdir" "Example Game" }}
                "depots" {{
                    {depots}
                    "branches" {{ "public" {{ "buildid" "4242" }} }}
                    "baselanguages" "english"
                }}
            }}"#
        );
        parse_text(&text).unwrap().1
    }

    fn depot(id: u32, oslist: &str, extra: &str) -> String {
        format!(
            r#""{id}" {{ "config" {{ "oslist" "{oslist}" {extra} }}
                "manifests" {{ "public" {{ "gid" "{id}000" "size" "100" }} }} }}"#
        )
    }

    fn ids(s: &Selection) -> Vec<u32> {
        s.depots.iter().map(|d| d.id).collect()
    }

    const OWNS_ALL: fn(u32) -> bool = |_| true;

    #[test]
    fn native_build_wins() {
        let a = app(
            "windows,linux",
            &[
                depot(11, "", ""), // shared content
                depot(12, "windows", ""),
                depot(13, "linux", ""),
            ]
            .concat(),
        );
        let s = select(&a, Platform::Linux, OWNS_ALL).unwrap();
        assert_eq!(ids(&s), [11, 13]);
        assert_eq!(s.platform, Platform::Linux);
        assert_eq!((s.installdir.as_str(), s.buildid), ("Example Game", 4242));
        assert_eq!(s.depots[1].manifest, 13000);

        let s = select(&a, Platform::Windows, OWNS_ALL).unwrap();
        assert_eq!(ids(&s), [11, 12]);
    }

    #[test]
    fn windows_only_game_on_linux_gets_windows_build() {
        // Depots without an oslist at all, as old Windows-only games have.
        let a = app("windows", &[depot(11, "", ""), depot(12, "", "")].concat());
        let s = select(&a, Platform::Linux, OWNS_ALL).unwrap();
        assert_eq!(s.platform, Platform::Windows);
        assert_eq!(ids(&s), [11, 12]);

        // No app-level oslist, but the depots say Windows.
        let a = app("", &[depot(11, "windows", "")].concat());
        let s = select(&a, Platform::Linux, OWNS_ALL).unwrap();
        assert_eq!(s.platform, Platform::Windows);
    }

    #[test]
    fn prefers_64_bit_and_english() {
        let a = app(
            "windows",
            &[
                depot(11, "windows", r#""osarch" "32""#),
                depot(12, "windows", r#""osarch" "64""#),
                depot(13, "windows", r#""language" "german""#),
                depot(14, "windows", r#""language" "english""#),
            ]
            .concat(),
        );
        assert_eq!(ids(&select(&a, Platform::Windows, OWNS_ALL).unwrap()), [12, 14]);

        let only_32 = app("windows", &depot(11, "windows", r#""osarch" "32""#));
        assert_eq!(ids(&select(&only_32, Platform::Windows, OWNS_ALL).unwrap()), [11]);
    }

    #[test]
    fn skips_unowned_dlc_and_redistributables() {
        let a = app(
            "windows",
            &[
                depot(11, "windows", ""),
                r#""12" { "dlcappid" "500" "manifests" { "public" { "gid" "1" } } }"#.to_owned(),
                r#""13" { "dlcappid" "600" "manifests" { "public" "2" } }"#.to_owned(),
                r#""228990" { "depotfromapp" "228980" "sharedinstall" "1" }"#.to_owned(),
                r#""14" { "config" { "oslist" "windows" } }"#.to_owned(), // no public manifest
            ]
            .concat(),
        );
        let s = select(&a, Platform::Windows, |id| id == 600).unwrap();
        assert_eq!(ids(&s), [11, 13]);
        assert_eq!(s.depots[1].manifest, 2); // old plain-gid form
    }

    #[test]
    fn nothing_to_install() {
        assert_eq!(select(&app("windows", ""), Platform::Windows, OWNS_ALL), None);
        let mac_only = app("macos", &depot(11, "macos", ""));
        assert_eq!(select(&mac_only, Platform::Linux, OWNS_ALL), None);
    }
}
