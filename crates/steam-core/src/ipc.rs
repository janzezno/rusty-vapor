//! The socket that games' `steamclient` shim talks to.
//!
//! [`Ipc::start`] listens on a Unix socket in rusty-vapor's data folder
//! (only the user can open it). Each game start gets a token from
//! [`Ipc::register`], passed to the game in its environment, along with the
//! game's ownership ticket if there is one. A shim that
//! connects with a known token gets a [`Session`] for that game, built from
//! the [`Account`] the client keeps up to date, and then a [`Logon`] message
//! whenever the sign-in state changes. Requests for stats, auth tickets and
//! leaderboards go to Steam through the account's connection;
//! [`Ipc::auth_tickets`] keeps the tickets in use, and [`Ipc::personas`] the
//! names of other players games asked about. See the `game-ipc` crate for the messages.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use game_ipc::{
    AuthSessionValidated, AuthTicket, AuthTicketConfirmed, Dlc, FromGame, InstalledApp, LeaderboardEntries,
    LeaderboardFound, Logon, Personas, RESULT_FAIL, RESULT_NO_CONNECTION, RESULT_OK, ScoreUploaded, Session, Stats,
    StatsStored, ToGame, from_game, to_game,
};
use prost::Message;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, watch};

use crate::auth_tickets::{AuthTickets, GameId};
use crate::games::Account;
use crate::library::AppKind;
use crate::personas::PersonaNames;
use crate::{leaderboards, stats};

/// A shim gets this long to say who it is.
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
/// The only language rusty-vapor installs games in so far.
const LANGUAGE: &str = "english";
/// How long a new auth ticket waits for Steam to confirm it. Steam doesn't
/// always confirm a ticket it took (SteamKit issue 1567), so the game is then
/// told it is good anyway.
const ACK_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a new auth ticket waits for a new ownership ticket, when the one
/// from the game's start is missing or expired.
const OWNERSHIP_TIMEOUT: Duration = Duration::from_secs(5);
/// `EAuthSessionResponse::AuthTicketInvalid`, for a ticket rusty-vapor
/// couldn't read or couldn't send to Steam.
const RESPONSE_TICKET_INVALID: i32 = 8;
/// How long a game's `RequestUserInformation` waits for Steam to name the
/// player. The game waits for a callback, so this only bounds the work.
const NAME_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a leaderboard download waits for the names of the players in
/// it. Games often read the names once, as soon as the entries are in.
const ENTRY_NAMES_TIMEOUT: Duration = Duration::from_secs(2);

/// What a game start's token stands for.
#[derive(Clone)]
struct Grant {
    appid: u32,
    /// Its ownership ticket; empty if there is none.
    ticket: Arc<Vec<u8>>,
}

/// The running server. Cloning gives another handle to it.
#[derive(Clone)]
pub struct Ipc {
    inner: Arc<Inner>,
}

struct Inner {
    path: PathBuf,
    /// Sent to games as [`Session::userdata`].
    userdata: PathBuf,
    /// Tokens of started games, and what each start was given.
    tokens: Mutex<HashMap<String, Grant>>,
    account: watch::Sender<Account>,
    auth: AuthTickets,
    personas: Arc<PersonaNames>,
}

impl Ipc {
    /// Listens at `path`, replacing a socket left over from an earlier run.
    /// Games are told to keep their files under `userdata`. Fails if another
    /// rusty-vapor is listening there. Call within a tokio runtime.
    pub fn start(path: PathBuf, userdata: PathBuf) -> io::Result<Ipc> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
            set_mode(dir, 0o700)?;
        }
        if path.exists() {
            if std::os::unix::net::UnixStream::connect(&path).is_ok() {
                return Err(io::Error::new(
                    io::ErrorKind::AddrInUse,
                    format!("another rusty-vapor is listening at {}", path.display()),
                ));
            }
            std::fs::remove_file(&path)?;
        }
        let listener = UnixListener::bind(&path)?;
        set_mode(&path, 0o600)?;
        let inner = Arc::new(Inner {
            path,
            userdata,
            tokens: Mutex::default(),
            account: watch::Sender::new(Account::default()),
            auth: AuthTickets::default(),
            personas: Arc::default(),
        });
        tokio::spawn(accept(listener, inner.clone()));
        tracing::info!(path = %inner.path.display(), "listening for games");
        Ok(Ipc { inner })
    }

    pub fn path(&self) -> &Path {
        &self.inner.path
    }

    /// A new token for a start of `appid`, whose ownership ticket is `ticket`.
    /// It stays valid until [`Ipc::forget`], as a game may connect from more
    /// than one process.
    pub fn register(&self, appid: u32, ticket: Option<Vec<u8>>) -> String {
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).expect("the OS has random numbers");
        let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let grant = Grant {
            appid,
            ticket: Arc::new(ticket.unwrap_or_default()),
        };
        self.inner.tokens.lock().unwrap().insert(token.clone(), grant);
        token
    }

    pub fn forget(&self, token: &str) {
        self.inner.tokens.lock().unwrap().remove(token);
    }

    /// Changes what games are told; connected games hear about sign-ins and sign-outs.
    pub fn update(&self, change: impl FnOnce(&mut Account)) {
        self.inner.account.send_modify(change);
    }

    /// The auth tickets connected games use. The client hands it Steam's
    /// messages about them, and tells it about each new connection.
    pub fn auth_tickets(&self) -> &AuthTickets {
        &self.inner.auth
    }

    /// Other players' names games asked for. The client hands it Steam's
    /// persona states.
    pub fn personas(&self) -> &PersonaNames {
        &self.inner.personas
    }
}

/// Keeps a connected game's auth tickets until it goes.
struct AuthGame<'a> {
    inner: &'a Inner,
    id: GameId,
}

impl Drop for AuthGame<'_> {
    fn drop(&mut self) {
        let conn = {
            let account = self.inner.account.borrow();
            account.conn.clone().filter(|_| account.logged_on)
        };
        self.inner.auth.remove_game(self.id, conn.as_ref());
    }
}

/// The session a start is told about on connecting.
fn session(account: &Account, grant: &Grant, userdata: &Path) -> Session {
    let appid = grant.appid;
    let mut owned_apps: Vec<u32> = account.apps.iter().map(|a| a.appid).collect();
    owned_apps.sort_unstable();
    owned_apps.dedup();
    let mut dlc: Vec<Dlc> = account
        .apps
        .iter()
        .filter(|a| a.kind == AppKind::Dlc && a.parent == Some(appid))
        .map(|a| Dlc {
            appid: a.appid,
            name: a.name.clone(),
        })
        .collect();
    dlc.sort_by_key(|d| d.appid);
    // Offline the account isn't known, but its ticket says who it is.
    let steamid = match account.steamid {
        0 => crate::tickets::parse(&grant.ticket).map_or(0, |t| t.steamid),
        id => id,
    };
    Session {
        appid,
        steamid,
        persona_name: account.persona_name.clone(),
        logged_on: account.logged_on,
        language: LANGUAGE.to_owned(),
        owned_apps,
        dlc,
        installed: account
            .installed
            .iter()
            .map(|(appid, dir, buildid)| InstalledApp {
                appid: *appid,
                dir: dir.to_string_lossy().into_owned(),
                buildid: *buildid,
            })
            .collect(),
        country: account.country.clone(),
        userdata: userdata.to_string_lossy().into_owned(),
        ownership_ticket: grant.ticket.to_vec(),
    }
}

async fn accept(listener: UnixListener, inner: Arc<Inner>) {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                let inner = inner.clone();
                tokio::spawn(async move {
                    if let Err(err) = serve(stream, &inner).await {
                        tracing::warn!(%err, "game connection ended");
                    }
                });
            }
            Err(err) => {
                tracing::warn!(%err, "could not accept a game connection");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
}

async fn serve(stream: UnixStream, inner: &Inner) -> io::Result<()> {
    let (mut reader, mut writer) = stream.into_split();
    let hello = tokio::time::timeout(HELLO_TIMEOUT, read::<FromGame>(&mut reader))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "no hello"))??;
    let Some(from_game::Msg::Hello(hello)) = hello.msg else {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "expected a hello"));
    };
    let Some(grant) = inner.tokens.lock().unwrap().get(&hello.token).cloned() else {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "unknown token"));
    };
    let appid = grant.appid;
    tracing::info!(appid, pid = hello.pid, "game connected");

    let mut account = inner.account.subscribe();
    let (session, mut sent, name) = {
        let account = account.borrow_and_update();
        let name = account.apps.iter().find(|a| a.appid == appid).map(|a| a.name.clone());
        (
            session(&account, &grant, &inner.userdata),
            (account.logged_on, account.steamid),
            name,
        )
    };
    write(&mut writer, &to_game::Msg::Session(session)).await?;
    // Messages for the game that don't answer a request of its own.
    let (notes_tx, mut notes) = mpsc::unbounded_channel();
    let auth = AuthGame {
        inner,
        id: inner.auth.add_game(notes_tx.clone()),
    };
    let mut game = Game {
        appid,
        name: name.unwrap_or_else(|| format!("App {appid}")),
        stats: stats::GameStats::default(),
        auth_id: auth.id,
        ownership: grant.ticket.to_vec(),
        notes: notes_tx,
    };

    // Read on a task of its own: a read cut off half-way would lose bytes.
    let (msg_tx, mut msgs) = mpsc::channel(16);
    tokio::spawn(async move {
        loop {
            let msg = read::<FromGame>(&mut reader).await;
            let stop = msg.is_err();
            if msg_tx.send(msg).await.is_err() || stop {
                return;
            }
        }
    });

    loop {
        tokio::select! {
            changed = account.changed() => {
                if changed.is_err() {
                    return Ok(());
                }
                let now = {
                    let account = account.borrow_and_update();
                    (account.logged_on, account.steamid)
                };
                if now != sent {
                    sent = now;
                    let logon = Logon { logged_on: now.0, steamid: now.1 };
                    write(&mut writer, &to_game::Msg::Logon(logon)).await?;
                }
            }
            msg = msgs.recv() => match msg {
                Some(Ok(FromGame { msg: Some(msg) })) => {
                    let conn = {
                        let account = account.borrow();
                        account.conn.clone().filter(|_| account.logged_on)
                    };
                    if let Some(reply) = answer(&mut game, msg, conn, &inner.auth, &inner.personas).await {
                        write(&mut writer, &reply).await?;
                    }
                }
                Some(Ok(_)) => {}
                Some(Err(err)) if err.kind() == io::ErrorKind::UnexpectedEof => {
                    tracing::info!(appid, pid = hello.pid, "game disconnected");
                    return Ok(());
                }
                Some(Err(err)) => return Err(err),
                None => return Ok(()),
            },
            Some(note) = notes.recv() => write(&mut writer, &note).await?,
        }
    }
}

/// A connected game, as far as its requests go.
struct Game {
    appid: u32,
    name: String,
    /// As Steam last sent them, with the game's stores since.
    stats: stats::GameStats,
    auth_id: GameId,
    /// Steam's ownership ticket for the game, which its auth tickets carry;
    /// empty if there is none.
    ownership: Vec<u8>,
    /// For messages sent later, once Steam answers.
    notes: mpsc::UnboundedSender<to_game::Msg>,
}

impl Game {
    /// The ownership ticket, first asking Steam for a new one if the one from
    /// the game's start is missing or about to expire. An auth ticket carrying
    /// an expired one is refused.
    async fn fresh_ownership(&mut self, conn: &steam_net::Connection) -> &[u8] {
        const MARGIN: u32 = 60;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as u32);
        let stale = crate::tickets::parse(&self.ownership).is_none_or(|t| t.expires < now.saturating_add(MARGIN));
        if stale {
            match tokio::time::timeout(OWNERSHIP_TIMEOUT, crate::tickets::fetch(conn, self.appid)).await {
                Ok(Ok(ticket)) => self.ownership = ticket,
                Ok(Err(err)) => tracing::warn!(appid = self.appid, %err, "no ownership ticket from Steam"),
                Err(_) => tracing::warn!(appid = self.appid, "Steam did not send the ownership ticket in time"),
            }
        }
        &self.ownership
    }
}

/// Answers a request from the game, asking Steam through `conn` (if signed in).
async fn answer(
    game: &mut Game,
    msg: from_game::Msg,
    conn: Option<steam_net::Connection>,
    auth: &AuthTickets,
    personas: &Arc<PersonaNames>,
) -> Option<to_game::Msg> {
    const FAIL: i32 = RESULT_FAIL;
    let appid = game.appid;
    Some(match msg {
        from_game::Msg::Hello(_) => return None,
        from_game::Msg::GetAuthTicket(req) => {
            let handle = req.handle;
            let failed = |eresult| {
                to_game::Msg::AuthTicket(AuthTicket {
                    handle,
                    eresult,
                    ticket: Vec::new(),
                })
            };
            let Some(conn) = conn else {
                return Some(failed(RESULT_NO_CONNECTION));
            };
            let web_api = req.for_web_api.then_some(req.identity.as_str());
            let id = game.auth_id;
            let ownership = game.fresh_ownership(&conn).await;
            match auth.create(&conn, id, handle, appid, ownership, web_api) {
                Ok((ticket, confirmed)) => {
                    let notes = game.notes.clone();
                    tokio::spawn(async move {
                        let eresult = match tokio::time::timeout(ACK_TIMEOUT, confirmed).await {
                            Ok(Ok(())) => RESULT_OK,
                            // Cancelled, or the game left, before Steam answered.
                            Ok(Err(_)) => FAIL,
                            Err(_) => {
                                tracing::info!(
                                    appid,
                                    handle,
                                    "Steam did not confirm the auth ticket; it may work anyway"
                                );
                                RESULT_OK
                            }
                        };
                        let _ = notes.send(to_game::Msg::AuthTicketConfirmed(AuthTicketConfirmed {
                            handle,
                            eresult,
                        }));
                    });
                    to_game::Msg::AuthTicket(AuthTicket {
                        handle,
                        eresult: RESULT_OK,
                        ticket,
                    })
                }
                Err(err) => {
                    tracing::warn!(appid, %err, "no auth ticket for the game");
                    failed(FAIL)
                }
            }
        }
        from_game::Msg::CancelAuthTicket(cancel) => {
            auth.cancel(conn.as_ref(), game.auth_id, cancel.handle);
            return None;
        }
        from_game::Msg::BeginAuthSession(begin) => {
            let steamid = begin.steamid;
            let sent = conn.is_some_and(|conn| auth.begin(&conn, game.auth_id, appid, steamid, &begin.ticket));
            if sent {
                return None;
            }
            to_game::Msg::AuthSessionValidated(AuthSessionValidated {
                steamid,
                response: RESPONSE_TICKET_INVALID,
                owner_steamid: 0,
            })
        }
        from_game::Msg::EndAuthSession(end) => {
            auth.end(conn.as_ref(), game.auth_id, end.steamid);
            return None;
        }
        from_game::Msg::FindLeaderboard(req) => {
            let call = req.call;
            let failed = move |eresult| {
                to_game::Msg::LeaderboardFound(LeaderboardFound {
                    call,
                    eresult,
                    ..LeaderboardFound::default()
                })
            };
            let Some(conn) = conn else {
                return Some(failed(RESULT_NO_CONNECTION));
            };
            spawn_answer(game, async move {
                match leaderboards::find(&conn, appid, &req).await {
                    Ok(found) => {
                        tracing::info!(appid, eresult = found.eresult, id = found.id, "leaderboard");
                        to_game::Msg::LeaderboardFound(found)
                    }
                    Err(err) => {
                        tracing::warn!(appid, %err, "could not find the leaderboard");
                        failed(FAIL)
                    }
                }
            });
            return None;
        }
        from_game::Msg::UploadScore(req) => {
            let call = req.call;
            let failed = move |eresult| {
                to_game::Msg::ScoreUploaded(ScoreUploaded {
                    call,
                    eresult,
                    ..ScoreUploaded::default()
                })
            };
            let Some(conn) = conn else {
                return Some(failed(RESULT_NO_CONNECTION));
            };
            spawn_answer(game, async move {
                match leaderboards::upload(&conn, appid, &req).await {
                    Ok(uploaded) => {
                        tracing::info!(
                            appid,
                            leaderboard = req.leaderboard,
                            eresult = uploaded.eresult,
                            changed = uploaded.score_changed,
                            "uploaded a leaderboard score"
                        );
                        to_game::Msg::ScoreUploaded(uploaded)
                    }
                    Err(err) => {
                        tracing::warn!(appid, %err, "could not upload the leaderboard score");
                        failed(FAIL)
                    }
                }
            });
            return None;
        }
        from_game::Msg::DownloadEntries(req) => {
            let call = req.call;
            let failed = move |eresult| {
                to_game::Msg::LeaderboardEntries(LeaderboardEntries {
                    call,
                    eresult,
                    ..LeaderboardEntries::default()
                })
            };
            let Some(conn) = conn else {
                return Some(failed(RESULT_NO_CONNECTION));
            };
            let (personas, notes) = (personas.clone(), game.notes.clone());
            spawn_answer(game, async move {
                match leaderboards::entries(&conn, appid, &req).await {
                    Ok(got) => {
                        // Sent first, so the names are there when the game reads the entries.
                        let ids: Vec<u64> = got.entries.iter().map(|e| e.steamid).collect();
                        let named = personas.names(&conn, &ids, ENTRY_NAMES_TIMEOUT).await;
                        if !named.is_empty() {
                            let _ = notes.send(to_game::Msg::Personas(Personas { personas: named }));
                        }
                        tracing::debug!(
                            appid,
                            leaderboard = req.leaderboard,
                            eresult = got.eresult,
                            entries = got.entries.len(),
                            "leaderboard entries"
                        );
                        to_game::Msg::LeaderboardEntries(got)
                    }
                    Err(err) => {
                        tracing::warn!(appid, %err, "could not download leaderboard entries");
                        failed(FAIL)
                    }
                }
            });
            return None;
        }
        from_game::Msg::RequestPersonas(req) => {
            // Offline, the shim doesn't ask.
            let conn = conn?;
            let personas = personas.clone();
            spawn_answer(game, async move {
                let named = personas.names(&conn, &req.steamids, NAME_TIMEOUT).await;
                to_game::Msg::Personas(Personas { personas: named })
            });
            return None;
        }
        from_game::Msg::RequestStats(_) => {
            let stats = match conn {
                None => Stats {
                    eresult: RESULT_NO_CONNECTION,
                    ..Stats::default()
                },
                Some(conn) => match stats::fetch(&conn, appid, LANGUAGE).await {
                    Ok(got) => {
                        tracing::info!(
                            appid,
                            eresult = got.stats.eresult,
                            stats = got.stats.stats.len(),
                            achievements = got.stats.achievements.len(),
                            "game's stats"
                        );
                        game.stats = got.clone();
                        got.stats
                    }
                    Err(err) => {
                        tracing::warn!(appid, %err, "could not get the game's stats");
                        Stats {
                            eresult: FAIL,
                            ..Stats::default()
                        }
                    }
                },
            };
            to_game::Msg::Stats(stats)
        }
        from_game::Msg::StoreStats(store) => {
            let stored = match conn {
                None => StatsStored {
                    eresult: RESULT_NO_CONNECTION,
                    reverted: vec![],
                },
                Some(conn) => match stats::store(&conn, appid, game.stats.crc, &store.values).await {
                    Ok(stored) => {
                        tracing::info!(
                            appid,
                            values = store.values.len(),
                            eresult = stored.eresult,
                            reverted = stored.reverted.len(),
                            "stored the game's stats"
                        );
                        game.stats.crc = stored.crc;
                        if stored.eresult == game_ipc::RESULT_OK {
                            let now = std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .map_or(0, |d| d.as_secs() as u32);
                            let unlocked = stats::apply(&mut game.stats.stats, &store.values, &stored.reverted, now);
                            for a in unlocked {
                                tracing::info!(appid, achievement = %a.name, "achievement unlocked");
                                let title = match a.display_name.as_str() {
                                    "" => a.name,
                                    shown => shown.to_owned(),
                                };
                                let body = format!("{}\n{}", game.name, a.description);
                                tokio::spawn(async move {
                                    crate::notify::show(&format!("Achievement unlocked: {title}"), &body).await;
                                });
                            }
                        }
                        StatsStored {
                            eresult: stored.eresult,
                            reverted: stored.reverted,
                        }
                    }
                    Err(err) => {
                        tracing::warn!(appid, %err, "could not store the game's stats");
                        StatsStored {
                            eresult: FAIL,
                            reverted: vec![],
                        }
                    }
                },
            };
            to_game::Msg::StatsStored(stored)
        }
    })
}

/// Sends the game what `answer` comes to, without holding up its other
/// requests: leaderboard downloads can take a while, and games ask for
/// several at once.
fn spawn_answer(game: &Game, answer: impl Future<Output = to_game::Msg> + Send + 'static) {
    let notes = game.notes.clone();
    tokio::spawn(async move {
        // The game may have gone meanwhile.
        let _ = notes.send(answer.await);
    });
}

async fn read<M: Message + Default>(r: &mut (impl AsyncRead + Unpin)) -> io::Result<M> {
    let mut header = [0; 4];
    r.read_exact(&mut header).await?;
    let mut body = vec![0; game_ipc::frame_len(header)?];
    r.read_exact(&mut body).await?;
    M::decode(body.as_slice()).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

async fn write(w: &mut (impl AsyncWrite + Unpin), msg: &to_game::Msg) -> io::Result<()> {
    let msg = ToGame { msg: Some(msg.clone()) };
    w.write_all(&game_ipc::frame(&msg)).await
}

fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::OwnedApp;

    fn app(appid: u32, kind: AppKind, parent: Option<u32>) -> OwnedApp {
        OwnedApp {
            appid,
            name: format!("App {appid}"),
            kind,
            launch: vec![],
            linux_runtime: None,
            parent,
            art: Default::default(),
            auto_cloud: Default::default(),
        }
    }

    /// A shim's side of the connection, in blocking code on its own thread.
    fn connect(path: &Path, token: &str) -> std::os::unix::net::UnixStream {
        let mut stream = std::os::unix::net::UnixStream::connect(path).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let hello = FromGame {
            msg: Some(from_game::Msg::Hello(game_ipc::Hello {
                token: token.into(),
                pid: 1,
            })),
        };
        game_ipc::write_message(&mut stream, &hello).unwrap();
        stream
    }

    #[tokio::test]
    async fn game_gets_its_session_and_logon_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let ipc = Ipc::start(tmp.path().join("run/ipc.sock"), tmp.path().join("userdata")).unwrap();
        ipc.update(|a| {
            a.steamid = 76561197960287930;
            a.persona_name = "Player".into();
            a.apps = Arc::new(vec![
                app(30, AppKind::Game, None),
                app(10, AppKind::Game, None),
                app(11, AppKind::Dlc, Some(10)),
                app(31, AppKind::Dlc, Some(30)),
            ]);
            a.installed = Arc::new(vec![(10, tmp.path().join("Game"), 7)]);
        });
        let ticket = crate::tickets::tests::ticket(76561197960287930, 10);
        let token = ipc.register(10, Some(ticket.clone()));
        let path = ipc.path().to_path_buf();

        let shim = std::thread::spawn(move || {
            let mut stream = connect(&path, &token);
            let first: ToGame = game_ipc::read_message(&mut stream).unwrap();
            let second: ToGame = game_ipc::read_message(&mut stream).unwrap();
            (first, second)
        });
        // Signing in after the game connected reaches it.
        tokio::time::sleep(Duration::from_millis(200)).await;
        ipc.update(|a| a.logged_on = true);
        let (first, second) = tokio::task::spawn_blocking(move || shim.join().unwrap()).await.unwrap();

        let Some(to_game::Msg::Session(session)) = first.msg else {
            panic!("{first:?}");
        };
        assert_eq!(session.appid, 10);
        assert_eq!(session.steamid, 76561197960287930);
        assert_eq!(session.persona_name, "Player");
        assert!(!session.logged_on);
        assert_eq!(session.owned_apps, [10, 11, 30, 31]);
        assert_eq!(session.dlc.iter().map(|d| d.appid).collect::<Vec<_>>(), [11]);
        assert_eq!(session.installed.len(), 1);
        assert_eq!(session.installed[0].buildid, 7);
        assert_eq!(session.language, "english");
        assert_eq!(Path::new(&session.userdata), tmp.path().join("userdata"));
        assert_eq!(session.ownership_ticket, ticket);
        assert_eq!(
            second.msg,
            Some(to_game::Msg::Logon(Logon {
                logged_on: true,
                steamid: 76561197960287930
            }))
        );
    }

    #[test]
    fn offline_the_ticket_says_who_the_player_is() {
        let grant = |ticket: Option<Vec<u8>>| Grant {
            appid: 10,
            ticket: Arc::new(ticket.unwrap_or_default()),
        };
        let ticket = crate::tickets::tests::ticket(76561197960287930, 10);
        let offline = Account::default();
        let userdata = Path::new("/userdata");
        assert_eq!(session(&offline, &grant(None), userdata).steamid, 0);
        assert_eq!(
            session(&offline, &grant(Some(ticket.clone())), userdata).steamid,
            76561197960287930
        );
        let online = Account {
            steamid: 76561197960287931,
            ..Account::default()
        };
        assert_eq!(
            session(&online, &grant(Some(ticket)), userdata).steamid,
            76561197960287931
        );
    }

    #[tokio::test]
    async fn stats_need_a_connection() {
        let tmp = tempfile::tempdir().unwrap();
        let ipc = Ipc::start(tmp.path().join("ipc.sock"), tmp.path().join("userdata")).unwrap();
        let token = ipc.register(10, None);
        let path = ipc.path().to_path_buf();
        let replies = tokio::task::spawn_blocking(move || {
            let mut stream = connect(&path, &token);
            let _session: ToGame = game_ipc::read_message(&mut stream).unwrap();
            let mut ask = |msg| {
                game_ipc::write_message(&mut stream, &FromGame { msg: Some(msg) }).unwrap();
                game_ipc::read_message::<ToGame>(&mut stream).unwrap().msg
            };
            let stats = ask(from_game::Msg::RequestStats(game_ipc::RequestStats {}));
            let values = vec![game_ipc::StatValue { id: 1, value: 1 }];
            let stored = ask(from_game::Msg::StoreStats(game_ipc::StoreStats { values }));
            (stats, stored)
        })
        .await
        .unwrap();
        assert_eq!(
            replies.0,
            Some(to_game::Msg::Stats(Stats {
                eresult: RESULT_NO_CONNECTION,
                ..Stats::default()
            }))
        );
        assert_eq!(
            replies.1,
            Some(to_game::Msg::StatsStored(StatsStored {
                eresult: RESULT_NO_CONNECTION,
                reverted: vec![]
            }))
        );
    }

    #[tokio::test]
    async fn auth_tickets_need_a_connection() {
        let tmp = tempfile::tempdir().unwrap();
        let ipc = Ipc::start(tmp.path().join("ipc.sock"), tmp.path().join("userdata")).unwrap();
        let token = ipc.register(10, None);
        let path = ipc.path().to_path_buf();
        let replies = tokio::task::spawn_blocking(move || {
            let mut stream = connect(&path, &token);
            let _session: ToGame = game_ipc::read_message(&mut stream).unwrap();
            let mut ask = |msg| {
                game_ipc::write_message(&mut stream, &FromGame { msg: Some(msg) }).unwrap();
                game_ipc::read_message::<ToGame>(&mut stream).unwrap().msg
            };
            let get = ask(from_game::Msg::GetAuthTicket(game_ipc::GetAuthTicket {
                handle: 3,
                for_web_api: false,
                identity: String::new(),
            }));
            let begin = ask(from_game::Msg::BeginAuthSession(game_ipc::BeginAuthSession {
                steamid: 7,
                ticket: vec![1, 2, 3],
            }));
            (get, begin)
        })
        .await
        .unwrap();
        assert_eq!(
            replies.0,
            Some(to_game::Msg::AuthTicket(AuthTicket {
                handle: 3,
                eresult: RESULT_NO_CONNECTION,
                ticket: vec![],
            }))
        );
        assert_eq!(
            replies.1,
            Some(to_game::Msg::AuthSessionValidated(AuthSessionValidated {
                steamid: 7,
                response: RESPONSE_TICKET_INVALID,
                owner_steamid: 0,
            }))
        );
    }

    #[tokio::test]
    async fn leaderboards_need_a_connection() {
        let tmp = tempfile::tempdir().unwrap();
        let ipc = Ipc::start(tmp.path().join("ipc.sock"), tmp.path().join("userdata")).unwrap();
        let token = ipc.register(10, None);
        let path = ipc.path().to_path_buf();
        let replies = tokio::task::spawn_blocking(move || {
            let mut stream = connect(&path, &token);
            let _session: ToGame = game_ipc::read_message(&mut stream).unwrap();
            let mut ask = |msg| {
                game_ipc::write_message(&mut stream, &FromGame { msg: Some(msg) }).unwrap();
                game_ipc::read_message::<ToGame>(&mut stream).unwrap().msg
            };
            [
                ask(from_game::Msg::FindLeaderboard(game_ipc::FindLeaderboard {
                    call: 1,
                    name: "Fastest".into(),
                    ..Default::default()
                })),
                ask(from_game::Msg::UploadScore(game_ipc::UploadScore {
                    call: 2,
                    leaderboard: 42,
                    ..Default::default()
                })),
                ask(from_game::Msg::DownloadEntries(game_ipc::DownloadEntries {
                    call: 3,
                    leaderboard: 42,
                    ..Default::default()
                })),
            ]
        })
        .await
        .unwrap();
        assert_eq!(
            replies,
            [
                Some(to_game::Msg::LeaderboardFound(LeaderboardFound {
                    call: 1,
                    eresult: RESULT_NO_CONNECTION,
                    ..Default::default()
                })),
                Some(to_game::Msg::ScoreUploaded(ScoreUploaded {
                    call: 2,
                    eresult: RESULT_NO_CONNECTION,
                    ..Default::default()
                })),
                Some(to_game::Msg::LeaderboardEntries(LeaderboardEntries {
                    call: 3,
                    eresult: RESULT_NO_CONNECTION,
                    ..Default::default()
                })),
            ]
        );
    }

    #[tokio::test]
    async fn unknown_token_is_turned_away() {
        let tmp = tempfile::tempdir().unwrap();
        let ipc = Ipc::start(tmp.path().join("ipc.sock"), tmp.path().join("userdata")).unwrap();
        let token = ipc.register(10, None);
        ipc.forget(&token);
        let path = ipc.path().to_path_buf();
        let result = tokio::task::spawn_blocking(move || {
            let mut stream = connect(&path, &token);
            game_ipc::read_message::<ToGame>(&mut stream)
        })
        .await
        .unwrap();
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
    }

    #[tokio::test]
    async fn second_server_is_refused_and_stale_socket_replaced() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("ipc.sock");
        // A socket file nobody listens on, as after a crash.
        drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
        let ipc = Ipc::start(path.clone(), tmp.path().into()).unwrap();
        let err = Ipc::start(path, tmp.path().into()).err().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::AddrInUse);
        drop(ipc);
    }
}
