//! What the shim knows about the account and the game, from rusty-vapor.
//!
//! [`get`] connects on first use: to the socket in [`game_ipc::ENV_SOCKET`],
//! with the token in [`game_ipc::ENV_TOKEN`]. The [`Session`] that comes back
//! doesn't change, except for the sign-in state, which a reader thread keeps
//! up to date (and reports to the game as callbacks). The same thread takes
//! rusty-vapor's answers about stats to [`crate::stats`], and about auth
//! tickets to [`crate::auth`]; requests go out
//! through [`Session::send`]. Without rusty-vapor
//! (the game was started some other way, or the socket is gone) the shim
//! still works, as an offline client that knows only the app id.

use std::ffi::{CStr, CString};
use std::io;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use game_ipc::{FromGame, Hello, ToGame, from_game, to_game};

use crate::{auth, callbacks, friends, leaderboards, stats};

/// How long to wait for rusty-vapor to answer. Games call `SteamAPI_Init` on
/// their main thread, so not long.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// `k_EResultNoConnection`, for `SteamServersDisconnected_t`.
const NO_CONNECTION: i32 = 3;

pub struct Session {
    pub appid: u32,
    pub persona_name: CString,
    pub language: CString,
    pub country: CString,
    /// Sorted. Empty when not known.
    pub owned: Vec<u32>,
    /// The game's DLC that the account owns.
    pub dlc: Vec<(u32, CString)>,
    pub installed: Vec<Installed>,
    /// rusty-vapor's userdata folder.
    pub userdata: Option<PathBuf>,
    /// Steam's ownership ticket for the game; empty if there is none.
    pub ownership_ticket: Vec<u8>,
    /// When the shim was loaded.
    pub started: Instant,
    logged_on: AtomicBool,
    steamid: AtomicU64,
    /// Where requests to rusty-vapor go; `None` offline.
    writer: Mutex<Option<UnixStream>>,
}

pub struct Installed {
    pub appid: u32,
    pub dir: CString,
    pub buildid: u32,
}

static SESSION: OnceLock<Session> = OnceLock::new();
static INIT: Mutex<()> = Mutex::new(());

/// The session, connecting to rusty-vapor on first use.
pub fn get() -> &'static Session {
    if let Some(session) = SESSION.get() {
        return session;
    }
    let _init = INIT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(session) = SESSION.get() {
        return session;
    }
    let (session, stream) = match from_env() {
        Ok((session, stream)) => (session, Some(stream)),
        Err(err) => {
            log!("not connected to rusty-vapor ({err}); running offline");
            (Session::offline(), None)
        }
    };
    start(session, stream)
}

/// Sets the session up from a connection made by the caller (for tests).
#[cfg(test)]
pub fn connect_to(path: &Path, token: &str) -> io::Result<&'static Session> {
    let _init = INIT.lock().unwrap_or_else(|e| e.into_inner());
    let (session, stream) = connect(path, token)?;
    Ok(start(session, Some(stream)))
}

fn start(mut session: Session, stream: Option<UnixStream>) -> &'static Session {
    let writer = stream.as_ref().map(UnixStream::try_clone);
    match writer {
        Some(Ok(writer)) => session.writer = Mutex::new(Some(writer)),
        Some(Err(err)) => log!("can't send requests to rusty-vapor: {err}"),
        None => {}
    }
    let session = SESSION.get_or_init(|| session);
    if session.logged_on() {
        // As Steam does for a game that starts: its stats come without asking.
        stats::request();
    }
    if let Some(stream) = stream {
        let spawned = std::thread::Builder::new()
            .name("rusty-vapor-ipc".into())
            .spawn(move || read_updates(session, stream));
        if let Err(err) = spawned {
            log!("can't follow sign-in changes: {err}");
        }
    }
    session
}

fn from_env() -> io::Result<(Session, UnixStream)> {
    let (Some(path), Some(token)) = (
        std::env::var_os(game_ipc::ENV_SOCKET),
        std::env::var(game_ipc::ENV_TOKEN).ok(),
    ) else {
        return Err(io::Error::other(format!("{} is not set", game_ipc::ENV_SOCKET)));
    };
    connect(Path::new(&path), &token)
}

fn connect(path: &Path, token: &str) -> io::Result<(Session, UnixStream)> {
    let mut stream = UnixStream::connect(path)?;
    stream.set_read_timeout(Some(CONNECT_TIMEOUT))?;
    stream.set_write_timeout(Some(CONNECT_TIMEOUT))?;
    let hello = Hello {
        token: token.to_owned(),
        pid: std::process::id(),
    };
    let hello = FromGame {
        msg: Some(from_game::Msg::Hello(hello)),
    };
    game_ipc::write_message(&mut stream, &hello)?;
    let reply: ToGame = game_ipc::read_message(&mut stream)?;
    let Some(to_game::Msg::Session(session)) = reply.msg else {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "expected a session"));
    };
    stream.set_read_timeout(None)?;
    let session = Session::from(session);
    log!(
        "connected to rusty-vapor for app {} ({})",
        session.appid,
        if session.logged_on() { "online" } else { "offline" }
    );
    Ok((session, stream))
}

/// Follows sign-ins and sign-outs until rusty-vapor goes away.
fn read_updates(session: &Session, mut stream: UnixStream) {
    loop {
        match game_ipc::read_message::<ToGame>(&mut stream) {
            Ok(ToGame {
                msg: Some(to_game::Msg::Logon(logon)),
            }) => {
                if logon.steamid != 0 {
                    session.steamid.store(logon.steamid, Ordering::Relaxed);
                }
                session.set_logged_on(logon.logged_on);
                if logon.logged_on && !stats::loaded() {
                    stats::request();
                }
            }
            Ok(ToGame {
                msg: Some(to_game::Msg::Stats(got)),
            }) => stats::received(session, got),
            Ok(ToGame {
                msg: Some(to_game::Msg::StatsStored(stored)),
            }) => stats::stored(session, stored),
            Ok(ToGame {
                msg: Some(to_game::Msg::AuthTicket(ticket)),
            }) => auth::received(ticket),
            Ok(ToGame {
                msg: Some(to_game::Msg::AuthTicketConfirmed(confirmed)),
            }) => auth::confirmed(confirmed),
            Ok(ToGame {
                msg: Some(to_game::Msg::AuthSessionValidated(validated)),
            }) => auth::validated(validated),
            Ok(ToGame {
                msg: Some(to_game::Msg::LeaderboardFound(found)),
            }) => leaderboards::found(found),
            Ok(ToGame {
                msg: Some(to_game::Msg::ScoreUploaded(uploaded)),
            }) => leaderboards::uploaded(uploaded),
            Ok(ToGame {
                msg: Some(to_game::Msg::LeaderboardEntries(entries)),
            }) => leaderboards::downloaded(entries),
            Ok(ToGame {
                msg: Some(to_game::Msg::Personas(personas)),
            }) => friends::learned(personas.personas),
            Ok(_) => {}
            Err(err) => {
                if err.kind() != io::ErrorKind::UnexpectedEof {
                    log!("lost rusty-vapor: {err}");
                }
                session.set_logged_on(false);
                leaderboards::lost();
                return;
            }
        }
    }
}

impl Session {
    fn offline() -> Session {
        let appid = std::env::var("SteamAppId")
            .ok()
            .and_then(|id| id.trim().parse().ok())
            .unwrap_or(0);
        Session {
            appid,
            persona_name: CString::default(),
            language: c"english".to_owned(),
            country: CString::default(),
            owned: Vec::new(),
            dlc: Vec::new(),
            installed: Vec::new(),
            userdata: None,
            ownership_ticket: Vec::new(),
            started: Instant::now(),
            logged_on: AtomicBool::new(false),
            steamid: AtomicU64::new(0),
            writer: Mutex::new(None),
        }
    }

    /// Sends `msg` to rusty-vapor. `false` if not connected, or the write failed.
    pub fn send(&self, msg: from_game::Msg) -> bool {
        let mut writer = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let Some(stream) = writer.as_mut() else {
            return false;
        };
        let msg = FromGame { msg: Some(msg) };
        match game_ipc::write_message(stream, &msg) {
            Ok(()) => true,
            Err(err) => {
                log!("lost rusty-vapor: {err}");
                *writer = None;
                false
            }
        }
    }

    pub fn logged_on(&self) -> bool {
        self.logged_on.load(Ordering::Relaxed)
    }

    /// 0 if not known.
    pub fn steamid(&self) -> u64 {
        self.steamid.load(Ordering::Relaxed)
    }

    /// Records the sign-in state, and tells the game if it changed.
    fn set_logged_on(&self, logged_on: bool) {
        if self.logged_on.swap(logged_on, Ordering::Relaxed) == logged_on {
            return;
        }
        if logged_on {
            callbacks::post(callbacks::STEAM_SERVERS_CONNECTED, &[0]);
        } else {
            callbacks::post(callbacks::STEAM_SERVERS_DISCONNECTED, &NO_CONNECTION.to_le_bytes());
        }
    }

    /// Whether the account owns `appid`. The game itself counts as owned when
    /// the list isn't known: it was started, after all.
    pub fn owns(&self, appid: u32) -> bool {
        self.owned.binary_search(&appid).is_ok() || (self.owned.is_empty() && appid == self.appid)
    }

    pub fn installed(&self, appid: u32) -> Option<&Installed> {
        self.installed.iter().find(|app| app.appid == appid)
    }

    /// Where the game keeps its files for this account:
    /// `<userdata>/<account id>/<appid>/local`.
    pub fn user_data_folder(&self) -> Option<PathBuf> {
        Some(self.app_folder()?.join("local"))
    }

    /// Where `ISteamRemoteStorage` keeps the game's files for this account,
    /// as the official client does: `<userdata>/<account id>/<appid>/remote`.
    /// `None` without a userdata folder or a known account: files kept under
    /// account 0 would never reach the account's cloud.
    pub fn remote_folder(&self) -> Option<PathBuf> {
        if self.steamid() == 0 {
            return None;
        }
        Some(self.app_folder()?.join("remote"))
    }

    /// `<userdata>/<account id>/<appid>`. `None` without a userdata folder.
    pub fn app_folder(&self) -> Option<PathBuf> {
        let account_id = self.steamid() as u32;
        Some(
            self.userdata
                .as_ref()?
                .join(account_id.to_string())
                .join(self.appid.to_string()),
        )
    }
}

impl From<game_ipc::Session> for Session {
    fn from(s: game_ipc::Session) -> Session {
        let mut owned = s.owned_apps;
        owned.sort_unstable();
        Session {
            appid: s.appid,
            persona_name: cstring(s.persona_name),
            language: cstring(s.language),
            country: cstring(s.country),
            owned,
            dlc: s.dlc.into_iter().map(|d| (d.appid, cstring(d.name))).collect(),
            installed: s
                .installed
                .into_iter()
                .map(|app| Installed {
                    appid: app.appid,
                    dir: cstring(app.dir),
                    buildid: app.buildid,
                })
                .collect(),
            userdata: (!s.userdata.is_empty()).then(|| PathBuf::from(s.userdata)),
            ownership_ticket: s.ownership_ticket,
            started: Instant::now(),
            logged_on: AtomicBool::new(s.logged_on),
            steamid: AtomicU64::new(s.steamid),
            writer: Mutex::new(None),
        }
    }
}

/// `s` as a C string, without any NUL bytes it contains.
fn cstring(mut s: String) -> CString {
    s.retain(|c| c != '\0');
    CString::new(s).unwrap_or_default()
}

/// Copies `s` into a C buffer of `cap` bytes, cut short if needed, always
/// ending it with a NUL. Returns the bytes copied, without the NUL; `None` if
/// there is no room even for the NUL.
///
/// # Safety
/// `buf` must be null or valid for writing `cap` bytes.
pub unsafe fn copy_str(s: &CStr, buf: *mut std::ffi::c_char, cap: i64) -> Option<usize> {
    if buf.is_null() || cap <= 0 {
        return None;
    }
    let bytes = s.to_bytes();
    let n = bytes.len().min(cap as usize - 1);
    // SAFETY: the caller promised `cap` bytes; we write `n + 1 <= cap`.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf.cast(), n);
        *buf.add(n) = 0;
    }
    Some(n)
}
