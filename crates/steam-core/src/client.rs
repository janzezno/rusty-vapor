//! The background client task.
//!
//! It owns the connection and walks through: saved login → (or) interactive
//! login → online. The UI only sends [`Command`]s and renders [`Update`]s.
//!
//! The library is kept in a [`LibraryCache`] on disk: a saved login shows the
//! cached library before connecting, and once online only changes are fetched.
//!
//! Installs run from the `Installer` queue while online. What is installed
//! is known from disk, so it shows offline too.
//!
//! Games are started and stopped by `Games`, online or not. They keep running
//! through sign-outs and reconnects; while online, Steam is told which are running.
//!
//! Friends and chats are known only while online, kept by `Social`.
//!
//! While online, a game that saves through the shim has its Steam Cloud
//! files synced by `Syncs` before it starts and after it exits. Offline it
//! starts without; the next sync picks up what changed.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use steam_auth::store::{self, SavedLogin};
use steam_auth::{AuthSession, CodeKind, Confirmation, Tokens};
use steam_net::{Connection, Event, cm};
use steam_proto::c_msg_client_license_list::License;
use steam_proto::{CMsgClientAccountInfo, CMsgClientLicenseList, EMsg};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use crate::art::{self, ArtIndex, ArtKind, ArtRequest, ArtSender};
use crate::auto_cloud::Places;
use crate::cache::{self, LibraryCache};
use crate::cloud;
use crate::friends::{FriendsView, Status};
use crate::games::{Account, GameState, Games, LaunchInfo};
use crate::installer::{InstallState, Installer, Session, VerifyResult};
use crate::launch::LaunchOption;
use crate::launch_line::LaunchLine;
use crate::library::{self, OwnedApp};
use crate::social::Social;
use crate::stats;
// `store` is steam-auth's saved logins.
use crate::store::{self as store_page, StoreResult, StoreSender};
use crate::syncs::{CloudAnswer, CloudState, Link, Syncs, Target};

/// Text the player typed that must stay out of logs: a password or a Steam
/// Guard code. Its `Debug` shows only that it is hidden.
///
/// That is all it guards against: the text is a plain `String`, is not wiped
/// from memory on drop, and each clone is another copy.
#[derive(Clone, Default)]
pub struct Secret(String);

impl Secret {
    /// Wraps `text` as typed.
    pub fn new(text: impl Into<String>) -> Self {
        Secret(text.into())
    }

    /// The text itself, for sending it to Steam.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(<hidden>)")
    }
}

/// What the UI asks the client to do.
#[derive(Debug, Clone)]
pub enum Command {
    LoginWithPassword {
        account: String,
        password: Secret,
    },
    LoginWithQr,
    SubmitCode(Secret),
    /// Abandon the login in progress and show the login form again.
    CancelLogin,
    Logout,
    /// Install, update or resume an app. Waits in a queue while offline.
    Install(u32),
    /// Stop an install; installing again resumes it.
    Pause(u32),
    Uninstall(u32),
    /// Check an installed app's files and repair what doesn't match. Waits
    /// in the install queue; [`Command::Pause`] stops it and
    /// [`Command::Install`] carries it on.
    Verify(u32),
    /// Start an installed game with one of its launch options. While
    /// online, its Steam Cloud files are synced first; see [`Update::Cloud`].
    Launch {
        appid: u32,
        option: LaunchOption,
    },
    /// Ask a running game to close.
    Stop(u32),
    /// Pick the Proton build for a game; `None` for the default.
    SetCompatTool {
        appid: u32,
        tool: Option<String>,
    },
    /// Set a game's launch options, as typed: `NAME=value`, a wrapper, the
    /// word `%command%` and arguments. A blank line removes them. Kept for next time.
    SetLaunchLine {
        /// The game.
        appid: u32,
        /// The options as typed.
        line: LaunchLine,
    },
    /// Choose which of a game's launch options the UI starts it with
    /// (`None`: the first). Kept for next time; see [`LaunchInfo::start_options`].
    SetStartOption {
        /// The game.
        appid: u32,
        /// One of the game's listed options, or `None` for the first.
        option: Option<LaunchOption>,
    },
    /// Mark a game as a favourite, or unmark it. Kept for next time.
    SetFavourite {
        /// The game.
        appid: u32,
        /// Whether it is a favourite from now on.
        favourite: bool,
    },
    /// Change how the player shows to friends. Kept for next time.
    SetStatus(Status),
    /// Send a friend request to a friend code, SteamID or profile link.
    AddFriend(String),
    /// Accept a friend request.
    AcceptFriend(u64),
    /// Ignore a friend request, or take back one the player sent.
    DeclineFriend(u64),
    /// Show the chat with a friend (`None`: the friends list). Reads it.
    OpenChat(Option<u64>),
    /// Send a chat message.
    SendMessage {
        to: u64,
        text: String,
    },
    /// The player is typing to a friend. Sent on, at most every few seconds.
    Typing(u64),
    /// The window gained or lost focus. Messages notify only while it hasn't.
    WindowFocused(bool),
    /// Pictures the UI is about to draw. Each is fetched once; see [`Update::Art`].
    WantArt(Vec<(u32, ArtKind)>),
    /// Pictures whose source the UI already has: a game's screenshots, from
    /// its [`Update::StorePage`]. Like [`Command::WantArt`] otherwise.
    WantPictures(Vec<ArtRequest>),
    /// A game's news and screenshots, for its page; see [`Update::StorePage`].
    /// Works signed out too.
    WantStorePage(u32),
    /// Fetch this game's achievement schema and the player's unlocks.
    WantAchievements {
        appid: u32,
        request_id: u64,
    },
    /// Zero removes the cap. The value is bytes per second.
    SetBandwidthLimit(u64),
    /// The player's answer to a game's Steam Cloud question.
    CloudAnswer {
        /// The game.
        appid: u32,
        /// What to do.
        answer: CloudAnswer,
    },
}

/// What the client tells the UI.
#[derive(Debug, Clone)]
pub enum Update {
    /// Something is in progress; show the text.
    Busy(String),
    /// Show the login form, with an error from the last attempt if any.
    NeedLogin {
        error: Option<String>,
    },
    /// Ask for a Steam Guard code.
    NeedCode {
        prompt: String,
        /// The mobile app can approve this login instead of typing a code.
        mobile_approval: bool,
        error: Option<String>,
    },
    /// Waiting for the user to approve elsewhere (mobile app or email link).
    WaitingApproval(String),
    /// Show this URL as a QR code to scan with the mobile app.
    QrCode(String),
    LoggedOn {
        account_name: String,
        steamid: u64,
    },
    Library(Arc<Vec<OwnedApp>>),
    /// Apps that are installed, queued or installing. Apps not listed are not installed.
    Installs(Arc<HashMap<u32, InstallState>>),
    /// A check of an app's files ([`Command::Verify`]) ended, comes after
    /// the [`Update::Installs`] that shows the app installed again. At
    /// start, also sent as paused for each check an earlier run stopped.
    Verified {
        /// The app whose files were checked.
        appid: u32,
        /// How it ended.
        result: VerifyResult,
    },
    /// Games that are running, stopping or failed to start. Games not listed aren't running.
    Games(Arc<HashMap<u32, GameState>>),
    /// Games whose Steam Cloud files are syncing, or that wait on the
    /// player ([`Command::CloudAnswer`]). Games not listed have neither.
    Cloud(Arc<HashMap<u32, CloudState>>),
    /// Proton builds and choices, and which games need a Steam client.
    LaunchInfo(Arc<LaunchInfo>),
    /// When each game was last started from rusty-vapor, as Unix seconds.
    /// Games not listed haven't been started here.
    LastPlayed(Arc<HashMap<u32, u64>>),
    /// The games marked as favourites ([`Command::SetFavourite`]).
    Favourites(Arc<HashSet<u32>>),
    /// The friends list and the player's status.
    Friends(Arc<FriendsView>),
    /// The connection dropped; the client reconnects on its own.
    Disconnected(String),
    /// Every picture on disk so far. Asked-for pictures that aren't listed
    /// are still downloading, or Steam doesn't have them.
    Art(Arc<ArtIndex>),
    Achievements {
        appid: u32,
        request_id: u64,
        result: Result<Vec<game_ipc::Achievement>, String>,
    },
    BandwidthLimit {
        bytes_per_sec: u64,
        error: Option<String>,
    },
    /// A game's news and screenshots ([`Command::WantStorePage`]), or why
    /// they couldn't be loaded.
    StorePage {
        /// The game.
        appid: u32,
        /// Its page, or a sentence to show instead.
        result: StoreResult,
    },
}

/// Cloneable handle the UI uses to send commands.
#[derive(Debug, Clone)]
pub struct CommandSender(mpsc::UnboundedSender<Command>);

impl CommandSender {
    pub fn send(&self, command: Command) {
        let _ = self.0.send(command);
    }
}

/// Starts the client on the current tokio runtime.
pub fn spawn() -> (CommandSender, mpsc::UnboundedReceiver<Update>) {
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (update_tx, update_rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let (installer, mut games, syncs, status) = tokio::task::spawn_blocking(|| {
            (
                Installer::load(),
                Games::load(),
                Syncs::load(),
                Status::load(Status::path().as_deref()),
            )
        })
        .await
        .expect("library scan task");
        games.start_ipc();
        let http = cm::HttpClient::new();
        let art = {
            let updates = update_tx.clone();
            art::spawn(http.clone(), move |index| {
                let _ = updates.send(Update::Art(index));
            })
        };
        let store = {
            let updates = update_tx.clone();
            store_page::spawn(http.clone(), move |appid, result| {
                let _ = updates.send(Update::StorePage { appid, result });
            })
        };
        let client = Client {
            commands: cmd_rx,
            updates: update_tx,
            device: device_name(),
            social: Social::new(http.clone(), status),
            http,
            installer,
            games,
            syncs,
            apps: Arc::default(),
            app_index: HashMap::new(),
            art,
            store,
        };
        client.run().await
    });
    (CommandSender(cmd_tx), update_rx)
}

const RECONNECT_DELAY: Duration = Duration::from_secs(5);

struct Client {
    commands: mpsc::UnboundedReceiver<Command>,
    updates: mpsc::UnboundedSender<Update>,
    device: String,
    http: cm::HttpClient,
    installer: Installer,
    games: Games,
    syncs: Syncs,
    /// The library as last shown, for a game's launch details.
    apps: Arc<Vec<OwnedApp>>,
    /// Where each app is in `apps`.
    app_index: HashMap<u32, usize>,
    art: ArtSender,
    store: StoreSender,
    social: Social,
}

/// A logged-on connection.
struct Online {
    conn: Connection,
    events: mpsc::UnboundedReceiver<Event>,
    /// Steam's id for the user's region, to find nearby content servers.
    cell_id: u32,
    account_name: String,
    library: LibraryCache,
    /// The UI already shows `library`.
    library_shown: bool,
}

type LibraryRefresh = (LibraryCache, steam_net::Result<bool>);

fn start_library_refresh(tasks: &mut JoinSet<LibraryRefresh>, pending: &mut Option<Vec<License>>, online: &Online) {
    if !tasks.is_empty() {
        return;
    }
    let Some(licenses) = pending.take() else { return };
    let conn = online.conn.clone();
    let mut cache = online.library.clone();
    tasks.spawn(async move {
        let result = library::refresh(&conn, &licenses, &mut cache).await;
        (cache, result)
    });
}

enum Ended {
    /// The user signed out of this account.
    Logout(String),
    Disconnected,
    /// Logging on again at once, for a change that only applies at logon.
    Reconnect,
    /// The UI went away.
    Quit,
}

/// Why the client could not get online.
enum Offline {
    /// The UI went away.
    Quit,
    /// No saved login, or it is no longer valid: ask the user.
    NeedLogin(Option<String>),
}

impl Client {
    fn tell(&self, update: Update) {
        let _ = self.updates.send(update);
    }

    async fn run(mut self) {
        self.tell_installs();
        self.tell(Update::BandwidthLimit {
            bytes_per_sec: self.installer.bandwidth_limit(),
            error: None,
        });
        let installed = self.installer.ready_dirs();
        self.games.check_steamworks(installed).await;
        self.tell(Update::LaunchInfo(self.games.info()));
        self.tell(Update::LastPlayed(self.games.last_played()));
        self.tell(Update::Favourites(self.games.favourites()));
        self.tell_friends();
        loop {
            let online = match self.sign_in_saved().await {
                Ok(online) => online,
                Err(Offline::Quit) => return,
                Err(Offline::NeedLogin(error)) => match self.sign_in_interactive(error).await {
                    Some(online) => online,
                    None => return,
                },
            };
            let ended = self.stay_online(online).await;
            match &ended {
                Ended::Logout(_) => {
                    self.installer.stop_all();
                    self.syncs.forget_all();
                }
                _ => {
                    self.installer.suspend();
                    self.syncs.connection_lost();
                }
            }
            self.tell_installs();
            self.tell_cloud();
            match ended {
                Ended::Quit => return,
                Ended::Logout(account) => forget(account).await,
                Ended::Disconnected => {
                    self.tell(Update::Disconnected("Connection lost. Reconnecting…".into()));
                    tokio::time::sleep(RECONNECT_DELAY).await;
                }
                Ended::Reconnect => {}
            }
        }
    }

    /// Logs on with the token in the keyring, retrying while the network is down.
    async fn sign_in_saved(&mut self) -> Result<Online, Offline> {
        let saved = match tokio::task::spawn_blocking(store::load).await.expect("keyring task") {
            Ok(Some(saved)) => saved,
            Ok(None) => return Err(Offline::NeedLogin(None)),
            Err(err) => {
                tracing::warn!(%err, "could not read the keyring");
                return Err(Offline::NeedLogin(Some(format!("Could not read the keyring: {err}"))));
            }
        };

        // Games started before we're online still learn who plays.
        let steamid = saved.steamid().unwrap_or_default();
        let name = saved.account_name.clone();
        self.update_games(|a| {
            a.steamid = steamid;
            a.persona_name = name;
        });

        // Show the library from last time while we connect.
        let library = load_cache(&saved.account_name).await;
        let library_shown = !library.is_empty();
        if library_shown {
            self.show_library(library.apps());
        }

        loop {
            self.tell(Update::Busy(format!("Signing in as {}…", saved.account_name)));
            let attempt = async {
                let (conn, events) = connect(&self.http).await?;
                let logon = steam_auth::logon(&conn, &saved.account_name, &saved.refresh_token, &self.device).await?;
                Ok::<_, steam_auth::Error>((conn, events, logon.cell_id()))
            }
            .await;
            match attempt {
                Ok((conn, events, cell_id)) => {
                    return Ok(Online {
                        conn,
                        events,
                        cell_id,
                        account_name: saved.account_name,
                        library,
                        library_shown,
                    });
                }
                Err(err) if is_transient(&err) => {
                    tracing::warn!(%err, "sign-in failed, retrying");
                    self.tell(Update::Disconnected(format!("Can't reach Steam ({err}). Retrying…")));
                    // Retry after a delay, but let the user log out meanwhile.
                    tokio::select! {
                        _ = tokio::time::sleep(RECONNECT_DELAY) => {}
                        cmd = self.commands.recv() => match cmd {
                            None => return Err(Offline::Quit),
                            Some(Command::Logout) => {
                                self.installer.stop_all();
                                self.tell_installs();
                                forget(saved.account_name).await;
                                return Err(Offline::NeedLogin(None));
                            }
                            Some(command) => {
                                self.on_command(command, None).await;
                            }
                        },
                        _ = self.games.ended() => self.tell_games(),
                    }
                }
                Err(err) => {
                    tracing::warn!(%err, "saved login rejected");
                    let _ = tokio::task::spawn_blocking(store::clear).await;
                    return Err(Offline::NeedLogin(Some(
                        "Your saved sign-in is no longer valid. Sign in again.".into(),
                    )));
                }
            }
        }
    }

    /// Shows the login form until a login succeeds. `None` if the UI went away.
    async fn sign_in_interactive(&mut self, mut error: Option<String>) -> Option<Online> {
        loop {
            self.tell(Update::NeedLogin { error: error.take() });
            let command = self.commands.recv().await?;
            let result = match command {
                Command::LoginWithPassword { account, password } => {
                    self.password_login(&account, password.expose()).await
                }
                Command::LoginWithQr => self.qr_login().await,
                Command::WindowFocused(focused) => {
                    self.social.set_focused(focused, None);
                    continue;
                }
                _ => continue,
            };
            match result {
                Ok(Some(online)) => return Some(online),
                Ok(None) => {} // cancelled
                Err(Some(message)) => error = Some(message),
                Err(None) => return None,
            }
        }
    }

    /// `Ok(None)`: cancelled. `Err(Some(msg))`: failed. `Err(None)`: UI went away.
    async fn password_login(&mut self, account: &str, password: &str) -> Result<Option<Online>, Option<String>> {
        self.tell(Update::Busy("Signing in…".into()));
        let (conn, events) = connect(&self.http).await.map_err(|e| Some(describe(&e)))?;
        let session = AuthSession::with_credentials(&conn, account, password, &self.device, None)
            .await
            .map_err(|e| Some(describe(&e)))?;
        self.finish_login(conn, events, session, false).await
    }

    async fn qr_login(&mut self) -> Result<Option<Online>, Option<String>> {
        self.tell(Update::Busy("Preparing QR code…".into()));
        let (conn, events) = connect(&self.http).await.map_err(|e| Some(describe(&e)))?;
        let session = AuthSession::with_qr(&conn, &self.device)
            .await
            .map_err(|e| Some(describe(&e)))?;
        self.finish_login(conn, events, session, true).await
    }

    /// Handles Steam Guard and polling, then saves the token and logs on.
    async fn finish_login(
        &mut self,
        conn: Connection,
        events: mpsc::UnboundedReceiver<Event>,
        mut session: AuthSession,
        qr: bool,
    ) -> Result<Option<Online>, Option<String>> {
        let confirmations = session.confirmations().to_vec();
        let mobile_approval = confirmations.contains(&Confirmation::DeviceConfirmation);
        // A QR session lists DeviceCode too, but it is finished by scanning:
        // asking for a code there would hide the QR code.
        let code = confirmations.iter().filter(|_| !qr).find_map(|c| match c {
            Confirmation::DeviceCode => Some((CodeKind::Device, "Enter the code from the Steam mobile app".to_owned())),
            Confirmation::EmailCode { email_domain } => Some((
                CodeKind::Email,
                format!("Enter the code Steam sent to your @{email_domain} email"),
            )),
            _ => None,
        });

        let first_qr = session.qr_url().unwrap_or_default().to_owned();
        let ask_for_code = |error: Option<String>| match &code {
            Some((_, prompt)) => Update::NeedCode {
                prompt: prompt.clone(),
                mobile_approval,
                error,
            },
            None if qr => Update::QrCode(first_qr.clone()),
            None if mobile_approval => Update::WaitingApproval("Approve the sign-in in the Steam mobile app.".into()),
            None if confirmations.contains(&Confirmation::EmailConfirmation) => {
                Update::WaitingApproval("Click the confirmation link Steam emailed you.".into())
            }
            None => Update::Busy("Signing in…".into()),
        };
        self.tell(ask_for_code(None));

        let mut qr_url = session.qr_url().map(str::to_owned);
        let tokens: Tokens = loop {
            tokio::select! {
                _ = tokio::time::sleep(session.poll_interval()) => {
                    match session.poll().await {
                        Ok(Some(tokens)) => break tokens,
                        Ok(None) => {
                            if qr && session.qr_url().map(str::to_owned) != qr_url {
                                qr_url = session.qr_url().map(str::to_owned);
                                self.tell(Update::QrCode(qr_url.clone().unwrap_or_default()));
                            }
                        }
                        Err(err) => return Err(Some(describe(&err))),
                    }
                }
                cmd = self.commands.recv() => match cmd {
                    None => return Err(None),
                    Some(Command::CancelLogin) => {
                        conn.disconnect();
                        return Ok(None);
                    }
                    Some(Command::SubmitCode(text)) => {
                        if let Some((kind, _)) = code {
                            self.tell(Update::Busy("Checking code…".into()));
                            let update = match session.submit_code(text.expose(), kind).await {
                                // Tokens arrive on the next poll.
                                Ok(()) => Update::Busy("Signing in…".into()),
                                Err(err) => ask_for_code(Some(describe(&err))),
                            };
                            self.tell(update);
                        }
                    }
                    Some(Command::WindowFocused(focused)) => self.social.set_focused(focused, None),
                    Some(_) => {}
                },
            }
        };

        let saved = SavedLogin::from(&tokens);
        if let Err(err) = tokio::task::spawn_blocking(move || store::save(&saved))
            .await
            .expect("keyring task")
        {
            // Still usable for this session; it just won't be remembered.
            tracing::warn!(%err, "could not save login to the keyring");
        }
        let logon = steam_auth::logon(&conn, &tokens.account_name, &tokens.refresh_token, &self.device)
            .await
            .map_err(|e| Some(describe(&e)))?;
        // Normally gone after a sign-out, but kept if the keyring failed.
        let library = load_cache(&tokens.account_name).await;
        Ok(Some(Online {
            conn,
            events,
            cell_id: logon.cell_id(),
            account_name: tokens.account_name,
            library,
            library_shown: false,
        }))
    }

    async fn stay_online(&mut self, online: Online) -> Ended {
        let steamid = online.conn.steamid().0;
        let name = online.account_name.clone();
        let conn = online.conn.clone();
        #[cfg(target_os = "linux")]
        if let Some(ipc) = self.games.ipc() {
            ipc.auth_tickets().connected(&conn);
        }
        self.update_games(|a| {
            a.conn = Some(conn);
            a.steamid = steamid;
            a.logged_on = true;
            if a.persona_name.is_empty() {
                a.persona_name = name;
            }
        });
        self.social.start(&online.conn);
        let ended = self.online_loop(online).await;
        self.social.stop();
        self.tell_friends();
        self.update_games(|a| {
            a.logged_on = false;
            a.conn = None;
            if matches!(ended, Ended::Logout(_)) {
                // Keep what the games show from the library and installs.
                *a = Account {
                    apps: a.apps.clone(),
                    installed: a.installed.clone(),
                    ..Account::default()
                };
            }
        });
        ended
    }

    async fn online_loop(&mut self, mut online: Online) -> Ended {
        self.tell(Update::LoggedOn {
            account_name: online.account_name.clone(),
            steamid: online.conn.steamid().0,
        });
        self.tell(Update::Busy("Loading your library…".into()));
        self.installer.start_next(&session(&online, &self.http));
        self.tell_installs();
        if self.games.any_running() {
            self.send_playing(&online.conn);
        }

        let mut progress_tick = tokio::time::interval(PROGRESS_INTERVAL);
        progress_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut friends_tick = tokio::time::interval(FRIENDS_INTERVAL);
        friends_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // A new license list supersedes one waiting behind the current fetch.
        // JoinSet aborts in-flight work when this online session ends.
        let mut refreshes = JoinSet::<LibraryRefresh>::new();
        let mut pending_licenses = None;
        let mut update_checks = JoinSet::new();
        let mut achievement_fetches = JoinSet::new();
        let mut achievement_tasks = HashMap::new();
        let mut license_revision = 0u64;
        let link = Link {
            conn: online.conn.clone(),
            http: self.http.clone(),
            cell_id: online.cell_id,
            machine_name: self.device.clone(),
        };

        loop {
            tokio::select! {
                event = online.events.recv() => match event {
                    Some(Event::Packet(packet)) if packet.emsg == EMsg::ClientLicenseList => {
                        // Steam sends this after logon and again when licenses change.
                        let licenses = match packet.decode_body::<CMsgClientLicenseList>() {
                            Ok(list) => list.licenses,
                            Err(err) => {
                                tracing::warn!(%err, "bad license list");
                                continue;
                            }
                        };
                        license_revision = license_revision.wrapping_add(1);
                        update_checks.abort_all();
                        pending_licenses = Some(licenses);
                        start_library_refresh(&mut refreshes, &mut pending_licenses, &online);
                    }
                    Some(Event::Packet(packet)) if packet.emsg == EMsg::ClientAccountInfo => {
                        match packet.decode_body::<CMsgClientAccountInfo>() {
                            Ok(info) => self.update_games(|a| {
                                if let Some(name) = info.persona_name.filter(|n| !n.is_empty()) {
                                    a.persona_name = name;
                                }
                                a.country = info.ip_country.unwrap_or_default();
                            }),
                            Err(err) => tracing::warn!(%err, "bad account info"),
                        }
                    }
                    Some(Event::Packet(packet)) if packet.emsg == EMsg::ClientLoggedOff => {
                        tracing::info!("Steam logged this session off");
                        online.conn.disconnect();
                        return Ended::Disconnected;
                    }
                    Some(Event::Packet(packet)) => {
                        self.persona_packet(&packet);
                        if !self.auth_ticket_packet(&packet) {
                            self.social.on_packet(&packet, &online.conn, &self.apps);
                        }
                    }
                    Some(Event::Disconnected) | None => return Ended::Disconnected,
                },
                result = refreshes.join_next(), if !refreshes.is_empty() => {
                    match result {
                        Some(Ok((cache, result))) => {
                            // Keep partial work after a failed fetch. Its change number
                            // advances only when the whole refresh succeeds.
                            online.library = cache;
                            match result {
                                Ok(changed) => {
                                    if changed || !online.library_shown {
                                        online.library_shown = true;
                                        self.show_library(online.library.apps());
                                    }
                                    save_cache(&online.account_name, &online.library).await;
                                    if pending_licenses.is_none() {
                                        let appids = self.installer.appids_for_update_check();
                                        if !appids.is_empty() {
                                            let conn = online.conn.clone();
                                            let revision = license_revision;
                                            update_checks.spawn(async move {
                                                (revision, library::app_infos(&conn, &appids).await)
                                            });
                                        }
                                    }
                                }
                                // Whatever is on screen (the cached library, if any) stays.
                                Err(err) => tracing::warn!(%err, "could not load library"),
                            }
                        }
                        Some(Err(err)) => tracing::warn!(%err, "library refresh task failed"),
                        None => {}
                    }
                    start_library_refresh(&mut refreshes, &mut pending_licenses, &online);
                }
                result = update_checks.join_next(), if !update_checks.is_empty() => {
                    match result {
                        Some(Ok((revision, Ok(infos)))) if revision == license_revision && refreshes.is_empty() => {
                            if self.installer.apply_update_infos(&infos, &online.library) {
                                self.tell_installs();
                            }
                        }
                        Some(Ok((revision, Err(err)))) if revision == license_revision => {
                            tracing::warn!(%err, "could not check for updates")
                        }
                        Some(Err(err)) if !err.is_cancelled() => tracing::warn!(%err, "update check task failed"),
                        _ => {}
                    }
                }
                result = achievement_fetches.join_next_with_id(), if !achievement_fetches.is_empty() => {
                    match result {
                        Some(Ok((task_id, result))) => {
                            if let Some((appid, request_id)) = achievement_tasks.remove(&task_id) {
                                self.tell(Update::Achievements { appid, request_id, result });
                            }
                        }
                        Some(Err(err)) => {
                            if let Some((appid, request_id)) = achievement_tasks.remove(&err.id()) {
                                self.tell(Update::Achievements {
                                    appid,
                                    request_id,
                                    result: Err("Could not load achievements. Try refreshing.".into()),
                                });
                            }
                            tracing::warn!(%err, "achievement fetch task failed");
                        }
                        None => {}
                    }
                }
                cmd = self.commands.recv() => match cmd {
                    None => {
                        online.conn.disconnect();
                        return Ended::Quit;
                    }
                    Some(Command::Logout) => {
                        online.conn.disconnect();
                        return Ended::Logout(online.account_name);
                    }
                    Some(Command::WantAchievements { appid, request_id }) => {
                        let conn = online.conn.clone();
                        let task = achievement_fetches.spawn(async move {
                            tokio::time::timeout(ACHIEVEMENT_TIMEOUT, stats::fetch(&conn, appid, "english"))
                                .await
                                .map_err(|_| "Steam did not answer. Try refreshing.".to_owned())
                                .and_then(|result| result.map_err(|err| err.to_string()))
                                .and_then(|got| {
                                    (got.stats.eresult == game_ipc::RESULT_OK)
                                        .then_some(got.stats.achievements)
                                        .ok_or_else(|| format!("Steam returned error {}", got.stats.eresult))
                                })
                        });
                        achievement_tasks.insert(task.id(), (appid, request_id));
                    }
                    Some(Command::Launch { appid, option }) if self.cloud_target(appid, &link).is_some() => {
                        let target = self.cloud_target(appid, &link).expect("checked by the guard");
                        self.syncs.before_launch(appid, option, target, &link);
                        self.tell_cloud();
                    }
                    Some(Command::CloudAnswer { appid, answer }) => {
                        let launch = self.syncs.answer(appid, answer, Some(&link));
                        self.tell_cloud();
                        if let Some(option) = launch {
                            self.start_synced(appid, option, &link).await;
                        }
                    }
                    Some(command) => {
                        let changed = self.on_command(command, Some(&online.conn)).await;
                        if changed.installs {
                            self.installer.start_next(&session(&online, &self.http));
                            self.tell_installs();
                        }
                        if changed.playing {
                            self.send_playing(&online.conn);
                        }
                        if changed.reconnect {
                            online.conn.disconnect();
                            return Ended::Reconnect;
                        }
                    }
                },
                (appid, result) = self.installer.finished() => {
                    self.installer.on_finished(appid, result);
                    self.installer.start_next(&session(&online, &self.http));
                    self.tell_installs();
                    let installed = self.installer.ready_dirs().into_iter().filter(|(id, _)| *id == appid).collect();
                    self.games.check_steamworks(installed).await;
                    self.tell(Update::LaunchInfo(self.games.info()));
                }
                appid = self.games.ended() => {
                    self.tell_games();
                    self.send_playing(&online.conn);
                    if let Some(target) = self.cloud_target(appid, &link) {
                        self.syncs.after_exit(appid, target, &link);
                        self.tell_cloud();
                    }
                }
                finished = self.syncs.finished(), if self.syncs.any_syncing() => {
                    let appid = finished.0;
                    let launch = self.syncs.on_finished(finished);
                    self.tell_cloud();
                    if let Some(option) = launch {
                        self.start_synced(appid, option, &link).await;
                    }
                }
                _ = progress_tick.tick(), if self.installer.is_running() => {
                    if self.installer.tick() {
                        self.tell_installs();
                    }
                }
                () = self.social.fetched(&online.conn) => {}
                // Persona states come in bursts; the UI gets them together.
                _ = friends_tick.tick(), if self.social.is_dirty() => self.tell_friends(),
            }
        }
    }
}

/// How often install progress goes to the UI.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);
const ACHIEVEMENT_TIMEOUT: Duration = Duration::from_secs(30);
/// How often friends changes go to the UI, at most.
const FRIENDS_INTERVAL: Duration = Duration::from_millis(250);

impl Client {
    /// Sends the install states, then how any file checks ended with them.
    fn tell_installs(&mut self) {
        self.tell(Update::Installs(self.installer.states()));
        for (appid, result) in self.installer.take_verify_results() {
            self.tell(Update::Verified { appid, result });
        }
        let installed = Arc::new(self.installer.ready_apps());
        self.update_games(|a| a.installed = installed);
    }

    fn show_library(&mut self, apps: Vec<OwnedApp>) {
        self.app_index = apps.iter().enumerate().map(|(i, a)| (a.appid, i)).collect();
        self.apps = Arc::new(apps);
        self.tell(Update::Library(self.apps.clone()));
        let apps = self.apps.clone();
        self.update_games(|a| a.apps = apps);
    }

    /// Hands Steam's messages about auth tickets to the games' socket.
    /// `false` if `packet` is not one.
    fn auth_ticket_packet(&self, packet: &steam_net::Packet) -> bool {
        #[cfg(target_os = "linux")]
        if let Some(ipc) = self.games.ipc() {
            return ipc.auth_tickets().on_packet(packet);
        }
        #[cfg(not(target_os = "linux"))]
        let _ = packet;
        false
    }

    /// Shows the games' socket a persona state, for the players' names games
    /// asked for. The friends list still gets the packet.
    fn persona_packet(&self, packet: &steam_net::Packet) {
        #[cfg(target_os = "linux")]
        if let Some(ipc) = self.games.ipc() {
            ipc.personas().on_packet(packet);
        }
        #[cfg(not(target_os = "linux"))]
        let _ = packet;
    }

    /// Changes what running and future games are told about the account.
    fn update_games(&self, change: impl FnOnce(&mut Account)) {
        #[cfg(target_os = "linux")]
        if let Some(ipc) = self.games.ipc() {
            ipc.update(change);
        }
        #[cfg(not(target_os = "linux"))]
        let _ = change;
    }

    fn tell_games(&self) {
        self.tell(Update::Games(self.games.states()));
    }

    fn tell_friends(&mut self) {
        let view = self.social.take_view(&self.apps);
        self.tell(Update::Friends(view));
    }

    /// Handles the install and game commands, which work online and offline
    /// (`conn` is `None`). Sign-in commands are ignored here.
    async fn on_command(&mut self, command: Command, conn: Option<&Connection>) -> Changed {
        match command {
            // A running game's files stay as they are.
            Command::Install(appid) | Command::Pause(appid) | Command::Uninstall(appid) | Command::Verify(appid)
                if self.games.is_running(appid) =>
            {
                Changed::default()
            }
            Command::Install(appid) => self.install_command(|i| i.enqueue(appid)),
            Command::Pause(appid) => self.install_command(|i| i.pause(appid)),
            Command::Verify(appid) => self.install_command(|i| i.enqueue_verify(appid)),
            Command::Uninstall(appid) => {
                self.installer.uninstall(appid).await;
                self.install_command(|_| {})
            }
            Command::Launch { appid, option } => Changed {
                playing: self.start_game(appid, option, conn).await,
                ..Changed::default()
            },
            Command::CloudAnswer { appid, answer } => {
                let launch = self.syncs.answer(appid, answer, None);
                self.tell_cloud();
                let playing = match launch {
                    Some(option) => self.start_game(appid, option, conn).await,
                    None => false,
                };
                Changed {
                    playing,
                    ..Changed::default()
                }
            }
            Command::Stop(appid) => {
                self.games.stop(appid);
                self.tell_games();
                Changed::default()
            }
            Command::SetCompatTool { appid, tool } => {
                self.games.set_compat_tool(appid, tool).await;
                self.tell(Update::LaunchInfo(self.games.info()));
                Changed::default()
            }
            Command::SetLaunchLine { appid, line } => {
                self.games.set_launch_line(appid, line).await;
                self.tell(Update::LaunchInfo(self.games.info()));
                Changed::default()
            }
            Command::SetStartOption { appid, option } => {
                self.games.set_start_option(appid, option.as_ref()).await;
                self.tell(Update::LaunchInfo(self.games.info()));
                Changed::default()
            }
            Command::SetFavourite { appid, favourite } => {
                self.games.set_favourite(appid, favourite).await;
                self.tell(Update::Favourites(self.games.favourites()));
                Changed::default()
            }
            Command::AddFriend(input) => {
                self.social.add_friend(&input, conn);
                self.tell_friends();
                Changed::default()
            }
            Command::AcceptFriend(id) => {
                self.social.accept(id, conn);
                Changed::default()
            }
            Command::DeclineFriend(id) => {
                self.social.decline(id, conn);
                Changed::default()
            }
            Command::OpenChat(friend) => {
                self.social.open_chat(friend, conn);
                self.tell_friends();
                Changed::default()
            }
            Command::SendMessage { to, text } => {
                self.social.send_message(to, &text, conn);
                self.tell_friends();
                Changed::default()
            }
            Command::Typing(friend) => {
                self.social.typing(friend, conn);
                Changed::default()
            }
            Command::WindowFocused(focused) => {
                self.social.set_focused(focused, conn);
                Changed::default()
            }
            Command::SetStatus(status) => {
                let reconnect = self.social.set_status(status, conn);
                self.tell_friends();
                Changed {
                    reconnect,
                    ..Changed::default()
                }
            }
            Command::WantArt(wanted) => {
                let requests = wanted
                    .into_iter()
                    .filter_map(|(appid, kind)| {
                        let app = &self.apps[*self.app_index.get(&appid)?];
                        Some(ArtRequest {
                            appid,
                            kind,
                            source: app.art.source(kind)?.to_owned(),
                        })
                    })
                    .collect();
                self.art.want(requests);
                Changed::default()
            }
            Command::WantPictures(requests) => {
                self.art.want(requests);
                Changed::default()
            }
            Command::WantStorePage(appid) => {
                self.store.want(appid);
                Changed::default()
            }
            Command::WantAchievements { appid, request_id } => {
                self.tell(Update::Achievements {
                    appid,
                    request_id,
                    result: Err("Connect to Steam to see achievements.".into()),
                });
                Changed::default()
            }
            Command::SetBandwidthLimit(bytes_per_sec) => {
                let error = self
                    .installer
                    .set_bandwidth_limit(bytes_per_sec)
                    .await
                    .err()
                    .map(|err| err.to_string());
                self.tell(Update::BandwidthLimit {
                    bytes_per_sec: self.installer.bandwidth_limit(),
                    error,
                });
                Changed::default()
            }
            Command::LoginWithPassword { .. }
            | Command::LoginWithQr
            | Command::SubmitCode(_)
            | Command::CancelLogin
            | Command::Logout => Changed::default(),
        }
    }

    /// Starts an installed game. Returns whether it is running now.
    async fn start_game(&mut self, appid: u32, option: LaunchOption, conn: Option<&Connection>) -> bool {
        let Some((library, app)) = self.installer.ready(appid) else {
            // A launch can wait on a sync or a question long enough for the
            // game to be uninstalled or start updating meanwhile.
            self.games.fail(
                appid,
                "Can't start",
                "The game isn't installed and ready any more.".into(),
            );
            self.tell_games();
            return false;
        };
        let runtime = self
            .apps
            .iter()
            .find(|a| a.appid == appid)
            .and_then(|a| a.linux_runtime.clone());
        self.games.launch(appid, option, runtime, library, app, conn).await;
        self.tell_games();
        let playing = self.games.is_running(appid);
        if playing {
            self.tell(Update::LastPlayed(self.games.last_played()));
        }
        playing
    }

    /// Starts a game once its files are synced, and tells Steam it is playing.
    async fn start_synced(&mut self, appid: u32, option: LaunchOption, link: &Link) {
        if self.start_game(appid, option, Some(&link.conn)).await {
            self.send_playing(&link.conn);
        }
    }

    /// What of `appid`'s Steam Cloud files sync around play, if any: for an
    /// installed game, not running, that saves through the shim or has
    /// Auto-Cloud files it can reach here.
    fn cloud_target(&self, appid: u32, link: &Link) -> Option<Target> {
        if !self.syncs.enabled() || self.games.is_running(appid) {
            return None;
        }
        let (library, app) = self.installer.ready(appid)?;
        let platform = if app.windows_build {
            cloud::Platform::Windows
        } else {
            cloud::Platform::Linux
        };
        let api_files = self.games.uses_shim_storage(appid);
        let rules = self
            .apps
            .iter()
            .find(|a| a.appid == appid)
            .map(|a| &a.auto_cloud)
            .filter(|rules| !rules.is_empty());
        let auto_cloud = match rules {
            Some(rules) => {
                let install_dir = library.install_path(&app.installdir).ok()?;
                // Where the runner has Proton make it: see `RunDirs::compat_data`.
                let prefix = (platform == cloud::Platform::Windows && !cfg!(windows))
                    .then(|| {
                        Some(
                            crate::dirs::app_data_dir()?
                                .join("compatdata")
                                .join(appid.to_string())
                                .join("pfx"),
                        )
                    })
                    .flatten();
                rules.folders(&Places::new(platform, install_dir, prefix, link.conn.steamid().0))
            }
            None => Vec::new(),
        };
        (api_files || !auto_cloud.is_empty()).then_some(Target {
            platform,
            api_files,
            auto_cloud,
        })
    }

    fn tell_cloud(&self) {
        self.tell(Update::Cloud(self.syncs.states()));
    }

    fn install_command(&mut self, change: impl FnOnce(&mut Installer)) -> Changed {
        change(&mut self.installer);
        self.tell_installs();
        Changed {
            installs: true,
            ..Changed::default()
        }
    }

    /// Tells Steam which games are running, so friends see it and playtime counts.
    fn send_playing(&self, conn: &Connection) {
        if let Err(err) = conn.send(EMsg::ClientGamesPlayedWithDataBlob, &self.games.games_played()) {
            tracing::warn!(%err, "could not tell Steam what is being played");
        }
    }
}

/// What a command changed, for the online loop to act on.
#[derive(Debug, Default)]
struct Changed {
    /// The install queue changed.
    installs: bool,
    /// The set of running games changed.
    playing: bool,
    /// Log on again (the friends status went to Offline).
    reconnect: bool,
}

fn session<'a>(online: &'a Online, http: &'a cm::HttpClient) -> Session<'a> {
    Session {
        conn: &online.conn,
        cell_id: online.cell_id,
        http,
        library: &online.library,
    }
}

/// Forgets the saved login and the cached library of `account`.
async fn forget(account: String) {
    let cleared = tokio::task::spawn_blocking(move || (store::clear(), cache::clear(&account)))
        .await
        .expect("sign-out task");
    if let Err(err) = cleared.0 {
        tracing::warn!(%err, "could not clear saved login");
    }
    if let Err(err) = cleared.1 {
        tracing::warn!(%err, "could not delete library cache");
    }
}

async fn load_cache(account: &str) -> LibraryCache {
    let account = account.to_owned();
    tokio::task::spawn_blocking(move || cache::load(&account))
        .await
        .expect("cache task")
        .unwrap_or_default()
}

async fn save_cache(account: &str, library: &LibraryCache) {
    let (account, library) = (account.to_owned(), library.clone());
    let saved = tokio::task::spawn_blocking(move || cache::save(&account, &library))
        .await
        .expect("cache task");
    if let Err(err) = saved {
        tracing::warn!(%err, "could not save library cache");
    }
}

async fn connect(http: &cm::HttpClient) -> Result<(Connection, mpsc::UnboundedReceiver<Event>), steam_auth::Error> {
    let servers = cm::fetch_servers(http, 0).await?;
    let mut last_err = steam_net::Error::NoServers;
    for server in servers.iter().take(3) {
        match Connection::connect(server).await {
            Ok(pair) => return Ok(pair),
            Err(err) => {
                tracing::warn!(endpoint = %server.endpoint, %err, "CM connect failed");
                last_err = err;
            }
        }
    }
    Err(last_err.into())
}

/// Network trouble worth retrying, as opposed to Steam rejecting the login.
fn is_transient(err: &steam_auth::Error) -> bool {
    match err {
        steam_auth::Error::Net(steam_net::Error::EResult { eresult, .. }) => {
            // Busy, ServiceUnavailable, TryAnotherCM, RateLimitExceeded
            matches!(eresult, 10 | 20 | 48 | 84)
        }
        steam_auth::Error::Net(_) => true,
        _ => false,
    }
}

/// Turns an error into a sentence for the login screen.
fn describe(err: &steam_auth::Error) -> String {
    if let steam_auth::Error::Net(steam_net::Error::EResult { eresult, .. }) = err {
        let text = match eresult {
            5 => "Wrong account name or password.",
            65 | 88 => "That Steam Guard code is wrong. Try again.",
            84 | 87 => "Too many attempts. Wait a while, then try again.",
            9 | 27 => "The sign-in request expired. Start again.",
            _ => "",
        };
        if !text.is_empty() {
            return text.to_owned();
        }
    }
    if let steam_auth::Error::Net(net) = err
        && !matches!(net, steam_net::Error::EResult { .. })
    {
        return format!("Can't reach Steam: {net}");
    }
    err.to_string()
}

fn device_name() -> String {
    std::fs::read_to_string("/etc/hostname")
        .ok()
        .map(|h| h.trim().to_owned())
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "rusty-vapor".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_hides_what_the_player_typed() {
        let commands = [
            Command::LoginWithPassword {
                account: "player".into(),
                password: Secret::new("hunter2"),
            },
            Command::SubmitCode(Secret::new("H4X0R")),
        ];
        for command in commands {
            let shown = format!("{command:?}");
            assert!(!shown.contains("hunter2") && !shown.contains("H4X0R"), "{shown}");
        }
    }
}
