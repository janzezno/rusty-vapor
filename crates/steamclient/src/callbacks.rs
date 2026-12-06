//! Pipes and the callbacks waiting on them.
//!
//! A game opens a pipe (`ISteamClient::CreateSteamPipe`), and its
//! `libsteam_api` then polls it for callbacks in `SteamAPI_RunCallbacks`:
//! `Steam_BGetCallback` hands out the oldest one, which stays valid until
//! `Steam_FreeLastCallback`.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Mutex, MutexGuard};

/// `SteamServersConnected_t`: no fields (one byte in C++).
pub const STEAM_SERVERS_CONNECTED: i32 = 101;
/// `SteamServersDisconnected_t`: an `EResult`.
pub const STEAM_SERVERS_DISCONNECTED: i32 = 103;

/// The only user there is: the account rusty-vapor is signed in to.
pub const USER: i32 = 1;

/// `CallbackMsg_t`. Steamworks packs its structs to 4 bytes on Linux.
#[repr(C, packed(4))]
pub struct CallbackMsg {
    pub user: i32,
    pub id: i32,
    pub param: *mut u8,
    pub size: i32,
}

struct Callback {
    id: i32,
    data: Box<[u8]>,
}

#[derive(Default)]
struct Pipe {
    /// Whether `ConnectToGlobalUser` was called; only then do callbacks come.
    user: bool,
    queue: VecDeque<Callback>,
    /// Handed out, and kept until the game frees it.
    current: Option<Callback>,
}

struct Pipes {
    last: i32,
    pipes: BTreeMap<i32, Pipe>,
}

static PIPES: Mutex<Pipes> = Mutex::new(Pipes {
    last: 0,
    pipes: BTreeMap::new(),
});

fn pipes() -> MutexGuard<'static, Pipes> {
    // A panic can't leave the map half-changed, so a poisoned lock is fine.
    PIPES.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn create_pipe() -> i32 {
    let mut pipes = pipes();
    pipes.last += 1;
    let pipe = pipes.last;
    pipes.pipes.insert(pipe, Pipe::default());
    pipe
}

pub fn release_pipe(pipe: i32) -> bool {
    pipes().pipes.remove(&pipe).is_some()
}

pub fn any_pipes() -> bool {
    !pipes().pipes.is_empty()
}

/// Attaches the user to `pipe`. Returns the user, or 0 for an unknown pipe.
pub fn connect_user(pipe: i32) -> i32 {
    match pipes().pipes.get_mut(&pipe) {
        Some(p) => {
            p.user = true;
            USER
        }
        None => 0,
    }
}

/// Queues a callback on every pipe with a user.
pub fn post(id: i32, data: &[u8]) {
    for pipe in pipes().pipes.values_mut().filter(|p| p.user) {
        pipe.queue.push_back(Callback { id, data: data.into() });
    }
}

/// Queues a callback on one pipe.
pub fn post_to(pipe: i32, id: i32, data: &[u8]) {
    if let Some(pipe) = pipes().pipes.get_mut(&pipe) {
        pipe.queue.push_back(Callback { id, data: data.into() });
    }
}

/// Moves the next callback of `pipe` into `msg`. Its data stays valid until
/// [`free_last`].
///
/// # Safety
/// `msg` must be null or valid for writing a `CallbackMsg`.
pub unsafe fn next(pipe: i32, msg: *mut CallbackMsg) -> bool {
    if msg.is_null() {
        return false;
    }
    let mut pipes = pipes();
    let Some(pipe) = pipes.pipes.get_mut(&pipe) else {
        return false;
    };
    let Some(mut callback) = pipe.queue.pop_front() else {
        return false;
    };
    let out = CallbackMsg {
        user: USER,
        id: callback.id,
        param: callback.data.as_mut_ptr(),
        size: callback.data.len() as i32,
    };
    // The boxed data doesn't move when the box does, so `param` stays valid.
    pipe.current = Some(callback);
    // SAFETY: the caller promised room for a CallbackMsg. It may be unaligned.
    unsafe { msg.write_unaligned(out) };
    true
}

/// Drops the callback last handed out on `pipe`.
pub fn free_last(pipe: i32) -> bool {
    pipes().pipes.get_mut(&pipe).is_some_and(|p| p.current.take().is_some())
}
