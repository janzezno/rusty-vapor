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
use crate::launch_line::Custom;
use crate::steam_home::SteamHome;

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

/// A command ready to start, with nothing changed on disk yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchPlan {
    pub appid: u32,
    pub program: OsString,
    pub args: Vec<OsString>,
    pub cwd: PathBuf,
    pub env: Vec<(&'static str, OsString)>,
    /// The Wine prefix to create first, for Proton.
    pub compat_data: Option<PathBuf>,
    /// The Proton build or runtime used, by name.
    pub compat_tool: Option<String>,
    /// Lines for the top of the game's log.
    pub notes: Vec<String>,
    /// A program to mark executable first. Steam's depot manifests often
    /// leave the flag off a Linux game's main program, as the official
    /// client sets it when starting the game.
    pub make_executable: Option<PathBuf>,
    /// Our `~/.steam` to mount for the game, so it loads the shim.
    pub steam_home: Option<SteamHome>,
    /// A 32-bit Windows program run through Proton. Proton gives those our
    /// 64-bit shim only in WoW64 mode.
    pub windows_32bit: bool,
    /// The player's launch options. They go around `program` and `args`; see
    /// [`spawn`].
    pub custom: Option<Custom>,
}

/// What a game runs inside.
#[derive(Debug, Clone, Copy)]
pub enum Wrapper<'a> {
    /// Directly on the system.
    None,
    /// A Proton build, for the Windows build on Linux.
    Proton(&'a CompatTool),
    /// A Steam Linux Runtime container, for a native Linux build that asks for one.
    Runtime(&'a CompatTool),
}

/// The command that starts `appid` installed in `install_dir` with `option`,
/// inside `wrapper`.
pub fn plan(
    appid: u32,
    install_dir: &Path,
    option: &LaunchOption,
    wrapper: Wrapper<'_>,
    dirs: &RunDirs,
) -> Result<LaunchPlan, LaunchError> {
    if option.executable_path().as_os_str().is_empty() {
        return Err(LaunchError::NoLaunchOption);
    }
    let exe = find_ignoring_case(install_dir, &option.executable_path());
    let is_app_bundle = cfg!(target_os = "macos") && exe.extension().is_some_and(|e| e == "app");
    if !(exe.is_file() || is_app_bundle && exe.is_dir()) {
        return Err(LaunchError::MissingExecutable(exe));
    }
    let cwd = find_ignoring_case(install_dir, &option.workingdir_path());
    let args = split_args(&option.arguments);
    let id = OsString::from(appid.to_string());
    let mut env = vec![("SteamAppId", id.clone()), ("SteamGameId", id.clone())];

    let (tool, proton) = match wrapper {
        Wrapper::None => (None, false),
        Wrapper::Proton(tool) => (Some(tool), true),
        Wrapper::Runtime(tool) => (Some(tool), false),
    };
    let make_executable = (!proton && !is_executable(&exe)).then(|| exe.clone());
    let Some(tool) = tool else {
        if is_app_bundle {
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
                notes: Vec::new(),
                make_executable: None,
                steam_home: None,
                windows_32bit: false,
                custom: None,
            });
        }
        return Ok(LaunchPlan {
            appid,
            notes: Vec::new(),
            make_executable,
            steam_home: None,
            windows_32bit: false,
            custom: None,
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
    let windows_32bit = proton && is_32bit_windows_program(&exe);
    all.push(exe.into_os_string());
    all.extend(args);

    // The runtime's container sees the game, the library and the tools
    // through these; Proton also keeps its Wine prefix in STEAM_COMPAT_DATA_PATH.
    let tool_paths = std::env::join_paths(tool.dirs()).unwrap_or_default();
    env.extend([
        ("STEAM_COMPAT_APP_ID", id),
        ("STEAM_COMPAT_INSTALL_PATH", install_dir.as_os_str().to_owned()),
        ("STEAM_COMPAT_LIBRARY_PATHS", dirs.library.as_os_str().to_owned()),
        ("STEAM_COMPAT_TOOL_PATHS", tool_paths),
    ]);
    let compat_data = proton.then(|| dirs.compat_data(appid));
    if let Some(data) = &compat_data {
        env.push(("STEAM_COMPAT_DATA_PATH", data.clone().into_os_string()));
    }
    if let Some(client) = &dirs.steam_client {
        env.push(("STEAM_COMPAT_CLIENT_INSTALL_PATH", client.as_os_str().to_owned()));
    }
    Ok(LaunchPlan {
        appid,
        program,
        args: all,
        cwd,
        env,
        compat_data,
        compat_tool: Some(tool.name.clone()),
        notes: Vec::new(),
        make_executable,
        steam_home: None,
        windows_32bit,
        custom: None,
    })
}

/// Whether `path` is a 32-bit (i386) Windows program. Reads its PE header.
fn is_32bit_windows_program(path: &Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    const I386: u16 = 0x14c;
    let read = || -> io::Result<bool> {
        let mut file = std::fs::File::open(path)?;
        let mut offset = [0; 4];
        file.seek(SeekFrom::Start(0x3c))?;
        file.read_exact(&mut offset)?;
        let mut header = [0; 6];
        file.seek(SeekFrom::Start(u32::from_le_bytes(offset).into()))?;
        file.read_exact(&mut header)?;
        Ok(&header[..4] == b"PE\0\0" && u16::from_le_bytes([header[4], header[5]]) == I386)
    };
    read().unwrap_or(false)
}

/// `root` joined with `relative`, matching each name as Windows would:
/// exactly if it exists, else ignoring case. Steam's launch options often
/// differ in case from the files (`aimlab_tb.exe` for `AimLab_tb.exe`). A
/// name found neither way is kept as written. Reads the disk.
fn find_ignoring_case(root: &Path, relative: &Path) -> PathBuf {
    let mut path = root.to_path_buf();
    for part in relative.components() {
        let exact = path.join(part);
        if exact.exists() {
            path = exact;
            continue;
        }
        let wanted = part.as_os_str().to_string_lossy().to_lowercase();
        let found = std::fs::read_dir(&path).ok().and_then(|entries| {
            entries
                .flatten()
                .map(|e| e.file_name())
                .find(|name| name.to_string_lossy().to_lowercase() == wanted)
        });
        path = path.join(found.unwrap_or_else(|| part.as_os_str().to_owned()));
    }
    path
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
fn is_executable(_: &Path) -> bool {
    true
}

/// Adds the execute bit wherever the read bit is set, like `chmod +x`.
#[cfg(unix)]
fn make_executable(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = path.metadata()?.permissions().mode();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode | (mode & 0o444) >> 2))
}

#[cfg(not(unix))]
fn make_executable(_: &Path) -> io::Result<()> {
    Ok(())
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

/// How a game's run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// It closed by itself, with the status of the process that was started.
    Exited(std::process::ExitStatus),
    /// It was stopped.
    Stopped,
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
    if let Some(program) = &plan.make_executable {
        make_executable(program)?;
    }
    let mut out = std::fs::File::create(log)?;
    writeln!(out, "rusty-vapor: starting app {}", plan.appid)?;
    if let Some(tool) = &plan.compat_tool {
        writeln!(out, "rusty-vapor: with {tool}")?;
    }
    if let Some(program) = &plan.make_executable {
        writeln!(out, "rusty-vapor: marked {} executable", program.display())?;
    }
    for note in &plan.notes {
        writeln!(out, "rusty-vapor: {note}")?;
    }
    writeln!(out, "rusty-vapor: in {}", plan.cwd.display())?;
    writeln!(out, "rusty-vapor: {:?} {:?}", plan.program, plan.args)?;
    for (key, value) in &plan.env {
        writeln!(out, "rusty-vapor: {key}={}", value.to_string_lossy())?;
    }
    // Launch options can hold secrets, so only their size is logged.
    if let Some(custom) = plan.custom.as_ref().filter(|c| !c.is_empty()) {
        writeln!(
            out,
            "rusty-vapor: with your launch options (words: {}, variables: {}; not shown)",
            custom.prefix.len() + custom.suffix.len(),
            custom.env.len()
        )?;
    }

    #[cfg(target_os = "linux")]
    if let Some(home) = &plan.steam_home {
        writeln!(out, "rusty-vapor: ~/.steam for this game is {}", home.dir.display())?;
        let started = private_steam::Mount::new(home).and_then(|mount| {
            let mut command = command(plan, &out)?;
            // SAFETY: `enter` only makes async-signal-safe calls and doesn't allocate.
            unsafe { command.pre_exec(move || mount.enter()) };
            command.spawn()
        });
        match started {
            Ok(child) => return Ok(Game::started(plan, child)),
            Err(err) => {
                tracing::warn!(appid = plan.appid, %err, "no private ~/.steam, starting the game without it");
                writeln!(
                    out,
                    "rusty-vapor: could not give the game its own ~/.steam ({err}); \
                     starting it without, so Steamworks needs a Steam client running"
                )?;
            }
        }
    }
    let child = command(plan, &out)?.spawn()?;
    Ok(Game::started(plan, child))
}

/// The command for `plan`, with its output going to `out`.
///
/// The player's prefix comes first, so it wraps whatever the plan runs, Proton
/// or the runtime's entry point included; their suffix goes last. Their
/// variables are set after the plan's, so theirs win.
fn command(plan: &LaunchPlan, out: &std::fs::File) -> io::Result<tokio::process::Command> {
    let custom = plan.custom.as_ref();
    let mut prefix = custom.map(|c| c.prefix.as_slice()).unwrap_or_default().iter();
    let mut command = match prefix.next() {
        Some(wrapper) => {
            let mut command = tokio::process::Command::new(wrapper);
            command.args(prefix).arg(&plan.program);
            command
        }
        None => tokio::process::Command::new(&plan.program),
    };
    command
        .args(&plan.args)
        .args(custom.map(|c| c.suffix.as_slice()).unwrap_or_default())
        .current_dir(&plan.cwd)
        .envs(plan.env.iter().map(|(k, v)| (k, v)))
        .envs(custom.into_iter().flat_map(|c| c.env.iter().map(|(k, v)| (k, v))))
        .stdin(Stdio::null())
        .stdout(out.try_clone()?)
        .stderr(out.try_clone()?);
    #[cfg(unix)]
    command.process_group(0);
    Ok(command)
}

/// Mounting our `~/.steam` in a namespace of the game's own.
///
/// The child makes a user namespace (which needs no privileges where the
/// system allows unprivileged user namespaces), maps its own user and group
/// into it, and gets a mount namespace in which it bind-mounts the folder.
/// Its user id stays the same. Only the game and what it starts see the
/// mount; nothing changes on disk.
#[cfg(target_os = "linux")]
mod private_steam {
    use std::ffi::{CStr, CString};
    use std::io;
    use std::os::unix::ffi::OsStrExt;

    use crate::steam_home::SteamHome;

    pub struct Mount {
        source: CString,
        target: CString,
        uid_map: Vec<u8>,
        gid_map: Vec<u8>,
    }

    impl Mount {
        /// Everything prepared in the parent, as the child mustn't allocate.
        pub fn new(home: &SteamHome) -> io::Result<Mount> {
            let c = |p: &std::path::Path| CString::new(p.as_os_str().as_bytes()).map_err(io::Error::other);
            // SAFETY: getuid and getgid always succeed.
            let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
            Ok(Mount {
                source: c(&home.dir)?,
                target: c(&home.target)?,
                uid_map: format!("{uid} {uid} 1").into_bytes(),
                gid_map: format!("{gid} {gid} 1").into_bytes(),
            })
        }

        /// Runs in the child between fork and exec.
        pub fn enter(&self) -> io::Result<()> {
            // SAFETY: plain syscalls on valid, NUL-terminated strings.
            unsafe {
                if libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNS) != 0 {
                    return Err(io::Error::last_os_error());
                }
                match write(c"/proc/self/setgroups", b"deny") {
                    Err(err) if err.raw_os_error() != Some(libc::ENOENT) => return Err(err),
                    _ => {}
                }
                write(c"/proc/self/uid_map", &self.uid_map)?;
                write(c"/proc/self/gid_map", &self.gid_map)?;
                let flags = libc::MS_BIND | libc::MS_REC;
                let none = std::ptr::null();
                if libc::mount(self.source.as_ptr(), self.target.as_ptr(), none, flags, none.cast()) != 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        }
    }

    /// Writes `data` to `path` in one go, without allocating.
    unsafe fn write(path: &CStr, data: &[u8]) -> io::Result<()> {
        // SAFETY: `path` is NUL-terminated; `data` is valid for its length.
        unsafe {
            let fd = libc::open(path.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            let written = libc::write(fd, data.as_ptr().cast(), data.len());
            let result = if written == data.len() as isize {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            };
            libc::close(fd);
            result
        }
    }
}

impl Game {
    fn started(plan: &LaunchPlan, child: tokio::process::Child) -> Game {
        let pid = child.id().unwrap_or_default();
        tracing::info!(appid = plan.appid, pid, "game started");
        Game { child, pid }
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Waits until the game has ended, or until `stop` completes, which asks
    /// the game to close and kills it if it doesn't within a few seconds.
    pub async fn run(mut self, stop: impl Future<Output = ()>) -> io::Result<Ended> {
        let mut stop = std::pin::pin!(stop);
        let status = tokio::select! {
            status = self.child.wait() => status?,
            () = &mut stop => {
                self.terminate().await?;
                return Ok(Ended::Stopped);
            }
        };
        tracing::info!(pid = self.pid, %status, "game process ended");
        // Programs it started (a launcher's game, Wine's server) may still run.
        #[cfg(unix)]
        while group::alive(self.pid) {
            tokio::select! {
                () = tokio::time::sleep(GROUP_POLL) => {}
                () = &mut stop => {
                    group::signal(self.pid, group::Signal::Term);
                    self.wait_group(STOP_GRACE).await;
                    group::signal(self.pid, group::Signal::Kill);
                    return Ok(Ended::Stopped);
                }
            }
        }
        Ok(Ended::Exited(status))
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
            Wrapper::None,
            &dirs(tmp.path()),
        )
        .unwrap();
        assert_eq!(p.program, install.join("bin").join("game.sh").into_os_string());
        assert_eq!(p.args, ["-fullscreen"]);
        assert_eq!(p.cwd, install.join("bin"));
        assert_eq!(p.env, [("SteamAppId", "10".into()), ("SteamGameId", "10".into())]);
        assert_eq!((p.compat_data, p.compat_tool, p.make_executable), (None, None, None));

        let missing = plan(
            10,
            &install,
            &option("gone.sh", "", ""),
            Wrapper::None,
            &dirs(tmp.path()),
        );
        assert_eq!(missing, Err(LaunchError::MissingExecutable(install.join("gone.sh"))));
        let empty = plan(10, &install, &option("", "", ""), Wrapper::None, &dirs(tmp.path()));
        assert_eq!(empty, Err(LaunchError::NoLaunchOption));
    }

    /// Steam's manifests may leave the execute flag off the main program.
    #[cfg(unix)]
    #[tokio::test]
    async fn native_program_made_executable() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let install = tmp.path().join("Game");
        let exe = install.join("game.x86_64");
        std::fs::create_dir_all(&install).unwrap();
        std::fs::write(&exe, "#!/bin/sh\necho ran\n").unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o640)).unwrap();

        let p = plan(
            10,
            &install,
            &option("game.x86_64", "", ""),
            Wrapper::None,
            &dirs(tmp.path()),
        )
        .unwrap();
        assert_eq!(p.make_executable.as_ref(), Some(&exe));
        let log = tmp.path().join("10.log");
        let ended = spawn(&p, &log).unwrap().run(std::future::pending()).await.unwrap();
        assert!(matches!(ended, Ended::Exited(status) if status.success()));
        assert_eq!(exe.metadata().unwrap().permissions().mode() & 0o777, 0o750);
        assert!(std::fs::read_to_string(&log).unwrap().contains("ran"));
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
        let p = plan(
            10,
            &install,
            &option(r"bin\Game.exe", "-dx11", ""),
            Wrapper::Proton(&tool),
            &d,
        )
        .unwrap();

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
        assert!(!p.windows_32bit);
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
    fn native_in_runtime_plan() {
        let tmp = tempfile::tempdir().unwrap();
        proton(tmp.path(), true); // installs the sniper runtime too
        let runtime = compat::find_runtime_in(&[tmp.path().join("Steam")], &[], "SteamLinuxRuntime_sniper").unwrap();
        let install = tmp.path().join("library/steamapps/common/Game");
        touch(&install.join("game.sh"), true);
        let d = dirs(tmp.path());
        let p = plan(
            10,
            &install,
            &option("game.sh", "-x", ""),
            Wrapper::Runtime(&runtime),
            &d,
        )
        .unwrap();

        assert_eq!(p.program, runtime.dir.join("_v2-entry-point").into_os_string());
        let args: Vec<OsString> = vec![
            "--verb=waitforexitandrun".into(),
            "--".into(),
            install.join("game.sh").into_os_string(),
            "-x".into(),
        ];
        assert_eq!(p.args, args);
        assert_eq!(p.compat_data, None);
        assert_eq!(p.compat_tool.as_deref(), Some("SteamLinuxRuntime_sniper"));
        let env = |key: &str| p.env.iter().find(|(k, _)| *k == key).map(|(_, v)| v.clone());
        assert_eq!(env("STEAM_COMPAT_INSTALL_PATH"), Some(install.into_os_string()));
        assert_eq!(env("STEAM_COMPAT_DATA_PATH"), None);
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
            Wrapper::Proton(&tool),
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
    fn tells_32bit_windows_programs() {
        let tmp = tempfile::tempdir().unwrap();
        let program = |machine: u16| {
            let mut bytes = vec![0u8; 0x80];
            bytes[0x3c..0x40].copy_from_slice(&0x40u32.to_le_bytes());
            bytes[0x40..0x44].copy_from_slice(b"PE\0\0");
            bytes[0x44..0x46].copy_from_slice(&machine.to_le_bytes());
            let path = tmp.path().join(format!("{machine:x}.exe"));
            std::fs::write(&path, bytes).unwrap();
            path
        };
        assert!(is_32bit_windows_program(&program(0x14c)));
        assert!(!is_32bit_windows_program(&program(0x8664)));
        std::fs::write(tmp.path().join("short.exe"), b"MZ").unwrap();
        assert!(!is_32bit_windows_program(&tmp.path().join("short.exe")));
    }

    // macOS and Windows disks ignore case, so there the path as written is found as is.
    #[cfg(target_os = "linux")]
    #[test]
    fn finds_files_whatever_their_case() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("Bin/Win64")).unwrap();
        std::fs::write(tmp.path().join("Bin/Win64/AimLab_tb.exe"), b"").unwrap();
        assert_eq!(
            find_ignoring_case(tmp.path(), Path::new("bin/win64/aimlab_tb.exe")),
            tmp.path().join("Bin/Win64/AimLab_tb.exe")
        );
        // An exact match wins, and a missing name stays as written.
        std::fs::write(tmp.path().join("Bin/Win64/aimlab_tb.exe"), b"").unwrap();
        assert_eq!(
            find_ignoring_case(tmp.path(), Path::new("Bin/Win64/aimlab_tb.exe")),
            tmp.path().join("Bin/Win64/aimlab_tb.exe")
        );
        assert_eq!(
            find_ignoring_case(tmp.path(), Path::new("bin/Missing/game.exe")),
            tmp.path().join("Bin/Missing/game.exe")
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
            notes: Vec::new(),
            make_executable: None,
            steam_home: None,
            windows_32bit: false,
            custom: None,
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
        let ended = game.run(std::future::pending()).await.unwrap();
        assert!(matches!(ended, Ended::Exited(status) if status.success()));
        assert!(
            started.elapsed() >= Duration::from_millis(900),
            "waited for the background part"
        );
        let text = std::fs::read_to_string(&log).unwrap();
        assert!(text.contains("rusty-vapor: starting app 10"));
        assert!(text.contains("hello") && text.contains("bye"), "{text}");
        assert!(tmp.path().join("prefix").is_dir());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn game_sees_its_own_steam_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let shim = tmp.path().join("libsteamclient.so");
        std::fs::write(&shim, b"").unwrap();
        let target = tmp.path().join("dot-steam");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("steam.pid"), "1").unwrap();
        let home = SteamHome::prepare_in(&tmp.path().join("client"), &target, &shim).unwrap();
        let t = target.display();
        let mut plan = script_plan(
            tmp.path(),
            &format!("readlink \"{t}/sdk64/steamclient.so\"; cat \"{t}/steam.pid\"; echo; id -u"),
        );
        plan.steam_home = Some(home);
        let log = tmp.path().join("10.log");
        let ended = spawn(&plan, &log).unwrap().run(std::future::pending()).await.unwrap();
        assert!(matches!(ended, Ended::Exited(status) if status.success()));
        let text = std::fs::read_to_string(&log).unwrap();
        // The real folder is unchanged either way.
        assert_eq!(std::fs::read_to_string(target.join("steam.pid")).unwrap(), "1");
        assert!(!target.join("sdk64").exists());
        if text.contains("could not give the game its own ~/.steam") {
            eprintln!("user namespaces aren't available here; skipping the rest:\n{text}");
            return;
        }
        // SAFETY: getuid always succeeds.
        let uid = unsafe { libc::getuid() };
        let expected = format!("{}\n{}\n{uid}\n", shim.display(), std::process::id());
        assert!(text.ends_with(&expected), "{text}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn launch_options_wrap_the_command_and_stay_out_of_the_log() {
        use crate::launch_line::{LaunchLine, parse};
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("10.log");
        // The wrapper reports its environment, then runs the rest as given.
        let wrapper = tmp.path().join("wrap.sh");
        std::fs::write(
            &wrapper,
            "#!/bin/sh\necho \"wrapped FOO=$FOO BASE=$BASE\"\nexec \"$@\"\n",
        )
        .unwrap();
        make_executable(&wrapper).unwrap();

        let mut plan = script_plan(tmp.path(), "echo \"ran with: $*\"");
        plan.args.push("game".into());
        plan.env.push(("BASE", "from-plan".into()));
        let line = format!("FOO=hunter2 '{}' %command% -x 'a b'", wrapper.display());
        plan.custom = Some(parse(&LaunchLine::new(line)).unwrap());

        let ended = spawn(&plan, &log).unwrap().run(std::future::pending()).await.unwrap();
        assert!(matches!(ended, Ended::Exited(status) if status.success()));
        let text = std::fs::read_to_string(&log).unwrap();
        // The wrapper ran first, with their variable and the plan's.
        assert!(text.contains("wrapped FOO=hunter2 BASE=from-plan"), "{text}");
        // Their suffix came after the game's own arguments; `sh -c` takes the
        // first of them ("game") as $0, so `$*` starts at the suffix.
        assert!(text.contains("ran with: -x a b"), "{text}");
        assert!(
            text.contains("with your launch options (words: 3, variables: 1; not shown)"),
            "{text}"
        );
        // The log shows no value or wrapper path from the line itself, apart
        // from the wrapper's own output above.
        let header: String = text.lines().filter(|l| l.starts_with("rusty-vapor:")).collect();
        assert!(!header.contains("hunter2") && !header.contains("wrap.sh"), "{header}");
        assert!(!format!("{plan:?}").contains("hunter2"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stop_ends_the_whole_group() {
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("10.log");
        let game = spawn(&script_plan(tmp.path(), "sleep 30 & sleep 30"), &log).unwrap();
        let pid = game.pid();
        let started = std::time::Instant::now();
        let ended = game.run(tokio::time::sleep(Duration::from_millis(300))).await.unwrap();
        assert_eq!(ended, Ended::Stopped);
        assert!(started.elapsed() < Duration::from_secs(5), "SIGTERM was enough");
        assert!(!group::alive(pid), "both sleeps are gone");
    }
}
