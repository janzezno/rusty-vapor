//! Games started from the library, and what Steam is told is being played.
//!
//! The client task owns a `Games`. Each started game is watched by its own
//! task, which reports back through a channel when the game has ended. Games
//! keep running through sign-outs and lost connections; when the client is
//! online again it tells Steam about them again.

use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use steam_proto::CMsgClientGamesPlayed;
use steam_proto::c_msg_client_games_played::GamePlayed;
use tokio::sync::{mpsc, oneshot};

use crate::compat::{self, CompatTool};
use crate::depots::Platform;
use crate::favourites::{self, Favourites};
use crate::game_settings::{GameSettings, StartOption};
use crate::installs::{InstalledApp, LibraryFolder};
use crate::launch::LaunchOption;
use crate::launch_line::{self, LaunchLine};
use crate::library::OwnedApp;
use crate::played::{self, LastPlayed};
use crate::runner::{self, Ended, RunDirs, Wrapper};
use crate::steam_home::SteamHome;

/// A game that ends sooner than this after starting is reported as failing.
const QUICK_EXIT: Duration = Duration::from_secs(10);

/// What the UI shows for a game that was started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GameState {
    Running,
    /// Asked to close.
    Stopping,
    /// Couldn't start, or closed right after starting. A short note for the
    /// row, and the details.
    Failed {
        note: String,
        details: String,
    },
}

/// What the UI needs to offer launching.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchInfo {
    /// Names of the Proton builds found, the default first. Empty except on Linux.
    pub compat_tools: Vec<String>,
    /// The Proton build picked for each game; games not listed use the default.
    pub compat_choices: HashMap<u32, String>,
    /// The launch options typed for each game; games not listed have none.
    pub launch_lines: HashMap<u32, LaunchLine>,
    /// The way to start each game that Play uses; games not listed use the first.
    pub start_options: HashMap<u32, StartOption>,
    /// Installed games that ship the Steamworks API and so need a Steam client.
    pub steamworks: HashSet<u32>,
    /// Whether games get rusty-vapor's steamclient shim, which stands in for one.
    pub has_shim: bool,
}

/// What games are told about the account, through the shim.
#[derive(Clone, Default)]
pub struct Account {
    /// The connection while signed in, for games' requests to Steam.
    pub conn: Option<steam_net::Connection>,
    /// 0 if not known.
    pub steamid: u64,
    pub persona_name: String,
    /// Two-letter code, or empty.
    pub country: String,
    pub logged_on: bool,
    pub apps: Arc<Vec<OwnedApp>>,
    /// Fully installed apps: app id, folder, build id.
    pub installed: Arc<Vec<(u32, PathBuf, u32)>>,
}

pub(crate) struct Games {
    states: HashMap<u32, GameState>,
    running: HashMap<u32, Running>,
    ended_tx: mpsc::UnboundedSender<(u32, std::io::Result<Ended>)>,
    ended_rx: mpsc::UnboundedReceiver<(u32, std::io::Result<Ended>)>,
    tools: Vec<CompatTool>,
    settings: GameSettings,
    steamworks: HashSet<u32>,
    /// When each game was last started; saved in `data`.
    played: LastPlayed,
    /// The games marked as favourites; saved in `data`.
    favourites: Favourites,
    /// rusty-vapor's data folder, for Wine prefixes and logs.
    data: Option<PathBuf>,
    /// The steamclient shim games load, if it was built.
    shim: Option<PathBuf>,
    /// Where the shim finds rusty-vapor; started by [`Games::start_ipc`].
    #[cfg(target_os = "linux")]
    ipc: Option<crate::ipc::Ipc>,
}

struct Running {
    pid: u32,
    started: Instant,
    log: PathBuf,
    /// Taken when the game is asked to stop.
    stop: Option<oneshot::Sender<()>>,
    /// Its token for the shim, if it got one.
    token: Option<String>,
}

impl Games {
    /// Reads the saved Proton choices and looks for Proton. Blocks.
    pub fn load() -> Games {
        let (ended_tx, ended_rx) = mpsc::unbounded_channel();
        let data = crate::dirs::app_data_dir();
        Games {
            states: HashMap::new(),
            running: HashMap::new(),
            ended_tx,
            ended_rx,
            tools: compat::detect(),
            settings: GameSettings::load(),
            steamworks: HashSet::new(),
            played: data
                .as_deref()
                .map(|d| LastPlayed::load_from(&d.join(played::FILE_NAME)))
                .unwrap_or_default(),
            favourites: data
                .as_deref()
                .map(|d| Favourites::load_from(&d.join(favourites::FILE_NAME)))
                .unwrap_or_default(),
            data,
            shim: crate::steam_home::find_shim(),
            #[cfg(target_os = "linux")]
            ipc: None,
        }
    }

    /// Opens the socket the shim talks to, if there is a shim. Call within a
    /// tokio runtime. Without both, Steamworks games still need a Steam client.
    pub fn start_ipc(&mut self) {
        let Some(shim) = &self.shim else {
            tracing::info!(
                "no steamclient shim next to the program (build the workspace to get one); \
                 Steamworks games will need a Steam client running"
            );
            return;
        };
        tracing::info!(shim = %shim.display(), "found the steamclient shim");
        #[cfg(target_os = "linux")]
        if let Some(data) = &self.data {
            match crate::ipc::Ipc::start(data.join("run").join("ipc.sock"), data.join("userdata")) {
                Ok(ipc) => self.ipc = Some(ipc),
                Err(err) => tracing::warn!(%err, "can't listen for games; Steamworks games will need a Steam client"),
            }
        }
    }

    /// The socket games talk to, to keep up to date with the account.
    #[cfg(target_os = "linux")]
    pub fn ipc(&self) -> Option<&crate::ipc::Ipc> {
        self.ipc.as_ref()
    }

    /// Whether started games get the shim.
    pub fn has_shim(&self) -> bool {
        #[cfg(target_os = "linux")]
        return self.ipc.is_some();
        #[cfg(not(target_os = "linux"))]
        false
    }

    pub fn states(&self) -> Arc<HashMap<u32, GameState>> {
        Arc::new(self.states.clone())
    }

    pub fn info(&self) -> Arc<LaunchInfo> {
        Arc::new(LaunchInfo {
            compat_tools: self.tools.iter().map(|t| t.name.clone()).collect(),
            compat_choices: self
                .settings
                .tools()
                .map(|(appid, name)| (appid, name.to_owned()))
                .collect(),
            launch_lines: self
                .settings
                .launch_lines()
                .map(|(appid, line)| (appid, line.clone()))
                .collect(),
            start_options: self
                .settings
                .start_options()
                .map(|(appid, start)| (appid, start.clone()))
                .collect(),
            steamworks: self.steamworks.clone(),
            has_shim: self.has_shim(),
        })
    }

    /// When each game was last started, as Unix seconds.
    pub fn last_played(&self) -> Arc<HashMap<u32, u64>> {
        Arc::new(self.played.to_map())
    }

    /// The games marked as favourites.
    pub fn favourites(&self) -> Arc<HashSet<u32>> {
        Arc::new(self.favourites.to_set())
    }

    /// Marks or unmarks `appid` as a favourite, and saves that.
    pub async fn set_favourite(&mut self, appid: u32, favourite: bool) {
        if !self.favourites.set(appid, favourite) {
            return;
        }
        let Some(path) = self.data.as_deref().map(|d| d.join(favourites::FILE_NAME)) else {
            return;
        };
        let favourites = self.favourites.clone();
        let saved = tokio::task::spawn_blocking(move || favourites.save_to(&path))
            .await
            .expect("save task");
        if let Err(err) = saved {
            tracing::warn!(%err, "could not save the favourite games");
        }
    }

    pub fn any_running(&self) -> bool {
        !self.running.is_empty()
    }

    pub fn is_running(&self, appid: u32) -> bool {
        self.running.contains_key(&appid)
    }

    /// Whether `appid` keeps its Steam Cloud files through the shim's
    /// `ISteamRemoteStorage`, so they need syncing around play.
    pub fn uses_shim_storage(&self, appid: u32) -> bool {
        self.has_shim() && self.steamworks.contains(&appid)
    }

    /// Starts `appid` with `option`. `linux_runtime` is the Steam Linux
    /// Runtime its native Linux build asks for. `conn`, if signed in, is asked
    /// for the game's ownership ticket. Failures show in [`Games::states`].
    pub async fn launch(
        &mut self,
        appid: u32,
        option: LaunchOption,
        linux_runtime: Option<String>,
        library: LibraryFolder,
        app: InstalledApp,
        conn: Option<&steam_net::Connection>,
    ) {
        if self.is_running(appid) {
            return;
        }
        let settings = self.settings.clone();
        let data = self.data.clone();
        // The shim's socket and a token for this start, which brings the ticket.
        #[cfg(target_os = "linux")]
        let shim = match (&self.shim, &self.ipc, &data) {
            (Some(shim), Some(ipc), Some(data)) => {
                let steamid = conn.map_or(0, |c| c.steamid().0);
                let ticket = crate::tickets::for_launch(conn, &data.join("tickets"), appid, steamid).await;
                Some((shim.clone(), (ipc.path().to_path_buf(), ipc.register(appid, ticket))))
            }
            _ => None,
        };
        #[cfg(not(target_os = "linux"))]
        let _ = conn;
        #[cfg(not(target_os = "linux"))]
        let shim: Option<(PathBuf, (PathBuf, String))> = None;
        let token = shim.as_ref().map(|(_, (_, token))| token.clone());
        let planned = tokio::task::spawn_blocking(move || {
            let install_dir = library.install_path(&app.installdir).map_err(|e| e.to_string())?;
            let dirs = RunDirs {
                data: data.ok_or(runner::LaunchError::NoDataDir.to_string())?,
                library: library.root().to_path_buf(),
                steam_client: compat::official_client_root(),
            };
            let needs_compat = app.windows_build && Platform::current() != Platform::Windows;
            // Looked for again, so that a Proton installed meanwhile counts.
            let tools = if needs_compat { compat::detect() } else { Vec::new() };
            let mut notes = Vec::new();
            let runtime = match linux_runtime {
                Some(name) if !needs_compat && Platform::current() == Platform::Linux => {
                    let found = compat::find_runtime(&name);
                    if found.is_none() {
                        tracing::warn!(appid, runtime = %name, "runtime not installed, running the game directly");
                        notes.push(format!("{name} is not installed; running the game directly"));
                    }
                    found
                }
                _ => None,
            };
            let wrapper = if needs_compat {
                Wrapper::Proton(
                    settings
                        .tool_for(&tools, appid)
                        .ok_or(runner::LaunchError::NoCompatTool.to_string())?,
                )
            } else if let Some(runtime) = &runtime {
                Wrapper::Runtime(runtime)
            } else {
                Wrapper::None
            };
            let mut plan = runner::plan(appid, &install_dir, &option, wrapper, &dirs).map_err(|e| e.to_string())?;
            if let Some(line) = settings.launch_line(appid) {
                // The text of the line must not reach the message.
                let custom = launch_line::parse(line).map_err(|e| format!("Your launch options are not valid: {e}"))?;
                plan.custom = Some(custom);
            }
            if let Some((shim, (socket, token))) = shim {
                match SteamHome::prepare(&dirs.data, &shim) {
                    Ok(home) => {
                        plan.steam_home = Some(home);
                        plan.env.push((game_ipc::ENV_SOCKET, socket.into_os_string()));
                        plan.env.push((game_ipc::ENV_TOKEN, token.into()));
                        // Otherwise Proton gives a 32-bit game the official
                        // client's 32-bit library, which needs that client running.
                        if plan.windows_32bit && std::env::var_os("PROTON_USE_WOW64").is_none() {
                            plan.env.push(("PROTON_USE_WOW64", "1".into()));
                            notes.push(
                                "32-bit Windows game: Proton runs it in WoW64 mode, so it loads our steamclient".into(),
                            );
                        }
                    }
                    Err(err) => {
                        tracing::warn!(appid, %err, "could not set up ~/.steam for the game");
                        notes.push(format!("could not set up ~/.steam for the game: {err}"));
                    }
                }
            }
            plan.notes = notes;
            Ok::<_, String>((plan, dirs.log(appid), needs_compat.then_some(tools)))
        })
        .await
        .expect("launch task");

        let (plan, log, tools) = match planned {
            Ok(planned) => planned,
            Err(error) => {
                tracing::warn!(appid, %error, "can't launch");
                self.forget_token(token.as_deref());
                self.fail(appid, "Can't start", error);
                return;
            }
        };
        if let Some(tools) = tools {
            self.tools = tools;
        }
        let game = match runner::spawn(&plan, &log) {
            Ok(game) => game,
            Err(err) => {
                tracing::warn!(appid, %err, "could not start game");
                self.forget_token(token.as_deref());
                // Only a missing or non-executable program can be the wrapper's;
                // its name stays out of the message.
                let wrapped = plan.custom.as_ref().is_some_and(|c| !c.prefix.is_empty());
                let mut details = format!("Could not start {:?}: {err}", plan.program);
                if wrapped && matches!(err.kind(), ErrorKind::NotFound | ErrorKind::PermissionDenied) {
                    details.push_str(". If that is not the game, check the program in your launch options.");
                }
                self.fail(appid, "Can't start", details);
                return;
            }
        };
        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        self.running.insert(
            appid,
            Running {
                pid: game.pid(),
                started: Instant::now(),
                log,
                stop: Some(stop_tx),
                token,
            },
        );
        self.states.insert(appid, GameState::Running);
        self.record_played(appid).await;
        let ended = self.ended_tx.clone();
        tokio::spawn(async move {
            // Only an explicit stop ends the game, not the sender going away.
            let stop = async {
                if stop_rx.await.is_err() {
                    std::future::pending::<()>().await;
                }
            };
            let result = game.run(stop).await;
            let _ = ended.send((appid, result));
        });
    }

    /// Asks `appid` to close.
    pub fn stop(&mut self, appid: u32) {
        if let Some(stop) = self.running.get_mut(&appid).and_then(|r| r.stop.take()) {
            let _ = stop.send(());
            self.states.insert(appid, GameState::Stopping);
        }
    }

    /// Waits for a game to end, and updates the states. Returns its app id.
    pub async fn ended(&mut self) -> u32 {
        let (appid, result) = self.ended_rx.recv().await.expect("Games holds a sender");
        let Some(running) = self.running.remove(&appid) else {
            return appid;
        };
        self.forget_token(running.token.as_deref());
        let log = running.log.display();
        match result {
            Ok(Ended::Exited(status)) if running.started.elapsed() < QUICK_EXIT => {
                tracing::warn!(appid, %status, "game closed right after starting");
                let mut details = format!("The game closed right after starting ({status}).");
                if self.steamworks.contains(&appid) && !self.has_shim() {
                    details.push_str(" It uses Steamworks, which needs a Steam client running.");
                }
                details.push_str(&format!(" Its output is in {log}"));
                self.fail(appid, "Closed at once", details);
            }
            Ok(_) => {
                self.states.remove(&appid);
            }
            Err(err) => {
                tracing::warn!(appid, %err, "lost track of game");
                self.fail(
                    appid,
                    "Error",
                    format!("Lost track of the game: {err}. Its output is in {log}"),
                );
            }
        }
        appid
    }

    /// Notes that `appid` started now, and saves that.
    async fn record_played(&mut self, appid: u32) {
        self.played.record(appid, played::now());
        let Some(path) = self.data.as_deref().map(|d| d.join(played::FILE_NAME)) else {
            return;
        };
        let played = self.played.clone();
        let saved = tokio::task::spawn_blocking(move || played.save_to(&path))
            .await
            .expect("save task");
        if let Err(err) = saved {
            tracing::warn!(%err, "could not save when the game was last played");
        }
    }

    fn forget_token(&self, token: Option<&str>) {
        #[cfg(target_os = "linux")]
        if let (Some(ipc), Some(token)) = (&self.ipc, token) {
            ipc.forget(token);
        }
        #[cfg(not(target_os = "linux"))]
        let _ = token;
    }

    /// Shows `appid` as failed to start, with a short `note` and the `details` behind it.
    pub(crate) fn fail(&mut self, appid: u32, note: &str, details: String) {
        self.states.insert(
            appid,
            GameState::Failed {
                note: note.to_owned(),
                details,
            },
        );
    }

    /// Picks the Proton build for `appid` (`None`: the default) and saves the choice.
    pub async fn set_compat_tool(&mut self, appid: u32, tool: Option<String>) {
        self.settings.set_tool(appid, tool);
        self.save_settings("Proton choice").await;
    }

    /// Sets the launch options of `appid` (a blank line removes them) and saves them.
    pub async fn set_launch_line(&mut self, appid: u32, line: LaunchLine) {
        self.settings.set_launch_line(appid, line);
        self.save_settings("launch options").await;
    }

    /// Sets which launch option Play uses for `appid` (`None`: the first) and saves it.
    pub async fn set_start_option(&mut self, appid: u32, option: Option<&LaunchOption>) {
        self.settings.set_start_option(appid, option.map(StartOption::from));
        self.save_settings("way to start").await;
    }

    async fn save_settings(&self, what: &str) {
        let settings = self.settings.clone();
        let saved = tokio::task::spawn_blocking(move || settings.save())
            .await
            .expect("save task");
        if let Err(err) = saved {
            tracing::warn!(%err, "could not save the {what}");
        }
    }

    /// Looks through the given installs for the Steamworks API.
    pub async fn check_steamworks(&mut self, installs: Vec<(u32, PathBuf)>) {
        let found = tokio::task::spawn_blocking(move || {
            installs
                .into_iter()
                .map(|(appid, dir)| (appid, runner::uses_steamworks(&dir)))
                .collect::<Vec<_>>()
        })
        .await
        .expect("scan task");
        for (appid, uses) in found {
            if uses {
                self.steamworks.insert(appid);
            } else {
                self.steamworks.remove(&appid);
            }
        }
    }

    /// What to tell Steam is being played.
    pub fn games_played(&self) -> CMsgClientGamesPlayed {
        let mut appids: Vec<(&u32, &Running)> = self.running.iter().collect();
        appids.sort_by_key(|(appid, _)| **appid);
        CMsgClientGamesPlayed {
            games_played: appids
                .into_iter()
                .map(|(&appid, running)| GamePlayed {
                    game_id: Some(u64::from(appid)),
                    process_id: Some(running.pid),
                    ..Default::default()
                })
                .collect(),
            client_os_type: Some(steam_auth::OS_TYPE as u32),
            ..Default::default()
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// `Games` with its data in `root`, and a library there with one game
    /// whose program is the shell script `script`.
    fn setup(root: &std::path::Path, script: &str) -> (Games, LibraryFolder, InstalledApp, LaunchOption) {
        use std::os::unix::fs::PermissionsExt;
        let library = LibraryFolder::new(root.join("library"));
        let app = InstalledApp {
            appid: 10,
            name: "Test".into(),
            installdir: "Test".into(),
            buildid: 1,
            complete: true,
            depots: vec![],
            size_on_disk: 0,
            windows_build: false,
            last_updated: 0,
        };
        let dir = library.install_path("Test").unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("run.sh");
        std::fs::write(&exe, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        let option = LaunchOption {
            executable: "run.sh".into(),
            arguments: String::new(),
            workingdir: String::new(),
            description: String::new(),
            kind: "default".into(),
            oslist: "linux".into(),
            arch: 0,
        };
        let (ended_tx, ended_rx) = mpsc::unbounded_channel();
        let games = Games {
            states: HashMap::new(),
            running: HashMap::new(),
            ended_tx,
            ended_rx,
            tools: Vec::new(),
            settings: GameSettings::default(),
            steamworks: HashSet::new(),
            played: LastPlayed::default(),
            favourites: Favourites::default(),
            data: Some(root.join("data")),
            shim: None,
            #[cfg(target_os = "linux")]
            ipc: None,
        };
        (games, library, app, option)
    }

    #[tokio::test]
    async fn quick_exit_is_reported() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut games, library, app, option) = setup(tmp.path(), "echo started; sleep 0.3");
        games.launch(10, option, None, library, app, None).await;
        assert_eq!(games.states().get(&10), Some(&GameState::Running));
        let played = games.games_played();
        assert_eq!(played.games_played.len(), 1);
        assert_eq!(played.games_played[0].game_id, Some(10));
        assert!(played.games_played[0].process_id.is_some_and(|pid| pid > 0));

        assert_eq!(games.ended().await, 10);
        assert!(!games.any_running());
        assert!(games.games_played().games_played.is_empty());
        let Some(GameState::Failed { note, details }) = games.states().get(&10).cloned() else {
            panic!("closed at once: {:?}", games.states());
        };
        assert_eq!(note, "Closed at once");
        assert!(details.contains("data/logs/10.log"), "{details}");
        let log = std::fs::read_to_string(tmp.path().join("data/logs/10.log")).unwrap();
        assert!(log.contains("started"));
    }

    #[tokio::test]
    async fn stop_clears_the_state() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut games, library, app, option) = setup(tmp.path(), "sleep 30");
        games
            .launch(10, option.clone(), None, library.clone(), app.clone(), None)
            .await;
        // Starting it again while it runs does nothing.
        games.launch(10, option, None, library, app, None).await;
        assert_eq!(games.running.len(), 1);

        games.stop(10);
        assert_eq!(games.states().get(&10), Some(&GameState::Stopping));
        assert_eq!(games.ended().await, 10);
        assert!(games.states().is_empty());
    }

    #[tokio::test]
    async fn a_start_is_recorded_on_disk() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut games, library, app, option) = setup(tmp.path(), "sleep 30");
        let before = played::now();
        games.launch(10, option, None, library, app, None).await;
        let when = games.last_played()[&10];
        assert!(when >= before && when <= played::now());
        let saved = LastPlayed::load_from(&tmp.path().join("data").join(played::FILE_NAME));
        assert_eq!(saved.get(10), Some(when));

        games.stop(10);
        games.ended().await;
    }

    #[tokio::test]
    async fn missing_program_fails_to_start() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut games, library, app, mut option) = setup(tmp.path(), "");
        option.executable = "gone.sh".into();
        games.launch(10, option, None, library, app, None).await;
        assert!(!games.any_running());
        assert!(games.last_played().is_empty());
        assert!(matches!(
            games.states().get(&10),
            Some(GameState::Failed { note, details }) if note == "Can't start" && details.contains("gone.sh")
        ));
    }

    #[tokio::test]
    async fn bad_launch_options_stop_the_start_without_quoting_them() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut games, library, app, option) = setup(tmp.path(), "sleep 30");
        games
            .settings
            .set_launch_line(10, LaunchLine::new("TOKEN=hunter2 \"oops"));
        games.launch(10, option, None, library, app, None).await;
        assert!(!games.any_running());
        let Some(GameState::Failed { note, details }) = games.states().get(&10).cloned() else {
            panic!("{:?}", games.states());
        };
        assert_eq!(note, "Can't start");
        assert!(
            details.contains("unclosed quote") && !details.contains("hunter2"),
            "{details}"
        );
    }

    #[tokio::test]
    async fn a_missing_wrapper_is_reported_without_its_name() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut games, library, app, option) = setup(tmp.path(), "sleep 30");
        games
            .settings
            .set_launch_line(10, LaunchLine::new("no-such-wrapper-xyz %command%"));
        games.launch(10, option, None, library, app, None).await;
        let Some(GameState::Failed { details, .. }) = games.states().get(&10).cloned() else {
            panic!("{:?}", games.states());
        };
        assert!(
            details.contains("your launch options") && !details.contains("no-such-wrapper"),
            "{details}"
        );
    }
}
