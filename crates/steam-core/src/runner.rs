//! Starting and stopping an installed game.
//!
//! [`plan`] works out the command from a [`LaunchOption`]: the game's own
//! executable, or on Linux the Windows build run through a Proton
//! [`CompatTool`]. [`spawn`] starts it with its output going to a log file,
//! and [`Game::run`] waits until it ends or is stopped.
//!
//! On Unix the game gets its own process group. A launcher script that starts
//! the real game and exits still counts as running until the whole group is
//! gone, and stopping ends the whole group.

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
#[cfg(unix)]
use std::time::Duration;

use thiserror::Error;

use crate::compat::CompatTool;
use crate::launch::LaunchOption;

/// How long a game gets to close after being asked before it is killed.
#[cfg(unix)]
const STOP_GRACE: Duration = Duration::from_secs(10);
/// How often to check whether a game's leftover processes are gone.
#[cfg(unix)]
const GROUP_POLL: Duration = Duration::from_secs(1);

#[derive(Debug, Error, PartialEq, Eq)]
pub enum LaunchError {
    #[error("Steam lists no way to start this game on this system")]
    NoLaunchOption,
    #[error("the game's program is missing: {0}")]
    MissingExecutable(PathBuf),
    #[error("the game's program can't be run (not executable): {0}")]
    NotExecutable(PathBuf),
    #[error("this Windows game needs Proton, and none was found")]
    NoCompatTool,
    #[error("{tool} needs the Steam Linux Runtime (app {appid}), which isn't installed")]
    MissingRuntime { tool: String, appid: u32 },
    #[error("no folder for game data")]
    NoDataDir,
}

/// Folders a launch uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunDirs {
    /// rusty-vapor's data folder; Wine prefixes and logs go here.
    pub data: PathBuf,
    /// The library folder the game is installed in.
    pub library: PathBuf,
    /// The official client's folder, if installed (Proton reads a few files there).
    pub steam_client: Option<PathBuf>,
}

impl RunDirs {
    /// The usual folders for a game in `library`.
    pub fn new(library: impl Into<PathBuf>) -> Result<Self, LaunchError> {
        Ok(RunDirs {
            data: crate::dirs::app_data_dir().ok_or(LaunchError::NoDataDir)?,
            library: library.into(),
            steam_client: crate::compat::official_client_root(),
        })
    }

    /// The Wine prefix of `appid`.
    pub fn compat_data(&self, appid: u32) -> PathBuf {
        self.data.join("compatdata").join(appid.to_string())
    }

    /// Where the game's output goes.
    pub fn log(&self, appid: u32) -> PathBuf {
        self.data.join("logs").join(format!("{appid}.log"))
    }
}

/// A command ready to start, with nothing done on disk yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchPlan {
    pub appid: u32,
    pub program: OsString,
    pub args: Vec<OsString>,
    pub cwd: PathBuf,
    pub env: Vec<(&'static str, OsString)>,
    /// The Wine prefix to create first, for Proton.
    pub compat_data: Option<PathBuf>,
    /// The Proton build used, by name.
    pub compat_tool: Option<String>,
}

/// The command that starts `appid` installed in `install_dir` with `option`.
///
/// `compat` is the Proton build to use: give it when the Windows build is
/// installed on Linux, `None` otherwise.
pub fn plan(
    appid: u32,
    install_dir: &Path,
    option: &LaunchOption,
    compat: Option<&CompatTool>,
    dirs: &RunDirs,
) -> Result<LaunchPlan, LaunchError> {
    let exe = install_dir.join(option.executable_path());
    if option.executable_path().as_os_str().is_empty() {
        return Err(LaunchError::NoLaunchOption);
    }
    if !exe.exists() {
        return Err(LaunchError::MissingExecutable(exe));
    }
    let cwd = install_dir.join(option.workingdir_path());
    let args = split_args(&option.arguments);
    let id = OsString::from(appid.to_string());
    let mut env = vec![("SteamAppId", id.clone()), ("SteamGameId", id.clone())];

    let Some(tool) = compat else {
        if cfg!(target_os = "macos") && exe.extension().is_some_and(|e| e == "app") {
            let mut all: Vec<OsString> = vec!["-W".into(), "-n".into(), exe.into_os_string(), "--args".into()];
            all.extend(args);
            return Ok(LaunchPlan {
                appid,
                program: "open".into(),
                args: all,
                cwd,
                env,
                compat_data: None,
                compat_tool: None,
            });
        }
        if !is_executable(&exe) {
            return Err(LaunchError::NotExecutable(exe));
        }
        return Ok(LaunchPlan {
            appid,
            program: exe.into_os_string(),
            args,
            cwd,
            env,
            compat_data: None,
            compat_tool: None,
        });
    };

    let mut command = tool
        .command("waitforexitandrun")
        .map_err(|appid| LaunchError::MissingRuntime {
            tool: tool.name.clone(),
            appid,
        })?
        .into_iter();
    let program = command.next().ok_or(LaunchError::NoCompatTool)?;
    let mut all: Vec<OsString> = command.collect();
    all.push(exe.into_os_string());
    all.extend(args);

    let compat_data = dirs.compat_data(appid);
    let tool_paths = std::env::join_paths(tool.dirs()).unwrap_or_default();
    env.extend([
        ("STEAM_COMPAT_APP_ID", id),
        ("STEAM_COMPAT_DATA_PATH", compat_data.clone().into_os_string()),
        ("STEAM_COMPAT_INSTALL_PATH", install_dir.as_os_str().to_owned()),
        ("STEAM_COMPAT_LIBRARY_PATHS", dirs.library.as_os_str().to_owned()),
        ("STEAM_COMPAT_TOOL_PATHS", tool_paths),
    ]);
    if let Some(client) = &dirs.steam_client {
        env.push(("STEAM_COMPAT_CLIENT_INSTALL_PATH", client.as_os_str().to_owned()));
    }
    Ok(LaunchPlan {
        appid,
        program,
        args: all,
        cwd,
        env,
        compat_data: Some(compat_data),
        compat_tool: Some(tool.name.clone()),
    })
}

/// Steam's `arguments` string as separate arguments: split on spaces, with
/// double quotes keeping spaces inside one argument.
pub fn split_args(arguments: &str) -> Vec<OsString> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut any = false;
    for c in arguments.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            c if c.is_whitespace() && !quoted => {
                if any {
                    out.push(std::mem::take(&mut current).into());
                    any = false;
                }
            }
            c => {
                current.push(c);
                any = true;
            }
        }
    }
    if any {
        out.push(current.into());
    }
    out
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

/// Whether the game ships the Steamworks API library. Such games usually
/// won't start unless a Steam client is running. Looks a few folders deep
/// only. Reads the disk: from async code, run it in `spawn_blocking`.
pub fn uses_steamworks(install_dir: &Path) -> bool {
    const NAMES: [&str; 4] = [
        "steam_api.dll",
        "steam_api64.dll",
        "libsteam_api.so",
        "libsteam_api.dylib",
    ];
    const MAX_DEPTH: usize = 5;
    const MAX_ENTRIES: usize = 50_000;
    let mut seen = 0;
    let mut dirs = vec![(install_dir.to_path_buf(), 0)];
    while let Some((dir, depth)) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            seen += 1;
            if seen > MAX_ENTRIES {
                return false;
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if NAMES.iter().any(|n| name.eq_ignore_ascii_case(n)) {
                return true;
            }
            if depth < MAX_DEPTH && entry.file_type().is_ok_and(|t| t.is_dir()) {
                dirs.push((entry.path(), depth + 1));
            }
        }
    }
    false
}

/// A started game.
#[derive(Debug)]
pub struct Game {
    child: tokio::process::Child,
    pid: u32,
}

/// Starts `plan`, writing the game's output to `log` (replacing an older
/// log). Creates the Wine prefix folder first if the plan has one.
pub fn spawn(plan: &LaunchPlan, log: &Path) -> io::Result<Game> {
    if let Some(dir) = &plan.compat_data {
        std::fs::create_dir_all(dir)?;
    }
    if let Some(dir) = log.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut out = std::fs::File::create(log)?;
    writeln!(out, "rusty-vapor: starting app {}", plan.appid)?;
    if let Some(tool) = &plan.compat_tool {
        writeln!(out, "rusty-vapor: with {tool}")?;
    }
    writeln!(out, "rusty-vapor: in {}", plan.cwd.display())?;
    writeln!(out, "rusty-vapor: {:?} {:?}", plan.program, plan.args)?;
    for (key, value) in &plan.env {
        writeln!(out, "rusty-vapor: {key}={}", value.to_string_lossy())?;
    }

    let mut command = tokio::process::Command::new(&plan.program);
    command
        .args(&plan.args)
        .current_dir(&plan.cwd)
        .envs(plan.env.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::null())
        .stdout(out.try_clone()?)
        .stderr(out);
    #[cfg(unix)]
    command.process_group(0);
    let child = command.spawn()?;
    let pid = child.id().unwrap_or_default();
    tracing::info!(appid = plan.appid, pid, "game started");
    Ok(Game { child, pid })
}

impl Game {
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Waits until the game has ended, or until `stop` completes, which asks
    /// the game to close and kills it if it doesn't within a few seconds.
    pub async fn run(mut self, stop: impl Future<Output = ()>) -> io::Result<()> {
        let mut stop = std::pin::pin!(stop);
        tokio::select! {
            status = self.child.wait() => {
                let status = status?;
                tracing::info!(pid = self.pid, %status, "game process ended");
            }
            () = &mut stop => return self.terminate().await,
        }
        // Programs it started (a launcher's game, Wine's server) may still run.
        #[cfg(unix)]
        while group::alive(self.pid) {
            tokio::select! {
                () = tokio::time::sleep(GROUP_POLL) => {}
                () = &mut stop => {
                    group::signal(self.pid, group::Signal::Term);
                    self.wait_group(STOP_GRACE).await;
                    group::signal(self.pid, group::Signal::Kill);
                    break;
                }
            }
        }
        Ok(())
    }

    #[cfg(unix)]
    async fn terminate(mut self) -> io::Result<()> {
        group::signal(self.pid, group::Signal::Term);
        if tokio::time::timeout(STOP_GRACE, self.child.wait()).await.is_err() {
            tracing::info!(pid = self.pid, "game didn't close, killing it");
        }
        self.wait_group(Duration::from_millis(200)).await;
        group::signal(self.pid, group::Signal::Kill);
        self.child.wait().await.map(drop)
    }

    #[cfg(not(unix))]
    async fn terminate(mut self) -> io::Result<()> {
        self.child.kill().await
    }

    /// Waits up to `limit` for the rest of the process group to go away.
    #[cfg(unix)]
    async fn wait_group(&self, limit: Duration) {
        let step = Duration::from_millis(100);
        let mut waited = Duration::ZERO;
        while waited < limit && group::alive(self.pid) {
            tokio::time::sleep(step).await;
            waited += step;
        }
    }
}

#[cfg(unix)]
mod group {
    pub enum Signal {
        Term,
        Kill,
    }

    /// Sends `signal` to every process in group `pgid`.
    pub fn signal(pgid: u32, signal: Signal) {
        let Ok(pgid) = libc::pid_t::try_from(pgid) else { return };
        if pgid <= 1 {
            return;
        }
        let sig = match signal {
            Signal::Term => libc::SIGTERM,
            Signal::Kill => libc::SIGKILL,
        };
        // SAFETY: kill() has no memory-safety requirements; a negative pid
        // addresses the process group the game was started in.
        unsafe { libc::kill(-pgid, sig) };
    }

    /// Whether any process of group `pgid` still exists.
    pub fn alive(pgid: u32) -> bool {
        let Ok(pgid) = libc::pid_t::try_from(pgid) else {
            return false;
        };
        if pgid <= 1 {
            return false;
        }
        // SAFETY: as above; signal 0 only checks that the group exists.
        let result = unsafe { libc::kill(-pgid, 0) };
        result == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compat;

    fn option(executable: &str, arguments: &str, workingdir: &str) -> LaunchOption {
        LaunchOption {
            executable: executable.into(),
            arguments: arguments.into(),
            workingdir: workingdir.into(),
            description: String::new(),
            kind: "default".into(),
            oslist: String::new(),
            arch: 0,
        }
    }

    fn dirs(root: &Path) -> RunDirs {
        RunDirs {
            data: root.join("data"),
            library: root.join("library"),
            steam_client: Some(root.join("Steam")),
        }
    }

    fn touch(path: &Path, executable: bool) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        if executable {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        #[cfg(not(unix))]
        let _ = executable;
    }

    #[test]
    fn args_split_like_steam() {
        let words = |s: &str| {
            split_args(s)
                .into_iter()
                .map(|a| a.into_string().unwrap())
                .collect::<Vec<_>>()
        };
        assert_eq!(words(r#"-novid  +map "de dust" """#), ["-novid", "+map", "de dust", ""]);
        assert!(words("   ").is_empty());
    }

    #[test]
    fn native_plan() {
        let tmp = tempfile::tempdir().unwrap();
        let install = tmp.path().join("library/steamapps/common/Game");
        touch(&install.join("bin/game.sh"), true);
        let p = plan(
            10,
            &install,
            &option(r".\bin\game.sh", "-fullscreen", "bin"),
            None,
            &dirs(tmp.path()),
        )
        .unwrap();
        assert_eq!(p.program, install.join("bin").join("game.sh").into_os_string());
        assert_eq!(p.args, ["-fullscreen"]);
        assert_eq!(p.cwd, install.join("bin"));
        assert_eq!(p.env, [("SteamAppId", "10".into()), ("SteamGameId", "10".into())]);
        assert_eq!((p.compat_data, p.compat_tool), (None, None));

        let missing = plan(10, &install, &option("gone.sh", "", ""), None, &dirs(tmp.path()));
        assert_eq!(missing, Err(LaunchError::MissingExecutable(install.join("gone.sh"))));
        let empty = plan(10, &install, &option("", "", ""), None, &dirs(tmp.path()));
        assert_eq!(empty, Err(LaunchError::NoLaunchOption));
    }

    #[cfg(unix)]
    #[test]
    fn native_needs_execute_bit() {
        let tmp = tempfile::tempdir().unwrap();
        let install = tmp.path().join("Game");
        touch(&install.join("game.x86_64"), false);
        let p = plan(10, &install, &option("game.x86_64", "", ""), None, &dirs(tmp.path()));
        assert_eq!(p, Err(LaunchError::NotExecutable(install.join("game.x86_64"))));
    }

    /// A Proton build and the runtime it needs, in a fake official client.
    fn proton(root: &Path, with_runtime: bool) -> CompatTool {
        let steam = root.join("Steam");
        let common = steam.join("steamapps/common");
        let acf = |appid: u32, name: &str| {
            touch(&steam.join(format!("steamapps/appmanifest_{appid}.acf")), false);
            std::fs::write(
                steam.join(format!("steamapps/appmanifest_{appid}.acf")),
                format!(r#""AppState" {{ "appid" "{appid}" "name" "{name}" "installdir" "{name}" }}"#),
            )
            .unwrap();
        };
        acf(3658110, "Proton 10.0");
        touch(&common.join("Proton 10.0/proton"), true);
        std::fs::write(
            common.join("Proton 10.0/toolmanifest.vdf"),
            r#""manifest" { "commandline" "/proton %verb%" "require_tool_appid" "1628350" }"#,
        )
        .unwrap();
        if with_runtime {
            acf(1628350, "SteamLinuxRuntime_sniper");
            touch(&common.join("SteamLinuxRuntime_sniper/_v2-entry-point"), true);
            std::fs::write(
                common.join("SteamLinuxRuntime_sniper/toolmanifest.vdf"),
                r#""manifest" { "commandline" "/_v2-entry-point --verb=%verb% --" }"#,
            )
            .unwrap();
        }
        compat::detect_in(&[steam], &[], &[]).remove(0)
    }

    #[test]
    fn proton_plan() {
        let tmp = tempfile::tempdir().unwrap();
        let tool = proton(tmp.path(), true);
        let install = tmp.path().join("library/steamapps/common/Game");
        touch(&install.join("bin/Game.exe"), false);
        let d = dirs(tmp.path());
        let p = plan(10, &install, &option(r"bin\Game.exe", "-dx11", ""), Some(&tool), &d).unwrap();

        let runtime = tool.dirs()[1].to_path_buf();
        assert_eq!(p.program, runtime.join("_v2-entry-point").into_os_string());
        let args: Vec<OsString> = vec![
            "--verb=waitforexitandrun".into(),
            "--".into(),
            tool.dir.join("proton").into_os_string(),
            "waitforexitandrun".into(),
            install.join("bin").join("Game.exe").into_os_string(),
            "-dx11".into(),
        ];
        assert_eq!(p.args, args);
        assert_eq!(p.cwd, install);
        assert_eq!(p.compat_tool.as_deref(), Some("Proton 10.0"));
        assert_eq!(p.compat_data, Some(d.compat_data(10)));
        let env = |key: &str| p.env.iter().find(|(k, _)| *k == key).map(|(_, v)| v.clone());
        assert_eq!(env("STEAM_COMPAT_DATA_PATH"), Some(d.compat_data(10).into_os_string()));
        assert_eq!(env("STEAM_COMPAT_INSTALL_PATH"), Some(install.into_os_string()));
        assert_eq!(
            env("STEAM_COMPAT_CLIENT_INSTALL_PATH"),
            Some(tmp.path().join("Steam").into_os_string())
        );
        assert_eq!(env("STEAM_COMPAT_APP_ID"), Some("10".into()));
        assert_eq!(
            env("STEAM_COMPAT_TOOL_PATHS"),
            Some(std::env::join_paths([&tool.dir, &runtime]).unwrap())
        );
    }

    #[test]
    fn proton_without_its_runtime() {
        let tmp = tempfile::tempdir().unwrap();
        let tool = proton(tmp.path(), false);
        let install = tmp.path().join("Game");
        touch(&install.join("Game.exe"), false);
        let p = plan(
            10,
            &install,
            &option("Game.exe", "", ""),
            Some(&tool),
            &dirs(tmp.path()),
        );
        assert_eq!(
            p,
            Err(LaunchError::MissingRuntime {
                tool: "Proton 10.0".into(),
                appid: 1628350
            })
        );
    }

    #[test]
    fn finds_steamworks() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(!uses_steamworks(tmp.path()));
        touch(&tmp.path().join("Game_Data/Plugins/x86_64/steam_api64.dll"), false);
        assert!(uses_steamworks(tmp.path()));
        assert!(!uses_steamworks(&tmp.path().join("missing")));
    }

    #[cfg(unix)]
    fn script_plan(tmp: &Path, script: &str) -> LaunchPlan {
        LaunchPlan {
            appid: 10,
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
            cwd: tmp.to_path_buf(),
            env: vec![],
            compat_data: Some(tmp.join("prefix")),
            compat_tool: None,
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn runs_until_leftover_processes_end() {
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("logs/10.log");
        // A launcher that starts the "game" in the background and exits at once.
        let game = spawn(
            &script_plan(tmp.path(), "echo hello; (sleep 1; echo bye) & exit 0"),
            &log,
        )
        .unwrap();
        let started = std::time::Instant::now();
        game.run(std::future::pending()).await.unwrap();
        assert!(
            started.elapsed() >= Duration::from_millis(900),
            "waited for the background part"
        );
        let text = std::fs::read_to_string(&log).unwrap();
        assert!(text.contains("rusty-vapor: starting app 10"));
        assert!(text.contains("hello") && text.contains("bye"), "{text}");
        assert!(tmp.path().join("prefix").is_dir());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stop_ends_the_whole_group() {
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("10.log");
        let game = spawn(&script_plan(tmp.path(), "sleep 30 & sleep 30"), &log).unwrap();
        let pid = game.pid();
        let started = std::time::Instant::now();
        game.run(tokio::time::sleep(Duration::from_millis(300))).await.unwrap();
        assert!(started.elapsed() < Duration::from_secs(5), "SIGTERM was enough");
        assert!(!group::alive(pid), "both sleeps are gone");
    }
}
