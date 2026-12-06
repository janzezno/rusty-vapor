//! Installing, updating and uninstalling apps, one at a time from a queue.
//!
//! The client task owns an `Installer`. A running install is a spawned task
//! holding a clone of the CM connection; stopping it (pause, sign-out, lost
//! connection) is safe at any point because progress is kept on disk (see
//! [`crate::installs`]) and the next run carries on from there.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use steam_content::{CdnClient, Manifest, cdn, install, keys};
use steam_net::Connection;

use crate::cache::LibraryCache;
use crate::depots::{self, Platform, Selection};
use crate::installs::{DepotProgress, InstalledApp, InstalledDepot, LibraryFolder, Progress};
use crate::library;

/// What the UI shows for an app that is (being) installed.
#[derive(Debug, Clone, PartialEq)]
pub enum InstallState {
    Installed {
        update_available: bool,
        /// The Windows build, installed on another OS.
        windows_build: bool,
    },
    /// Waiting for its turn, or for a connection.
    Queued,
    /// Fetching app info, keys and manifests.
    Preparing,
    Downloading {
        /// Bytes written so far and in all, uncompressed.
        done: u64,
        total: u64,
        /// Recent speed in bytes per second.
        rate: u64,
    },
    /// Stopped before it finished; installing again resumes it.
    Paused(String),
    Failed(String),
}

/// How often unfinished-install progress is written to disk.
const SAVE_EVERY: Duration = Duration::from_secs(5);

fn load_bandwidth_limit() -> u64 {
    let Some(path) = crate::dirs::app_data_dir().map(|dir| dir.join("bandwidth_limit")) else {
        return 0;
    };
    match std::fs::read_to_string(&path) {
        Ok(text) => match text.trim().parse() {
            Ok(limit) => limit,
            Err(err) => {
                tracing::warn!(%err, path = %path.display(), "invalid bandwidth limit");
                0
            }
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => 0,
        Err(err) => {
            tracing::warn!(%err, path = %path.display(), "could not read bandwidth limit");
            0
        }
    }
}

fn write_bandwidth_limit(path: &Path, bytes_per_sec: u64) -> std::io::Result<()> {
    std::fs::create_dir_all(path.parent().expect("bandwidth limit has a parent"))?;
    let temp = path.with_extension(format!("tmp-{}", std::process::id()));
    let result = (|| {
        let mut file = std::fs::File::create(&temp)?;
        write!(file, "{bytes_per_sec}")?;
        file.sync_all()?;
        std::fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

/// Everything an install job needs from the online session.
pub(crate) struct Session<'a> {
    pub conn: &'a Connection,
    pub cell_id: u32,
    pub http: &'a cdn::HttpClient,
    /// The account's apps: names, and which DLC it owns.
    pub library: &'a LibraryCache,
}

pub(crate) struct Installer {
    library: Option<LibraryFolder>,
    installed: HashMap<u32, InstalledApp>,
    states: HashMap<u32, InstallState>,
    queue: VecDeque<u32>,
    running: Option<Running>,
    bandwidth_limit: Arc<AtomicU64>,
}

struct Running {
    appid: u32,
    task: AbortOnDrop<Result<InstalledApp, JobError>>,
    counters: Arc<Counters>,
    /// Last sample for the speed: when, and bytes done then.
    sampled: (Instant, u64),
    rate: f64,
}

#[derive(Default)]
struct Counters {
    done: AtomicU64,
    /// 0 while preparing.
    total: AtomicU64,
    /// Which files are in place, shared so that stopping the job can save it
    /// at once. `None` until the job has read it, and again once finished.
    progress: Mutex<Option<Progress>>,
}

impl Installer {
    /// Reads what is installed. Blocks (directory scan).
    pub fn load() -> Installer {
        let library = LibraryFolder::default_location();
        let installed = library.as_ref().map(LibraryFolder::scan).unwrap_or_default();
        let mut states = HashMap::new();
        for (&appid, app) in &installed {
            states.insert(appid, resting_state(app, library.as_ref()));
        }
        if let Some(lib) = &library {
            tracing::info!(folder = %lib.root().display(), installed = installed.len(), "library folder");
        }
        Installer {
            library,
            installed,
            states,
            queue: VecDeque::new(),
            running: None,
            bandwidth_limit: Arc::new(AtomicU64::new(load_bandwidth_limit())),
        }
    }

    pub fn bandwidth_limit(&self) -> u64 {
        self.bandwidth_limit.load(Ordering::Relaxed)
    }

    pub async fn set_bandwidth_limit(&self, bytes_per_sec: u64) -> std::io::Result<()> {
        let path = crate::dirs::app_data_dir()
            .ok_or_else(|| std::io::Error::other("No data folder is available"))?
            .join("bandwidth_limit");
        tokio::task::spawn_blocking(move || write_bandwidth_limit(&path, bytes_per_sec))
            .await
            .map_err(std::io::Error::other)??;
        self.bandwidth_limit.store(bytes_per_sec, Ordering::Relaxed);
        Ok(())
    }

    pub fn states(&self) -> Arc<HashMap<u32, InstallState>> {
        Arc::new(self.states.clone())
    }

    /// `appid`'s library folder and install record, if it is fully installed
    /// and not queued for an update.
    pub fn ready(&self, appid: u32) -> Option<(LibraryFolder, InstalledApp)> {
        if !matches!(self.states.get(&appid), Some(InstallState::Installed { .. })) {
            return None;
        }
        Some((self.library.clone()?, self.installed.get(&appid)?.clone()))
    }

    /// The folders of the apps that are fully installed.
    pub fn ready_dirs(&self) -> Vec<(u32, std::path::PathBuf)> {
        self.ready_apps()
            .into_iter()
            .map(|(appid, dir, _)| (appid, dir))
            .collect()
    }

    /// The apps that are fully installed: app id, folder and build id.
    pub fn ready_apps(&self) -> Vec<(u32, std::path::PathBuf, u32)> {
        self.installed
            .keys()
            .filter_map(|&appid| {
                let (library, app) = self.ready(appid)?;
                Some((appid, library.install_path(&app.installdir).ok()?, app.buildid))
            })
            .collect()
    }

    /// Queues an install, update or resume of `appid`.
    pub fn enqueue(&mut self, appid: u32) {
        if self.running.as_ref().is_some_and(|r| r.appid == appid) || self.queue.contains(&appid) {
            return;
        }
        self.queue.push_back(appid);
        self.states.insert(appid, InstallState::Queued);
    }

    /// Stops `appid` if it is running or queued.
    pub fn pause(&mut self, appid: u32) {
        if let Some(running) = &self.running
            && running.appid == appid
        {
            if running.task.0.is_finished() {
                return; // `finished` reports it next
            }
            self.stop_running();
        } else if let Some(i) = self.queue.iter().position(|&a| a == appid) {
            self.queue.remove(i);
        } else {
            return;
        }
        self.settle(appid);
    }

    /// Stops everything (sign-out). Unfinished installs show as paused.
    pub fn stop_all(&mut self) {
        let mut stopped: Vec<u32> = self.queue.drain(..).collect();
        stopped.extend(self.stop_running());
        for appid in stopped {
            self.settle(appid);
        }
    }

    /// The connection is gone: stop the running install and put it back at
    /// the front of the queue, to continue once online again.
    pub fn suspend(&mut self) {
        if let Some(appid) = self.stop_running() {
            self.queue.push_front(appid);
            self.states.insert(appid, InstallState::Queued);
        }
    }

    /// Aborts the running install and saves how far it got.
    fn stop_running(&mut self) -> Option<u32> {
        let running = self.running.take()?;
        let appid = running.appid;
        drop(running.task); // aborts
        if let (Some(library), Some(progress)) = (&self.library, &*running.counters.progress.lock().unwrap())
            && let Err(err) = library.write_progress(appid, progress)
        {
            tracing::warn!(appid, %err, "could not save install progress");
        }
        Some(appid)
    }

    /// Deletes an app's files. Blocking work runs on the blocking pool.
    pub async fn uninstall(&mut self, appid: u32) {
        self.pause(appid);
        let Some(library) = self.library.clone() else { return };
        let app = self.installed.get(&appid).cloned().or_else(|| {
            // Never finished a first install: no .acf yet, only progress.
            library.has_progress(appid).then(|| InstalledApp {
                appid,
                name: String::new(),
                installdir: String::new(),
                buildid: 0,
                complete: false,
                depots: Vec::new(),
                size_on_disk: 0,
                windows_build: false,
                last_updated: 0,
            })
        });
        let Some(app) = app else { return };
        let result = tokio::task::spawn_blocking(move || {
            if app.installdir.is_empty() {
                library.clear_progress(app.appid)
            } else {
                library.uninstall(&app)
            }
        })
        .await
        .expect("uninstall task");
        match result {
            Ok(()) => {
                self.installed.remove(&appid);
                self.states.remove(&appid);
            }
            Err(err) => {
                tracing::warn!(appid, %err, "uninstall failed");
                self.states
                    .insert(appid, InstallState::Failed(format!("Could not uninstall: {err}")));
            }
        }
    }

    /// Starts the next queued install if none is running.
    pub fn start_next(&mut self, session: &Session<'_>) {
        if self.running.is_some() {
            return;
        }
        let Some(appid) = self.queue.pop_front() else { return };
        let Some(library) = self.library.clone() else {
            self.states.insert(
                appid,
                InstallState::Failed("No folder to install into (set RUSTY_VAPOR_LIBRARY)".into()),
            );
            return;
        };
        let counters = Arc::new(Counters::default());
        let job = Job {
            conn: session.conn.clone(),
            cell_id: session.cell_id,
            http: session.http.clone(),
            library,
            appid,
            name: session
                .library
                .apps
                .get(&appid)
                .map(|a| a.name.clone())
                .unwrap_or_else(|| format!("App {appid}")),
            owned: Arc::new(session.library.apps.keys().copied().collect()),
            previous: self.installed.get(&appid).cloned(),
            counters: counters.clone(),
            bandwidth_limit: self.bandwidth_limit.clone(),
        };
        tracing::info!(appid, "install started");
        self.states.insert(appid, InstallState::Preparing);
        self.running = Some(Running {
            appid,
            task: AbortOnDrop(tokio::spawn(job.run())),
            counters,
            sampled: (Instant::now(), 0),
            rate: 0.0,
        });
    }

    /// Waits for the running install to end. Never resolves if none runs.
    pub async fn finished(&mut self) -> (u32, Result<InstalledApp, JobError>) {
        match &mut self.running {
            Some(running) => {
                let result = (&mut running.task).await;
                (running.appid, result)
            }
            None => std::future::pending().await,
        }
    }

    /// Records how an install ended.
    pub fn on_finished(&mut self, appid: u32, result: Result<InstalledApp, JobError>) {
        self.running = None;
        match result {
            Ok(app) => {
                tracing::info!(appid, "install finished");
                self.states.insert(
                    appid,
                    InstallState::Installed {
                        update_available: false,
                        windows_build: app.windows_build,
                    },
                );
                self.installed.insert(appid, app);
            }
            Err(err) if err.transient => {
                tracing::warn!(appid, err = %err.message, "install interrupted");
                self.states.insert(appid, InstallState::Paused(err.message));
            }
            Err(err) => {
                tracing::warn!(appid, err = %err.message, "install failed");
                self.states.insert(appid, InstallState::Failed(err.message));
            }
        }
    }

    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    /// Refreshes the running install's progress. Returns whether it changed.
    pub fn tick(&mut self) -> bool {
        let Some(running) = &mut self.running else { return false };
        let total = running.counters.total.load(Ordering::Relaxed);
        if total == 0 {
            return false; // still preparing
        }
        let done = running.counters.done.load(Ordering::Relaxed);
        let now = Instant::now();
        let seconds = now.duration_since(running.sampled.0).as_secs_f64();
        if seconds > 0.0 {
            let current = done.saturating_sub(running.sampled.1) as f64 / seconds;
            // Smooth over about two seconds of samples.
            running.rate = if running.rate == 0.0 {
                current
            } else {
                running.rate * 0.8 + current * 0.2
            };
        }
        running.sampled = (now, done);
        let state = InstallState::Downloading {
            done,
            total,
            rate: running.rate as u64,
        };
        self.states.insert(running.appid, state.clone()) != Some(state)
    }

    /// Installed apps worth checking, excluding downloads in progress.
    pub fn appids_for_update_check(&self) -> Vec<u32> {
        let busy: HashSet<u32> = self
            .queue
            .iter()
            .copied()
            .chain(self.running.as_ref().map(|r| r.appid))
            .collect();
        self.installed
            .values()
            .filter(|a| a.complete && !busy.contains(&a.appid))
            .map(|a| a.appid)
            .collect()
    }

    /// Marks installed apps whose public build differs from what is on disk.
    /// The caller can fetch `infos` on a separate task, keeping commands responsive.
    pub fn apply_update_infos(&mut self, infos: &HashMap<u32, crate::vdf::Vdf>, library: &LibraryCache) -> bool {
        let appids = self.appids_for_update_check();
        let mut changed = false;
        for appid in appids {
            let (Some(info), Some(app)) = (infos.get(&appid), self.installed.get(&appid)) else {
                continue;
            };
            let Some(selection) = depots::select(info, Platform::current(), |id| library.apps.contains_key(&id)) else {
                continue;
            };
            let update_available = needs_update(app, &selection);
            let state = InstallState::Installed {
                update_available,
                windows_build: app.windows_build,
            };
            if update_available {
                tracing::info!(appid, "update available");
            }
            changed |= self.states.insert(appid, state.clone()) != Some(state);
        }
        changed
    }

    #[cfg(test)]
    pub async fn check_updates(&mut self, session: &Session<'_>) -> bool {
        let appids = self.appids_for_update_check();
        if appids.is_empty() {
            return false;
        }
        let infos = match library::app_infos(session.conn, &appids).await {
            Ok(infos) => infos,
            Err(err) => {
                tracing::warn!(%err, "could not check for updates");
                return false;
            }
        };
        self.apply_update_infos(&infos, session.library)
    }

    /// The state of an app that is not running or queued.
    fn settle(&mut self, appid: u32) {
        let state = match self.installed.get(&appid) {
            Some(app) => Some(resting_state(app, self.library.as_ref())),
            None if self.library.as_ref().is_some_and(|l| l.has_progress(appid)) => {
                Some(InstallState::Paused("Paused".into()))
            }
            None => None,
        };
        match state {
            Some(state) => self.states.insert(appid, state),
            None => self.states.remove(&appid),
        };
    }
}

fn resting_state(app: &InstalledApp, library: Option<&LibraryFolder>) -> InstallState {
    if app.complete && !library.is_some_and(|l| l.has_progress(app.appid)) {
        InstallState::Installed {
            update_available: false,
            windows_build: app.windows_build,
        }
    } else {
        InstallState::Paused("Paused".into())
    }
}

/// Whether the selected depots or their versions differ from the installed ones.
fn needs_update(app: &InstalledApp, selection: &Selection) -> bool {
    let installed: HashSet<(u32, u64)> = app.depots.iter().map(|d| (d.id, d.manifest)).collect();
    let wanted: HashSet<(u32, u64)> = selection.depots.iter().map(|d| (d.id, d.manifest)).collect();
    // Depots the account can't access are skipped at install time, so only
    // depots that are installed or newer versions of installed ones count.
    let installed_ids: HashSet<u32> = installed.iter().map(|&(id, _)| id).collect();
    wanted
        .iter()
        .any(|&(id, manifest)| installed_ids.contains(&id) && !installed.contains(&(id, manifest)))
        || installed
            .iter()
            .any(|&(id, _)| !selection.depots.iter().any(|d| d.id == id))
}

/// Why an install stopped.
#[derive(Debug)]
pub(crate) struct JobError {
    pub message: String,
    /// Network trouble: worth trying again later.
    pub transient: bool,
}

impl JobError {
    fn failed(message: impl Into<String>) -> Self {
        JobError {
            message: message.into(),
            transient: false,
        }
    }
}

impl From<steam_net::Error> for JobError {
    fn from(err: steam_net::Error) -> Self {
        let transient = !matches!(
            err,
            steam_net::Error::EResult { .. } | steam_net::Error::Decode(_) | steam_net::Error::Malformed(_)
        );
        let message = if transient {
            "Lost the connection to Steam".to_owned()
        } else {
            err.to_string()
        };
        JobError { message, transient }
    }
}

impl From<steam_content::Error> for JobError {
    fn from(err: steam_content::Error) -> Self {
        use steam_content::Error as E;
        match err {
            E::Net(err) => err.into(),
            E::Http(_) | E::HttpStatus(_) | E::Timeout | E::NoServers => JobError {
                message: format!("Download trouble ({err}); install again to continue"),
                transient: true,
            },
            E::Io(err) => err.into(),
            other => JobError::failed(other.to_string()),
        }
    }
}

impl From<std::io::Error> for JobError {
    fn from(err: std::io::Error) -> Self {
        JobError::failed(format!("Disk error: {err}"))
    }
}

/// One install, update or resume of one app.
struct Job {
    conn: Connection,
    cell_id: u32,
    http: cdn::HttpClient,
    library: LibraryFolder,
    appid: u32,
    name: String,
    owned: Arc<HashSet<u32>>,
    previous: Option<InstalledApp>,
    counters: Arc<Counters>,
    bandwidth_limit: Arc<AtomicU64>,
}

/// One depot's share of a job.
struct DepotWork {
    id: u32,
    key: steam_content::DepotKey,
    manifest: Manifest,
    plan: install::Plan,
}

impl Job {
    async fn run(self) -> Result<InstalledApp, JobError> {
        let (conn, lib, appid) = (&self.conn, &self.library, self.appid);

        let info = library::app_info(conn, appid)
            .await?
            .ok_or_else(|| JobError::failed("Steam sent no install info for this app"))?;
        let selection = depots::select(&info, Platform::current(), |id| self.owned.contains(&id))
            .ok_or_else(|| JobError::failed("Nothing to download for this computer"))?;

        let mut keyed = Vec::new();
        for depot in &selection.depots {
            match keys::depot_key(conn, appid, depot.id).await? {
                Some(key) => keyed.push((*depot, key)),
                None => tracing::debug!(appid, depot = depot.id, "no access to depot, skipping"),
            }
        }
        if keyed.is_empty() {
            return Err(JobError::failed("Steam gave no access to this app's files"));
        }

        // Keep an existing install where it is.
        let installdir = match &self.previous {
            Some(p) if !p.installdir.is_empty() => p.installdir.clone(),
            _ => selection.installdir.clone(),
        };
        let root = lib.install_path(&installdir)?;

        // Progress from an earlier run counts only for the same versions.
        let mut progress = lib.read_progress(appid).unwrap_or_default();
        progress
            .depots
            .retain(|id, p| keyed.iter().any(|(d, _)| d.id == *id && d.manifest == p.manifest));
        for (depot, _) in &keyed {
            progress.depots.entry(depot.id).or_insert_with(|| DepotProgress {
                manifest: depot.manifest,
                ..Default::default()
            });
        }
        lib.write_progress(appid, &progress)?;

        let mut app = self.previous.clone().unwrap_or_else(|| InstalledApp {
            appid,
            name: self.name.clone(),
            installdir: installdir.clone(),
            buildid: 0,
            complete: false,
            depots: Vec::new(),
            size_on_disk: 0,
            windows_build: false,
            last_updated: crate::installs::now(),
        });
        app.name = self.name.clone();
        app.complete = false;
        lib.write_acf(&app)?;

        let servers = cdn::servers(conn, self.cell_id, appid).await?;
        let cdn =
            Arc::new(CdnClient::new(self.http.clone(), servers).with_bandwidth_limit(self.bandwidth_limit.clone()));

        // Manifests and plans first, so the total size is known up front.
        let mut work = Vec::new();
        for (depot, key) in &keyed {
            let manifest = match lib.read_manifest(depot.id, depot.manifest) {
                Some(m) => m,
                None => {
                    let code = keys::manifest_request_code(conn, appid, depot.id, depot.manifest).await?;
                    let raw = cdn.manifest(depot.id, depot.manifest, code).await?;
                    let m = Manifest::parse(&raw, Some(key))?;
                    lib.write_manifest(&m)?;
                    m
                }
            };
            let state = &progress.depots[&depot.id];
            let plan = if state.complete {
                install::Plan::default()
            } else {
                let old = self.old_manifest(depot.id, depot.manifest);
                install::plan(old.as_ref(), &manifest, &state.done)?
            };
            work.push(DepotWork {
                id: depot.id,
                key: *key,
                manifest,
                plan,
            });
        }
        // Depots the new version no longer has: delete their files.
        let dropped: Vec<InstalledDepot> = self
            .previous
            .iter()
            .flat_map(|p| &p.depots)
            .filter(|d| !keyed.iter().any(|(k, _)| k.id == d.id))
            .copied()
            .collect();

        let total: u64 = work.iter().map(|w| w.plan.total_bytes()).sum();
        let download: u64 = work.iter().map(|w| w.plan.download_bytes()).sum();
        tracing::info!(appid, depots = work.len(), total, download, "install plan");
        self.counters.total.store(total.max(1), Ordering::Relaxed);

        let shared = &self.counters.progress;
        *shared.lock().unwrap() = Some(progress);
        let mut last_save = Instant::now();
        for w in &mut work {
            let plan = std::mem::take(&mut w.plan);
            let id = w.id;
            install::run(cdn.clone(), id, w.key, &root, plan, &self.counters.done, |index| {
                let mut guard = shared.lock().unwrap();
                let Some(progress) = guard.as_mut() else { return };
                if let Some(state) = progress.depots.get_mut(&id) {
                    state.done.insert(index);
                }
                if last_save.elapsed() >= SAVE_EVERY {
                    last_save = Instant::now();
                    if let Err(err) = lib.write_progress(appid, progress) {
                        tracing::warn!(%err, "could not save install progress");
                    }
                }
            })
            .await?;
            let mut guard = shared.lock().unwrap();
            if let Some(progress) = guard.as_mut() {
                if let Some(state) = progress.depots.get_mut(&id) {
                    state.complete = true;
                    state.done.clear();
                }
                lib.write_progress(appid, progress)?;
            }
        }
        for depot in &dropped {
            if let Some(old) = lib.read_manifest(depot.id, depot.manifest) {
                let empty = Manifest {
                    files: Vec::new(),
                    ..old.clone()
                };
                let plan = install::plan(Some(&old), &empty, &HashSet::new())?;
                install::run(cdn.clone(), depot.id, [0; 32], &root, plan, &self.counters.done, |_| {}).await?;
            }
        }

        // Done: record the new versions and drop what is no longer needed.
        let old_depots = std::mem::take(&mut app.depots);
        app.depots = work
            .iter()
            .map(|w| InstalledDepot {
                id: w.id,
                manifest: w.manifest.gid,
                size: w.manifest.total_size(),
            })
            .collect();
        app.size_on_disk = app.depots.iter().map(|d| d.size).sum();
        app.buildid = selection.buildid;
        app.windows_build = selection.platform != Platform::current();
        app.installdir = installdir;
        app.complete = true;
        app.last_updated = crate::installs::now();
        lib.write_acf(&app)?;
        // Taken first, so a pause racing with the finish can't write it back.
        shared.lock().unwrap().take();
        lib.clear_progress(appid)?;
        for old in old_depots {
            if !app.depots.iter().any(|d| d.id == old.id && d.manifest == old.manifest) {
                lib.remove_manifest(old.id, old.manifest)?;
            }
        }
        Ok(app)
    }

    /// The installed manifest of `depot`, if it is a different version.
    fn old_manifest(&self, depot: u32, new: u64) -> Option<Manifest> {
        let installed = self.previous.as_ref()?.depots.iter().find(|d| d.id == depot)?;
        if installed.manifest == new {
            return None;
        }
        self.library.read_manifest(depot, installed.manifest)
    }
}

/// A spawned task that is cancelled when dropped.
struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);

impl<T> std::future::Future for AbortOnDrop<T> {
    type Output = T;

    fn poll(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<T> {
        std::pin::Pin::new(&mut self.0)
            .poll(cx)
            .map(|r| r.expect("install task panicked"))
    }
}

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::depots::DepotRef;

    #[test]
    fn bandwidth_limit_replaces_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bandwidth_limit");
        write_bandwidth_limit(&path, 1_100_000).unwrap();
        write_bandwidth_limit(&path, 70_000).unwrap();
        assert_eq!(std::fs::read_to_string(path).unwrap(), "70000");
    }

    fn app(depots: &[(u32, u64)]) -> InstalledApp {
        InstalledApp {
            appid: 1,
            name: "A".into(),
            installdir: "A".into(),
            buildid: 1,
            complete: true,
            depots: depots
                .iter()
                .map(|&(id, manifest)| InstalledDepot { id, manifest, size: 0 })
                .collect(),
            size_on_disk: 0,
            windows_build: false,
            last_updated: 0,
        }
    }

    fn selection(depots: &[(u32, u64)]) -> Selection {
        Selection {
            installdir: "A".into(),
            buildid: 2,
            platform: Platform::current(),
            depots: depots.iter().map(|&(id, manifest)| DepotRef { id, manifest }).collect(),
        }
    }

    #[test]
    fn update_detection() {
        let installed = app(&[(11, 100), (12, 200)]);
        assert!(!needs_update(&installed, &selection(&[(11, 100), (12, 200)])));
        assert!(needs_update(&installed, &selection(&[(11, 101), (12, 200)])));
        // A depot was removed from the game.
        assert!(needs_update(&installed, &selection(&[(11, 100)])));
        // A depot we skipped (no access, e.g. unowned DLC) is not an update.
        assert!(!needs_update(
            &installed,
            &selection(&[(11, 100), (12, 200), (13, 300)])
        ));
    }

    /// Installs app 1007 anonymously into a temporary library: pause partway,
    /// resume, check every file against the manifest, then uninstall.
    /// `cargo test -p steam-core --lib installer -- --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "talks to the live Steam network and downloads about 70 MB"]
    async fn install_pause_resume_uninstall() {
        use sha1::{Digest, Sha1};
        use steam_net::{PROTOCOL_VERSION, SteamId, cm};
        use steam_proto::CMsgClientLogon;

        use crate::cache::CachedApp;
        use crate::library::AppKind;

        let _ = tracing_subscriber::fmt()
            .with_env_filter("steam_core=debug,steam_content=info")
            .with_test_writer()
            .try_init();
        let http = cm::HttpClient::new();
        let server = cm::fetch_servers(&http, 0).await.unwrap().remove(0);
        let (conn, _events) = Connection::connect(&server).await.unwrap();
        let logon = conn
            .logon(
                SteamId::ANONYMOUS,
                &CMsgClientLogon {
                    protocol_version: Some(PROTOCOL_VERSION),
                    ..Default::default()
                },
            )
            .await
            .expect("anonymous logon");

        let dir = tempfile::tempdir().unwrap();
        let library = LibraryFolder::new(dir.path());
        let mut installer = Installer {
            library: Some(library.clone()),
            installed: HashMap::new(),
            states: HashMap::new(),
            queue: VecDeque::new(),
            running: None,
            bandwidth_limit: Arc::new(AtomicU64::new(0)),
        };
        let mut cache = LibraryCache::default();
        cache.apps.insert(
            1007,
            CachedApp {
                change_number: 0,
                name: "Steamworks SDK Redist".into(),
                kind: AppKind::Tool,
                launch: vec![],
                linux_runtime: None,
                parent: None,
                art: Default::default(),
            },
        );
        let session = Session {
            conn: &conn,
            cell_id: logon.cell_id(),
            http: &http,
            library: &cache,
        };

        // Start, let some data arrive, then pause.
        installer.enqueue(1007);
        installer.start_next(&session);
        let paused_at = loop {
            tokio::time::sleep(Duration::from_millis(100)).await;
            installer.tick();
            if let Some(InstallState::Downloading { done, total, .. }) = installer.states.get(&1007)
                && *done > total / 4
            {
                break *done;
            }
            assert!(installer.is_running(), "finished or failed before it could be paused");
        };
        installer.pause(1007);
        assert_eq!(installer.states[&1007], InstallState::Paused("Paused".into()));
        eprintln!("paused at {paused_at} bytes");
        // Let the aborted tasks wind down before reading the progress file.
        tokio::time::sleep(Duration::from_millis(500)).await;
        let progress = library.read_progress(1007).expect("progress kept");
        let done: usize = progress.depots.values().map(|d| d.done.len()).sum();
        eprintln!("{done} file(s) recorded as done");

        // Resume and finish.
        installer.enqueue(1007);
        installer.start_next(&session);
        let (appid, result) = installer.finished().await;
        installer.on_finished(appid, result);
        let InstallState::Installed { update_available, .. } = installer.states[&1007] else {
            panic!("not installed: {:?}", installer.states[&1007]);
        };
        assert!(!update_available);
        assert!(!library.has_progress(1007));

        let app = library.read_acf(1007).expect("acf written");
        assert!(app.complete);
        assert!(!app.depots.is_empty());
        let root = library.install_path(&app.installdir).unwrap();
        for depot in &app.depots {
            let manifest = library.read_manifest(depot.id, depot.manifest).expect("manifest kept");
            for file in manifest.files.iter().filter(|f| !f.is_dir() && !f.is_symlink()) {
                let path = root.join(install::safe_path(&file.name).unwrap());
                let data = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
                assert_eq!(Sha1::digest(&data).as_slice(), file.sha.as_slice(), "{}", file.name);
            }
            eprintln!("depot {}: {} files verified", depot.id, manifest.files.len());
        }

        // Nothing changed upstream, so no update.
        assert!(!installer.check_updates(&session).await);

        installer.uninstall(1007).await;
        assert!(!root.exists());
        assert!(library.read_acf(1007).is_none());
        assert!(!installer.states.contains_key(&1007));
        conn.disconnect();
    }
}
