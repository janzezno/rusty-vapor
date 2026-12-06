//! The socket that games' `steamclient` shim talks to.
//!
//! [`Ipc::start`] listens on a Unix socket in rusty-vapor's data folder
//! (only the user can open it). Each game start gets a token from
//! [`Ipc::register`], passed to the game in its environment, along with the
//! game's ownership ticket if there is one. A shim that
//! connects with a known token gets a [`Session`] for that game, built from
//! the [`Account`] the client keeps up to date, and then a [`Logon`] message
//! whenever the sign-in state changes. See the `game-ipc` crate for the
//! messages.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use game_ipc::{Dlc, FromGame, InstalledApp, Logon, Session, ToGame, from_game, to_game};
use prost::Message;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, watch};

use crate::games::Account;
use crate::library::AppKind;

/// A shim gets this long to say who it is.
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
/// The only language rusty-vapor installs games in so far.
const LANGUAGE: &str = "english";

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
    let (session, mut sent) = {
        let account = account.borrow_and_update();
        (
            session(&account, &grant, &inner.userdata),
            (account.logged_on, account.steamid),
        )
    };
    write(&mut writer, &to_game::Msg::Session(session)).await?;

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
                // Nothing else is asked of us yet.
                Some(Ok(msg)) => tracing::debug!(appid, ?msg, "ignoring message from game"),
                Some(Err(err)) if err.kind() == io::ErrorKind::UnexpectedEof => {
                    tracing::info!(appid, pid = hello.pid, "game disconnected");
                    return Ok(());
                }
                Some(Err(err)) => return Err(err),
                None => return Ok(()),
            },
        }
    }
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
