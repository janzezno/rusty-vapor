//! `ISteamUserStats` leaderboards, through rusty-vapor.
//!
//! Finding a leaderboard, uploading a score and downloading entries are
//! async calls: the shim sends the request with the call's handle, and
//! completes the call when rusty-vapor brings Steam's answer. Offline, or
//! when rusty-vapor goes away, a call completes at once as failed. A
//! leaderboard's handle is Steam's id for it.
//!
//! Downloaded entries are kept by their own handle until [`MAX_DOWNLOADS`]
//! newer downloads push them out. `AttachLeaderboardUGC` needs the Workshop
//! and stays unimplemented.

use std::collections::{BTreeMap, VecDeque};
use std::ffi::{CString, c_char, c_void};
use std::sync::{Mutex, MutexGuard};

use game_ipc::{
    DownloadEntries, FindLeaderboard, LeaderboardEntries, LeaderboardEntry, LeaderboardFound, RESULT_OK, ScoreUploaded,
    UploadScore, from_game,
};

use crate::callbacks;
use crate::session;
use crate::stats::{arg, put};

/// `LeaderboardFindResult_t`: the leaderboard, whether it was found.
pub const LEADERBOARD_FIND_RESULT: i32 = 1104;
/// `LeaderboardScoresDownloaded_t`: the leaderboard, the entries' handle, their count.
pub const LEADERBOARD_SCORES_DOWNLOADED: i32 = 1105;
/// `LeaderboardScoreUploaded_t`: success, the leaderboard, the score, whether
/// it changed, the new and previous rank.
pub const LEADERBOARD_SCORE_UPLOADED: i32 = 1106;

/// Steamworks' `k_cLeaderboardDetailsMax`.
const MAX_DETAILS: usize = 64;
/// The most players one `DownloadLeaderboardEntriesForUsers` may name, as in Steamworks.
const MAX_USERS: usize = 100;
/// Downloads kept for `GetDownloadedLeaderboardEntry`. Games read entries
/// right after the download; a few hundred entries each is a few kB.
const MAX_DOWNLOADS: usize = 32;

struct Board {
    /// Never replaced: games keep the pointer `GetLeaderboardName` gives.
    name: CString,
    entry_count: i32,
    sort_method: i32,
    display_type: i32,
}

/// What a call waiting for rusty-vapor was, so it can be failed.
#[derive(Clone, Copy)]
enum Pending {
    Find,
    Upload { leaderboard: u64, score: i32 },
    Download { leaderboard: u64 },
}

struct State {
    boards: BTreeMap<u64, Board>,
    /// Oldest first.
    downloads: VecDeque<(u64, Vec<LeaderboardEntry>)>,
    /// The last entries handle given out; handles start at 1.
    last_download: u64,
    pending: BTreeMap<u64, Pending>,
}

static STATE: Mutex<State> = Mutex::new(State {
    boards: BTreeMap::new(),
    downloads: VecDeque::new(),
    last_download: 0,
    pending: BTreeMap::new(),
});

fn state() -> MutexGuard<'static, State> {
    // Every change is a single insert or remove, so a poisoned lock is fine.
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Starts an async call that `request` makes the message for. Fails it at
/// once if rusty-vapor can't be asked. Returns the call.
fn start(pending: Pending, request: impl FnOnce(u64) -> from_game::Msg) -> u64 {
    let call = callbacks::new_call();
    let session = session::get();
    if session.logged_on() {
        // Before sending: the answer may come before `send` returns.
        state().pending.insert(call, pending);
        let sent = session.send(request(call));
        // Signed out meanwhile: [`lost`] may have run before the insert.
        let gone = !sent || !session.logged_on();
        if !gone || state().pending.remove(&call).is_none() {
            return call;
        }
    }
    fail(call, pending);
    call
}

/// Completes `call` as failed.
fn fail(call: u64, pending: Pending) {
    match pending {
        Pending::Find => callbacks::complete(call, LEADERBOARD_FIND_RESULT, &find_result(0, false)),
        Pending::Upload { leaderboard, score } => {
            let failed = ScoreUploaded::default();
            callbacks::complete(
                call,
                LEADERBOARD_SCORE_UPLOADED,
                &score_uploaded(leaderboard, score, &failed),
            );
        }
        Pending::Download { leaderboard } => {
            callbacks::complete(
                call,
                LEADERBOARD_SCORES_DOWNLOADED,
                &scores_downloaded(leaderboard, 0, 0),
            );
        }
    }
}

/// Fails every call still waiting, as rusty-vapor is gone.
pub fn lost() {
    let pending = std::mem::take(&mut state().pending);
    for (call, pending) in pending {
        fail(call, pending);
    }
}

/// rusty-vapor's answer to a find.
pub fn found(got: LeaderboardFound) {
    if state().pending.remove(&got.call).is_none() {
        return;
    }
    let ok = got.eresult == RESULT_OK && got.id != 0;
    if !ok {
        log!("no leaderboard from Steam (EResult {})", got.eresult);
        callbacks::complete(got.call, LEADERBOARD_FIND_RESULT, &find_result(0, false));
        return;
    }
    let handle = handle(got.id);
    {
        let mut state = state();
        let board = state.boards.entry(handle).or_insert_with(|| Board {
            name: cstring(got.name),
            entry_count: 0,
            sort_method: 0,
            display_type: 0,
        });
        board.entry_count = got.entry_count;
        board.sort_method = got.sort_method;
        board.display_type = got.display_type;
    }
    callbacks::complete(got.call, LEADERBOARD_FIND_RESULT, &find_result(handle, true));
}

/// rusty-vapor's answer to an upload.
pub fn uploaded(got: ScoreUploaded) {
    let Some(Pending::Upload { leaderboard, score }) = state().pending.remove(&got.call) else {
        return;
    };
    if got.eresult == RESULT_OK {
        if let Some(board) = state().boards.get_mut(&leaderboard) {
            board.entry_count = got.entry_count;
        }
    } else {
        log!("Steam did not keep the leaderboard score (EResult {})", got.eresult);
    }
    callbacks::complete(
        got.call,
        LEADERBOARD_SCORE_UPLOADED,
        &score_uploaded(leaderboard, score, &got),
    );
}

/// rusty-vapor's answer to a download.
pub fn downloaded(got: LeaderboardEntries) {
    let Some(Pending::Download { leaderboard }) = state().pending.remove(&got.call) else {
        return;
    };
    if got.eresult != RESULT_OK {
        log!("no leaderboard entries from Steam (EResult {})", got.eresult);
        callbacks::complete(
            got.call,
            LEADERBOARD_SCORES_DOWNLOADED,
            &scores_downloaded(leaderboard, 0, 0),
        );
        return;
    }
    let count = got.entries.len() as i32;
    let entries = {
        let mut state = state();
        if let Some(board) = state.boards.get_mut(&leaderboard) {
            board.entry_count = got.entry_count;
        }
        state.last_download += 1;
        let entries = state.last_download;
        if state.downloads.len() >= MAX_DOWNLOADS {
            state.downloads.pop_front();
        }
        state.downloads.push_back((entries, got.entries));
        entries
    };
    callbacks::complete(
        got.call,
        LEADERBOARD_SCORES_DOWNLOADED,
        &scores_downloaded(leaderboard, entries, count),
    );
}

/// A leaderboard's handle from Steam's id for it.
fn handle(id: i32) -> u64 {
    u64::from(id as u32)
}

/// Steam's id for a leaderboard from its handle; `None` for one we can't
/// have given out.
fn id(handle: u64) -> Option<i32> {
    u32::try_from(handle).ok().filter(|&h| h != 0).map(|h| h as i32)
}

/// `uint64 leaderboard; uint8 found`, padded to 4.
fn find_result(leaderboard: u64, found: bool) -> [u8; 12] {
    let mut out = [0; 12];
    out[0..8].copy_from_slice(&leaderboard.to_le_bytes());
    out[8] = found.into();
    out
}

/// `uint64 leaderboard; uint64 entries; int count`.
fn scores_downloaded(leaderboard: u64, entries: u64, count: i32) -> [u8; 20] {
    let mut out = [0; 20];
    out[0..8].copy_from_slice(&leaderboard.to_le_bytes());
    out[8..16].copy_from_slice(&entries.to_le_bytes());
    out[16..20].copy_from_slice(&count.to_le_bytes());
    out
}

/// `uint8 success; uint64 leaderboard; int32 score; uint8 changed; int
/// rank_new, rank_previous`: with 4-byte packing, the leaderboard starts at
/// 4 and the ranks at 20.
fn score_uploaded(leaderboard: u64, score: i32, got: &ScoreUploaded) -> [u8; 28] {
    let mut out = [0; 28];
    out[0] = (got.eresult == RESULT_OK).into();
    out[4..12].copy_from_slice(&leaderboard.to_le_bytes());
    out[12..16].copy_from_slice(&score.to_le_bytes());
    out[16] = got.score_changed.into();
    out[20..24].copy_from_slice(&got.rank_new.to_le_bytes());
    out[24..28].copy_from_slice(&got.rank_previous.to_le_bytes());
    out
}

/// `LeaderboardEntry_t`: `CSteamID user; int32 rank, score, details; uint64 ugc`.
fn entry(e: &LeaderboardEntry) -> [u8; 28] {
    let mut out = [0; 28];
    out[0..8].copy_from_slice(&e.steamid.to_le_bytes());
    out[8..12].copy_from_slice(&e.rank.to_le_bytes());
    out[12..16].copy_from_slice(&e.score.to_le_bytes());
    out[16..20].copy_from_slice(&(e.details.len() as i32).to_le_bytes());
    out[20..28].copy_from_slice(&e.ugc.to_le_bytes());
    out
}

fn cstring(mut s: String) -> CString {
    s.retain(|c| c != '\0');
    CString::new(s).unwrap_or_default()
}

/// Asks for a leaderboard, creating it if `create`.
///
/// # Safety
/// `name` must be null or a C string.
unsafe fn find(name: *const c_char, create: bool, sort_method: i32, display_type: i32) -> u64 {
    // SAFETY: passed on from the caller.
    let Some(name) = (unsafe { arg(name) }) else {
        return 0;
    };
    let name = name.to_owned();
    start(Pending::Find, |call| {
        from_game::Msg::FindLeaderboard(FindLeaderboard {
            call,
            name,
            create,
            sort_method,
            display_type,
        })
    })
}

/// `SteamAPICall_t FindOrCreateLeaderboard(const char *name,
/// ELeaderboardSortMethod, ELeaderboardDisplayType)`.
pub unsafe extern "C" fn find_or_create_leaderboard(
    _: *mut c_void,
    name: *const c_char,
    sort_method: i32,
    display_type: i32,
) -> u64 {
    // SAFETY: the game gives a C string.
    unsafe { find(name, true, sort_method, display_type) }
}

/// `SteamAPICall_t FindLeaderboard(const char *name)`.
pub unsafe extern "C" fn find_leaderboard(_: *mut c_void, name: *const c_char) -> u64 {
    // SAFETY: the game gives a C string.
    unsafe { find(name, false, 0, 0) }
}

/// Reads `f` of a leaderboard found earlier, or `default`.
fn board<R>(leaderboard: u64, default: R, f: impl FnOnce(&Board) -> R) -> R {
    state().boards.get(&leaderboard).map_or(default, f)
}

pub extern "C" fn get_leaderboard_name(_: *mut c_void, leaderboard: u64) -> *const c_char {
    // The name lives as long as the shim: boards are never removed.
    board(leaderboard, c"".as_ptr(), |b| b.name.as_ptr())
}

pub extern "C" fn get_leaderboard_entry_count(_: *mut c_void, leaderboard: u64) -> i32 {
    board(leaderboard, 0, |b| b.entry_count)
}

pub extern "C" fn get_leaderboard_sort_method(_: *mut c_void, leaderboard: u64) -> i32 {
    board(leaderboard, 0, |b| b.sort_method)
}

pub extern "C" fn get_leaderboard_display_type(_: *mut c_void, leaderboard: u64) -> i32 {
    board(leaderboard, 0, |b| b.display_type)
}

/// Asks for entries of `leaderboard`. Call handle 0 for a handle we can't
/// have given out.
fn download(leaderboard: u64, request: i32, start_at: i32, end: i32, steamids: Vec<u64>) -> u64 {
    let Some(id) = id(leaderboard) else {
        return 0;
    };
    start(Pending::Download { leaderboard }, |call| {
        from_game::Msg::DownloadEntries(DownloadEntries {
            call,
            leaderboard: id,
            request,
            start: start_at,
            end,
            steamids,
        })
    })
}

/// `SteamAPICall_t DownloadLeaderboardEntries(SteamLeaderboard_t,
/// ELeaderboardDataRequest, int start, int end)`.
pub extern "C" fn download_leaderboard_entries(
    _: *mut c_void,
    leaderboard: u64,
    request: i32,
    start: i32,
    end: i32,
) -> u64 {
    download(leaderboard, request, start, end, Vec::new())
}

/// `SteamAPICall_t DownloadLeaderboardEntriesForUsers(SteamLeaderboard_t,
/// CSteamID *users, int count)`: call handle 0 for more than 100 players.
pub unsafe extern "C" fn download_leaderboard_entries_for_users(
    _: *mut c_void,
    leaderboard: u64,
    users: *const u64,
    count: i32,
) -> u64 {
    let Ok(count) = usize::try_from(count) else {
        return 0;
    };
    if count > MAX_USERS || (users.is_null() && count > 0) {
        return 0;
    }
    let steamids = match count {
        0 => Vec::new(),
        // SAFETY: the game gives `count` SteamIDs, each a `u64`. They may be unaligned.
        _ => (0..count).map(|i| unsafe { users.add(i).read_unaligned() }).collect(),
    };
    /// `k_ELeaderboardDataRequestUsers`.
    const USERS: i32 = 3;
    download(leaderboard, USERS, 0, 0, steamids)
}

/// `bool GetDownloadedLeaderboardEntry(SteamLeaderboardEntries_t, int index,
/// LeaderboardEntry_t *entry, int32 *details, int max_details)`: `false` for
/// an unknown or evicted handle, or an index out of range.
pub unsafe extern "C" fn get_downloaded_leaderboard_entry(
    _: *mut c_void,
    entries: u64,
    index: i32,
    out: *mut [u8; 28],
    details: *mut i32,
    max_details: i32,
) -> bool {
    let state = state();
    let Some(e) = state
        .downloads
        .iter()
        .find(|(handle, _)| *handle == entries)
        .and_then(|(_, list)| list.get(usize::try_from(index).ok()?))
    else {
        return false;
    };
    // SAFETY: the game gives a writable `LeaderboardEntry_t`, or null.
    unsafe { put(out, entry(e)) };
    if !details.is_null() {
        let n = e.details.len().min(usize::try_from(max_details).unwrap_or(0));
        for (i, d) in e.details.iter().take(n).enumerate() {
            // SAFETY: the game gives room for `max_details` numbers, and `n` is no more.
            unsafe { details.add(i).write_unaligned(*d) };
        }
    }
    true
}

/// `SteamAPICall_t UploadLeaderboardScore(SteamLeaderboard_t,
/// ELeaderboardUploadScoreMethod, int32 score, const int32 *details, int count)`:
/// call handle 0 for more than 64 details.
pub unsafe extern "C" fn upload_leaderboard_score(
    _: *mut c_void,
    leaderboard: u64,
    method: i32,
    score: i32,
    details: *const i32,
    count: i32,
) -> u64 {
    let Some(id) = id(leaderboard) else {
        return 0;
    };
    let Ok(count) = usize::try_from(count) else {
        return 0;
    };
    if count > MAX_DETAILS || (details.is_null() && count > 0) {
        return 0;
    }
    let details = match count {
        0 => Vec::new(),
        // SAFETY: the game gives `count` numbers. They may be unaligned.
        _ => (0..count).map(|i| unsafe { details.add(i).read_unaligned() }).collect(),
    };
    start(Pending::Upload { leaderboard, score }, |call| {
        from_game::Msg::UploadScore(UploadScore {
            call,
            leaderboard: id,
            method,
            score,
            details,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_are_steams_ids() {
        assert_eq!(handle(42), 42);
        assert_eq!(id(42), Some(42));
        assert_eq!(id(0), None);
        assert_eq!(id(1 << 40), None);
    }

    #[test]
    fn results_are_laid_out_as_steamworks_packs_them() {
        assert_eq!(find_result(7, true), [7, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0]);
        let downloaded = scores_downloaded(7, 3, 10);
        assert_eq!(downloaded[8], 3);
        assert_eq!(downloaded[16], 10);
        let got = ScoreUploaded {
            eresult: RESULT_OK,
            score_changed: true,
            rank_previous: 9,
            rank_new: 4,
            ..ScoreUploaded::default()
        };
        let uploaded = score_uploaded(7, 500, &got);
        assert_eq!((uploaded[0], uploaded[4], uploaded[16]), (1, 7, 1));
        assert_eq!(i32::from_le_bytes(uploaded[12..16].try_into().unwrap()), 500);
        assert_eq!(i32::from_le_bytes(uploaded[20..24].try_into().unwrap()), 4);
        assert_eq!(i32::from_le_bytes(uploaded[24..28].try_into().unwrap()), 9);
        let e = entry(&LeaderboardEntry {
            steamid: 76561197960287930,
            rank: 1,
            score: -5,
            details: vec![1, 2],
            ugc: u64::MAX,
        });
        assert_eq!(u64::from_le_bytes(e[0..8].try_into().unwrap()), 76561197960287930);
        assert_eq!(i32::from_le_bytes(e[12..16].try_into().unwrap()), -5);
        assert_eq!(i32::from_le_bytes(e[16..20].try_into().unwrap()), 2);
        assert_eq!(&e[20..28], &[0xff; 8]);
    }
}
