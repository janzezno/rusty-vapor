//! Pipes and the callbacks waiting on them.
//!
//! A game opens a pipe (`ISteamClient::CreateSteamPipe`), and its
//! `libsteam_api` then polls it for callbacks in `SteamAPI_RunCallbacks`:
//! `Steam_BGetCallback` hands out the oldest one, which stays valid until
//! `Steam_FreeLastCallback`.
//!
//! An async call (one that returns a `SteamAPICall_t`) ends with a
//! `SteamAPICallCompleted_t` callback naming the call. The game then fetches
//! the call's own result with `Steam_GetAPICallResult` (or
//! `ISteamUtils::GetAPICallResult`), which hands it out once.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Mutex, MutexGuard};

/// `SteamServersConnected_t`: no fields (one byte in C++).
pub const STEAM_SERVERS_CONNECTED: i32 = 101;
/// `SteamServersDisconnected_t`: an `EResult`.
pub const STEAM_SERVERS_DISCONNECTED: i32 = 103;

/// `SteamAPICallCompleted_t`: the call (`u64`), its result's callback id
/// (`i32`) and the result's size (`u32`).
pub const API_CALL_COMPLETED: i32 = 703;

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

/// Results of finished async calls, waiting for the game to fetch them.
struct Calls {
    /// The last handle given out. 0 is `k_uAPICallInvalid`, so handles start at 1.
    last: u64,
    /// Keyed by call, so the oldest result comes first. At most
    /// [`MAX_RESULTS`] are kept.
    done: BTreeMap<u64, Callback>,
}

/// The most results kept for the game to fetch. A game may never fetch a
/// result it doesn't care about, such as that of a `FileWriteAsync`, so the
/// oldest go once there are this many. Results are a few hundred bytes.
const MAX_RESULTS: usize = 1024;

static CALLS: Mutex<Calls> = Mutex::new(Calls {
    last: 0,
    done: BTreeMap::new(),
});

fn calls() -> MutexGuard<'static, Calls> {
    // As with the pipes, a panic can't leave the map half-changed.
    CALLS.lock().unwrap_or_else(|e| e.into_inner())
}

/// A handle for a new async call, never 0.
pub fn new_call() -> u64 {
    let mut calls = calls();
    calls.last += 1;
    calls.last
}

/// Finishes `call` with result `data` of callback `id`, and tells every pipe
/// with a user that it is done.
pub fn complete(call: u64, id: i32, data: &[u8]) {
    let mut calls = calls();
    if calls.done.len() >= MAX_RESULTS {
        calls.done.pop_first();
    }
    calls.done.insert(call, Callback { id, data: data.into() });
    // `post` takes the pipes' lock; don't hold this one across it.
    drop(calls);
    let mut done = [0u8; 16];
    done[0..8].copy_from_slice(&call.to_le_bytes());
    done[8..12].copy_from_slice(&id.to_le_bytes());
    done[12..16].copy_from_slice(&(data.len() as u32).to_le_bytes());
    post(API_CALL_COMPLETED, &done);
}

/// Whether `call` is a handle we gave out.
pub fn is_known(call: u64) -> bool {
    call != 0 && call <= calls().last
}

/// Whether `call` has a result waiting.
pub fn is_complete(call: u64) -> bool {
    calls().done.contains_key(&call)
}

/// Copies the result of `call` into `out` and forgets it. Fails, leaving the
/// result in place, if there is none yet, it isn't of callback `expected`, or
/// `size` is too small. `failed` says whether the call itself failed: false
/// whenever there is a result, true for a handle we don't know.
///
/// # Safety
/// `out` must be null or writable for `size` bytes, `failed` null or writable.
pub unsafe fn take_result(call: u64, out: *mut u8, size: i32, expected: i32, failed: *mut bool) -> bool {
    let mut calls = calls();
    let known = call != 0 && call <= calls.last;
    let taken = match calls.done.get(&call) {
        Some(result) if result.id == expected && !out.is_null() && size >= 0 && result.data.len() <= size as usize => {
            // SAFETY: the caller promised `size` writable bytes, checked to be enough.
            unsafe { std::ptr::copy_nonoverlapping(result.data.as_ptr(), out, result.data.len()) };
            true
        }
        _ => false,
    };
    if taken {
        calls.done.remove(&call);
    }
    if !failed.is_null() {
        // SAFETY: the caller promised a writable bool.
        unsafe { *failed = !known };
    }
    taken
}
