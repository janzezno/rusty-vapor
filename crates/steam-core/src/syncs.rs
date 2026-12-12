//! Steam Cloud syncs around play: before a game starts and after it exits.
//!
//! The client task owns a `Syncs`. Each sync runs as its own task over the
//! logged-on connection; the client waits on `Syncs::finished` and hands the
//! result to `Syncs::on_finished`, which says when a game may start. What
//! needs the player (a conflict, or a sync that failed) waits as a
//! [`CloudState`] until a [`CloudAnswer`] comes.
//!
//! Steam isn't told when a game starts or ends here: it refuses
//! [`cloud::launch_intent`] from rusty-vapor, so there is no warning that the
//! game is open on another machine either.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use steam_net::{Connection, cm};
use tokio::task::{self, JoinSet};

use crate::auto_cloud::Folder;
use crate::cloud::{self, Conflict, Ctx, Outcome, Platform, Side};
use crate::launch::LaunchOption;

/// The file, in rusty-vapor's data folder, that keeps [`cloud::client_id`].
const CLIENT_ID_FILE: &str = "cloud-client-id";

/// Where a game's Steam Cloud sync stands. Games not listed have nothing
/// syncing or waiting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloudState {
    /// Files are being synced, before the game starts (`launching`) or
    /// after it exited.
    Syncing {
        /// The game starts once the sync is done.
        launching: bool,
    },
    /// Files changed both here and in the cloud since the last sync. Nothing
    /// was changed; the player picks which copy to keep.
    Conflict {
        /// The files, as each side has them.
        files: Vec<Conflict>,
        /// A launch waits on the choice.
        launching: bool,
    },
    /// The sync failed. Before a launch the game waits; after an exit the
    /// changes stay here until a sync goes through.
    Failed {
        /// Why, for the player.
        error: String,
        /// A launch waits on the answer.
        launching: bool,
    },
}

impl CloudState {
    /// Whether the player has to answer before anything goes on. A failed
    /// sync after the game exited only asks to be retried.
    pub fn asks(&self) -> bool {
        match self {
            CloudState::Syncing { .. } => false,
            CloudState::Conflict { .. } => true,
            CloudState::Failed { launching, .. } => *launching,
        }
    }
}

/// What the player answers to a [`CloudState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloudAnswer {
    /// Settle a conflict in favour of this side and sync again; a waiting
    /// launch goes on after.
    Keep(Side),
    /// Start the game without the sync that failed.
    PlayAnyway,
    /// Sync again.
    Retry,
    /// Drop the question and any launch waiting on it. The next sync finds
    /// the same files again.
    Dismiss,
}

/// The session a sync talks to Steam through.
#[derive(Clone)]
pub(crate) struct Link {
    /// The logged-on connection.
    pub conn: Connection,
    /// For file bodies.
    pub http: cm::HttpClient,
    /// The client's Steam cell id.
    pub cell_id: u32,
    /// The name other machines see for this one, with its uploads.
    pub machine_name: String,
}

/// Which of a game's files a sync covers, for how it runs here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Target {
    /// The platform the game runs as.
    pub platform: Platform,
    /// Whether it saves through the shim's `ISteamRemoteStorage`.
    pub api_files: bool,
    /// Where its Auto-Cloud files are.
    pub auto_cloud: Vec<Folder>,
}

/// One sync to run, and what follows it.
#[derive(Debug, Clone)]
struct Job {
    target: Arc<Target>,
    /// The game starts with this once synced; `None` for a sync after it exited.
    launch: Option<LaunchOption>,
    /// The side conflicts are settled in favour of.
    choice: Option<Side>,
}

/// How a sync task ended, short of an error.
#[derive(Debug)]
pub(crate) enum Done {
    Synced,
    Conflicts(Vec<Conflict>),
}

/// A finished sync task: the app, and how it went (errors as text for the player).
pub(crate) type Finished = (u32, Result<Done, String>);

pub(crate) struct Syncs {
    states: HashMap<u32, CloudState>,
    /// What each question carries on with once answered.
    waiting: HashMap<u32, Job>,
    /// Syncs in flight, by app.
    running: HashMap<u32, Job>,
    tasks: JoinSet<(u32, Result<Done, cloud::Error>)>,
    /// The app each task in `tasks` syncs, for a task that panics.
    task_apps: HashMap<task::Id, u32>,
    /// `<data>/userdata`; `None` without a data folder, and then nothing syncs.
    userdata: Option<PathBuf>,
    /// This install's [`cloud::client_id`]; `None` if it can't be kept, and
    /// then nothing syncs.
    client_id: Option<u64>,
}

impl Syncs {
    /// Reads this install's cloud id, making it on first use. Blocks.
    pub fn load() -> Syncs {
        let data = crate::dirs::app_data_dir();
        let client_id = data
            .as_deref()
            .and_then(|d| match cloud::client_id(&d.join(CLIENT_ID_FILE)) {
                Ok(id) => Some(id),
                Err(err) => {
                    tracing::warn!(%err, "can't keep this computer's Steam Cloud id; Cloud files won't sync");
                    None
                }
            });
        Syncs::new(data.map(|d| d.join("userdata")), client_id)
    }

    fn new(userdata: Option<PathBuf>, client_id: Option<u64>) -> Syncs {
        Syncs {
            states: HashMap::new(),
            waiting: HashMap::new(),
            running: HashMap::new(),
            tasks: JoinSet::new(),
            task_apps: HashMap::new(),
            userdata,
            client_id,
        }
    }

    pub fn states(&self) -> Arc<HashMap<u32, CloudState>> {
        Arc::new(self.states.clone())
    }

    /// Whether syncs can run here at all.
    pub fn enabled(&self) -> bool {
        self.userdata.is_some() && self.client_id.is_some()
    }

    /// Whether a sync of `appid` is in flight.
    pub fn is_syncing(&self, appid: u32) -> bool {
        self.running.contains_key(&appid)
    }

    /// Whether any sync is in flight.
    pub fn any_syncing(&self) -> bool {
        !self.running.is_empty()
    }

    /// Syncs `appid` before it starts with `option`. Any question it had is
    /// dropped. If a sync of it is already in flight, the game starts once
    /// that one is done instead; a launch already waiting on it is kept.
    pub fn before_launch(&mut self, appid: u32, option: LaunchOption, target: Target, link: &Link) {
        let Some(option) = self.queue_launch(appid, option) else {
            return;
        };
        let job = Job {
            target: Arc::new(target),
            launch: Some(option),
            choice: None,
        };
        self.start(appid, job, link);
    }

    /// Hands `option` to the sync of `appid` in flight, if there is one, and
    /// gives it back otherwise.
    fn queue_launch(&mut self, appid: u32, option: LaunchOption) -> Option<LaunchOption> {
        let Some(running) = self.running.get_mut(&appid) else {
            return Some(option);
        };
        running.launch.get_or_insert(option);
        self.states.insert(appid, CloudState::Syncing { launching: true });
        None
    }

    /// Syncs `appid` after it exited. Any question it had is dropped.
    pub fn after_exit(&mut self, appid: u32, target: Target, link: &Link) {
        let job = Job {
            target: Arc::new(target),
            launch: None,
            choice: None,
        };
        self.start(appid, job, link);
    }

    fn start(&mut self, appid: u32, job: Job, link: &Link) {
        let (Some(userdata), Some(client_id)) = (&self.userdata, self.client_id) else {
            return;
        };
        if self.is_syncing(appid) {
            return;
        }
        // Steam keeps a user's files by the low 32 bits of the SteamID, as
        // the shim does.
        let account_id = link.conn.steamid().0 as u32;
        let app_dir = userdata.join(account_id.to_string()).join(appid.to_string());
        let link = link.clone();
        let run = job.clone();
        let handle = self.tasks.spawn(async move {
            let ctx = Ctx {
                conn: &link.conn,
                http: &link.http,
                appid,
                app_dir: &app_dir,
                platform: run.target.platform,
                api_files: run.target.api_files,
                auto_cloud: &run.target.auto_cloud,
                launching: run.launch.is_some(),
                client_id,
                machine_name: &link.machine_name,
                cell_id: link.cell_id,
            };
            (appid, sync(&ctx, &run).await)
        });
        self.waiting.remove(&appid);
        self.task_apps.insert(handle.id(), appid);
        self.running.insert(appid, job.clone());
        self.states.insert(
            appid,
            CloudState::Syncing {
                launching: job.launch.is_some(),
            },
        );
    }

    /// Waits for a sync to end. Never returns while none is in flight.
    pub async fn finished(&mut self) -> Finished {
        loop {
            let (id, result) = match self.tasks.join_next_with_id().await {
                Some(Ok((id, (_, result)))) => (id, result.map_err(|err| err.to_string())),
                Some(Err(err)) => {
                    tracing::warn!(%err, "Steam Cloud sync task failed");
                    (err.id(), Err("The sync stopped before it finished.".to_owned()))
                }
                None => std::future::pending().await,
            };
            if let Some(appid) = self.task_apps.remove(&id) {
                return (appid, result);
            }
        }
    }

    /// Takes in how a sync ended. Returns the launch option to start the
    /// game with now, if it waited on this sync and nothing stands in the way.
    pub fn on_finished(&mut self, (appid, result): Finished) -> Option<LaunchOption> {
        let job = self.running.remove(&appid)?;
        let launching = job.launch.is_some();
        let state = match result {
            Ok(Done::Synced) => {
                self.states.remove(&appid);
                return job.launch;
            }
            Ok(Done::Conflicts(files)) => CloudState::Conflict { files, launching },
            Err(error) => {
                tracing::warn!(appid, %error, "Steam Cloud sync failed");
                CloudState::Failed { error, launching }
            }
        };
        self.states.insert(appid, state);
        self.waiting.insert(appid, job);
        None
    }

    /// Carries out the player's answer for `appid`; `link` is `None`
    /// offline, where only starting the game or dropping the question can
    /// be done. Returns the launch option to start the game with now, if any.
    pub fn answer(&mut self, appid: u32, answer: CloudAnswer, link: Option<&Link>) -> Option<LaunchOption> {
        if self.is_syncing(appid) {
            return None;
        }
        let Some(mut job) = self.waiting.remove(&appid) else {
            self.states.remove(&appid);
            return None;
        };
        match answer {
            CloudAnswer::Dismiss => {
                self.states.remove(&appid);
                return None;
            }
            CloudAnswer::PlayAnyway => {
                self.states.remove(&appid);
                return job.launch;
            }
            CloudAnswer::Keep(side) => job.choice = Some(side),
            CloudAnswer::Retry => {}
        }
        match link {
            Some(link) => self.start(appid, job, link),
            None => {
                let launching = job.launch.is_some();
                self.waiting.insert(appid, job);
                self.states.insert(
                    appid,
                    CloudState::Failed {
                        error: "Connect to Steam to sync, then try again.".into(),
                        launching,
                    },
                );
            }
        }
        None
    }

    /// The session ended: syncs in flight are stopped and wait as failed,
    /// to be retried or, before a launch, skipped.
    pub fn connection_lost(&mut self) {
        self.tasks.abort_all();
        self.tasks.detach_all();
        self.task_apps.clear();
        for (appid, job) in self.running.drain() {
            let launching = job.launch.is_some();
            self.states.insert(
                appid,
                CloudState::Failed {
                    error: "The connection to Steam was lost during the sync.".into(),
                    launching,
                },
            );
            self.waiting.insert(appid, job);
        }
    }

    /// The player signed out: every sync and question is dropped, as they
    /// were for that account.
    pub fn forget_all(&mut self) {
        self.tasks.abort_all();
        self.tasks.detach_all();
        self.task_apps.clear();
        self.running.clear();
        self.waiting.clear();
        self.states.clear();
    }
}

/// One sync, its outcome without the report.
async fn sync(ctx: &Ctx<'_>, job: &Job) -> Result<Done, cloud::Error> {
    Ok(match cloud::sync(ctx, job.choice).await? {
        Outcome::Synced(_) => Done::Synced,
        Outcome::Conflicts(files) => Done::Conflicts(files),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn option() -> LaunchOption {
        LaunchOption {
            executable: "game".into(),
            arguments: String::new(),
            workingdir: String::new(),
            description: String::new(),
            kind: "default".into(),
            oslist: "linux".into(),
            arch: 0,
        }
    }

    /// `Syncs` with a sync of app 10 in flight, without a network: the task
    /// never runs, and results are handed in through `on_finished`.
    fn in_flight(launch: bool) -> Syncs {
        let mut syncs = Syncs::new(Some(PathBuf::from("/nowhere")), Some(1));
        let job = Job {
            target: Arc::new(Target {
                platform: Platform::Linux,
                api_files: true,
                auto_cloud: Vec::new(),
            }),
            launch: launch.then(option),
            choice: None,
        };
        syncs.running.insert(10, job);
        syncs.states.insert(10, CloudState::Syncing { launching: launch });
        syncs
    }

    fn conflict() -> Vec<Conflict> {
        vec![Conflict {
            local: None,
            cloud: None,
        }]
    }

    #[test]
    fn a_launch_goes_on_once_synced() {
        let mut syncs = in_flight(true);
        assert!(syncs.is_syncing(10));
        assert_eq!(syncs.on_finished((10, Ok(Done::Synced))), Some(option()));
        assert!(syncs.states().is_empty());
        assert!(!syncs.any_syncing());
    }

    #[test]
    fn an_exit_sync_starts_nothing() {
        let mut syncs = in_flight(false);
        assert_eq!(syncs.on_finished((10, Ok(Done::Synced))), None);
        assert!(syncs.states().is_empty());
    }

    #[test]
    fn a_launch_during_an_exit_sync_waits_for_it() {
        let mut syncs = in_flight(false);
        assert_eq!(syncs.queue_launch(10, option()), None);
        assert_eq!(syncs.states()[&10], CloudState::Syncing { launching: true });
        assert_eq!(syncs.on_finished((10, Ok(Done::Synced))), Some(option()));
    }

    #[test]
    fn a_second_launch_keeps_the_first() {
        let mut syncs = in_flight(true);
        let mut other = option();
        other.arguments = "-other".into();
        assert_eq!(syncs.queue_launch(10, other), None);
        assert_eq!(syncs.on_finished((10, Ok(Done::Synced))), Some(option()));
    }

    #[test]
    fn a_launch_with_nothing_in_flight_is_given_back() {
        let mut syncs = Syncs::new(Some(PathBuf::from("/nowhere")), Some(1));
        assert_eq!(syncs.queue_launch(10, option()), Some(option()));
        assert!(syncs.states().is_empty());
    }

    #[test]
    fn a_conflict_waits_for_the_player() {
        let mut syncs = in_flight(true);
        assert_eq!(syncs.on_finished((10, Ok(Done::Conflicts(conflict())))), None);
        let state = syncs.states()[&10].clone();
        assert_eq!(
            state,
            CloudState::Conflict {
                files: conflict(),
                launching: true
            }
        );
        assert!(state.asks());

        // Offline, a side can't be carried out: it waits to be retried.
        assert_eq!(syncs.answer(10, CloudAnswer::Keep(Side::Local), None), None);
        assert!(matches!(
            syncs.states()[&10],
            CloudState::Failed { launching: true, .. }
        ));
        assert_eq!(syncs.waiting[&10].choice, Some(Side::Local));
        // Starting without it still works.
        assert_eq!(syncs.answer(10, CloudAnswer::PlayAnyway, None), Some(option()));
        assert!(syncs.states().is_empty());
    }

    #[test]
    fn dismissing_calls_the_launch_off() {
        let mut syncs = in_flight(true);
        syncs.on_finished((10, Err("no".into())));
        assert_eq!(syncs.answer(10, CloudAnswer::Dismiss, None), None);
        assert!(syncs.states().is_empty());
        assert!(syncs.waiting.is_empty());
        // A second answer has nothing to act on.
        assert_eq!(syncs.answer(10, CloudAnswer::PlayAnyway, None), None);
    }

    #[test]
    fn a_failed_exit_sync_only_asks_for_a_retry() {
        let mut syncs = in_flight(false);
        syncs.on_finished((10, Err("no".into())));
        let state = syncs.states()[&10].clone();
        assert!(!state.asks());
        assert_eq!(syncs.answer(10, CloudAnswer::PlayAnyway, None), None);
    }

    #[test]
    fn a_lost_connection_fails_what_was_in_flight() {
        let mut syncs = in_flight(true);
        syncs.connection_lost();
        assert!(!syncs.any_syncing());
        assert!(matches!(
            syncs.states()[&10],
            CloudState::Failed { launching: true, .. }
        ));
        assert_eq!(syncs.answer(10, CloudAnswer::PlayAnyway, None), Some(option()));
    }

    #[test]
    fn signing_out_forgets_everything() {
        let mut syncs = in_flight(true);
        syncs.forget_all();
        assert!(syncs.states().is_empty());
        assert!(!syncs.any_syncing());
        assert_eq!(syncs.answer(10, CloudAnswer::PlayAnyway, None), None);
    }
}
