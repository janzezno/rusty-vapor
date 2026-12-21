//! `ISteamUserStats`: the player's stats and achievements in the game.
//!
//! When the game starts signed in, the shim asks rusty-vapor for them (as
//! Steam does), and `UserStatsReceived_t` tells the game they are there.
//! Reads and changes are then local. `StoreStats` sends what changed through
//! rusty-vapor to Steam; `UserStatsStored_t` and, for each achievement
//! unlocked, `UserAchievementStored_t` follow when Steam has them.
//! Leaderboards are in [`crate::leaderboards`]. Global stats and other
//! players' stats are not done: their methods return 0 or `false`.

use std::collections::{BTreeSet, VecDeque};
use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use game_ipc::{RESULT_OK, RequestStats, StatKind, StatValue, Stats, StatsStored, StoreStats, from_game};

use crate::callbacks;
use crate::interfaces::{Code, Slot, Version};
use crate::leaderboards;
use crate::session::{self, Session};

/// `UserStatsReceived_t`: game id, `EResult`, the player's SteamID.
pub const USER_STATS_RECEIVED: i32 = 1101;
/// `UserStatsStored_t`: game id, `EResult`.
pub const USER_STATS_STORED: i32 = 1102;
/// `UserAchievementStored_t`: game id, group flag, name, progress.
pub const USER_ACHIEVEMENT_STORED: i32 = 1103;

/// The longest achievement name `UserAchievementStored_t` holds, with its NUL.
const NAME_SIZE: usize = 128;

struct Stat {
    id: u32,
    name: String,
    kind: StatKind,
    value: u32,
    default: u32,
    increment_only: bool,
}

struct Achievement {
    name: CString,
    block: u32,
    bit: u32,
    display_name: CString,
    description: CString,
    hidden: bool,
    /// 0 while locked.
    unlock_time: u32,
}

#[derive(Default)]
struct State {
    /// Stats came from Steam at least once.
    loaded: bool,
    /// A request is out.
    requested: bool,
    stats: Vec<Stat>,
    /// Never replaced once loaded: games keep the strings we hand out.
    achievements: Vec<Achievement>,
    /// Ids of stats and achievement blocks changed since the last store.
    changed: BTreeSet<u32>,
    /// Achievements unlocked since the last store, by index.
    unlocked: Vec<usize>,
    /// Those of each store under way, oldest first.
    storing: VecDeque<Vec<usize>>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn state() -> MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Runs `f` on the state.
fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    f(state().get_or_insert_with(State::default))
}

impl State {
    fn stat(&mut self, name: &str) -> Option<&mut Stat> {
        self.stats.iter_mut().find(|s| s.name == name)
    }

    fn achievement(&self, name: &str) -> Option<usize> {
        self.achievements
            .iter()
            .position(|a| a.name.as_bytes() == name.as_bytes())
    }

    /// The value of an achievement block: its unlocked bits.
    fn block(&self, id: u32) -> u32 {
        self.achievements
            .iter()
            .filter(|a| a.block == id && a.unlock_time != 0)
            .fold(0, |bits, a| bits | (1 << a.bit))
    }

    fn set_value(&mut self, id: u32, value: u32) {
        if let Some(stat) = self.stats.iter_mut().find(|s| s.id == id) {
            stat.value = value;
        }
        for a in self.achievements.iter_mut().filter(|a| a.block == id) {
            let set = value & (1 << a.bit) != 0;
            if set != (a.unlock_time != 0) {
                a.unlock_time = if set { now() } else { 0 };
            }
        }
    }

    /// Takes stats from Steam: all of them the first time, then the ones
    /// the game hasn't changed since its last store.
    fn load(&mut self, got: Stats) {
        let s = self;
        if !s.loaded {
            s.loaded = true;
            s.stats = got
                .stats
                .into_iter()
                .map(|stat| Stat {
                    id: stat.id,
                    kind: StatKind::try_from(stat.kind).unwrap_or(StatKind::Int),
                    name: stat.name,
                    value: stat.value,
                    default: stat.default,
                    increment_only: stat.increment_only,
                })
                .collect();
            s.achievements = got
                .achievements
                .into_iter()
                .map(|a| Achievement {
                    name: cstring(a.name),
                    block: a.block,
                    bit: a.bit,
                    display_name: cstring(a.display_name),
                    description: cstring(a.description),
                    hidden: a.hidden,
                    unlock_time: a.unlock_time,
                })
                .collect();
            return;
        }
        // Again: newer values, except where the game changed them since.
        for stat in &got.stats {
            if !s.changed.contains(&stat.id) {
                s.set_value(stat.id, stat.value);
            }
        }
        for a in &got.achievements {
            if let Some(i) = s.achievement(&a.name).filter(|_| !s.changed.contains(&a.block)) {
                s.achievements[i].unlock_time = a.unlock_time;
            }
        }
    }
}

pub fn loaded() -> bool {
    with(|s| s.loaded)
}

/// Asks rusty-vapor for the stats, unless a request is already out.
/// `false` if it can't be asked.
pub fn request() -> bool {
    if with(|s| std::mem::replace(&mut s.requested, true)) {
        return true;
    }
    let sent = session::get().send(from_game::Msg::RequestStats(RequestStats {}));
    if !sent {
        with(|s| s.requested = false);
    }
    sent
}

/// rusty-vapor's answer to [`request`].
pub fn received(session: &Session, got: Stats) {
    let eresult = got.eresult;
    let ok = eresult == RESULT_OK;
    if !ok {
        log!("no stats from Steam (EResult {eresult})");
    }
    let mut state = state();
    let s = state.get_or_insert_with(State::default);
    s.requested = false;
    if ok {
        s.load(got);
    }
    // Posted under the lock, so that `connect_user` sees either both the
    // stats and this callback on the pipe, or neither.
    callbacks::post(USER_STATS_RECEIVED, &user_stats_received(session, eresult));
}

/// rusty-vapor's answer to a store.
pub fn stored(session: &Session, stored: StatsStored) {
    let unlocked = with(|s| {
        for v in &stored.reverted {
            s.set_value(v.id, v.value);
        }
        let unlocked = s.storing.pop_front().unwrap_or_default();
        let names: Vec<CString> = unlocked
            .into_iter()
            .filter_map(|i| s.achievements.get(i))
            .filter(|a| a.unlock_time != 0)
            .map(|a| a.name.clone())
            .collect();
        names
    });
    if stored.eresult != RESULT_OK {
        log!("Steam did not keep the stats (EResult {})", stored.eresult);
    }
    callbacks::post(USER_STATS_STORED, &user_stats_stored(session, stored.eresult));
    if stored.eresult == RESULT_OK {
        for name in unlocked {
            callbacks::post(USER_ACHIEVEMENT_STORED, &achievement_stored(session, &name, 0, 0));
        }
    }
}

/// Attaches the user to `pipe`, as [`callbacks::connect_user`] does, and if
/// signed in queues `SteamServersConnected_t` on it, then
/// `UserStatsReceived_t` if the stats are already there.
///
/// The stats lock is held throughout, as [`received`] holds it while it
/// posts. Stats that arrive meanwhile are announced on the pipe exactly
/// once, by `received` if the user was attached first and here otherwise.
pub fn connect_user(session: &Session, pipe: i32) -> i32 {
    let mut state = state();
    let loaded = state.get_or_insert_with(State::default).loaded;
    let user = callbacks::connect_user(pipe);
    if user != 0 && session.logged_on() {
        callbacks::post_to(pipe, callbacks::STEAM_SERVERS_CONNECTED, &[0]);
        if loaded {
            callbacks::post_to(pipe, USER_STATS_RECEIVED, &user_stats_received(session, RESULT_OK));
        }
    }
    user
}

fn game_id(session: &Session) -> [u8; 8] {
    u64::from(session.appid).to_le_bytes()
}

/// Steamworks structs are packed to 4 bytes on Linux.
fn user_stats_received(session: &Session, eresult: i32) -> [u8; 20] {
    let mut out = [0; 20];
    out[0..8].copy_from_slice(&game_id(session));
    out[8..12].copy_from_slice(&eresult.to_le_bytes());
    out[12..20].copy_from_slice(&session.steamid().to_le_bytes());
    out
}

fn user_stats_stored(session: &Session, eresult: i32) -> [u8; 12] {
    let mut out = [0; 12];
    out[0..8].copy_from_slice(&game_id(session));
    out[8..12].copy_from_slice(&eresult.to_le_bytes());
    out
}

/// `uint64 game; bool group; char name[128]; uint32 progress, max_progress`:
/// the name starts at 9, and the numbers at 140 after padding.
fn achievement_stored(session: &Session, name: &CStr, progress: u32, max: u32) -> [u8; 148] {
    let mut out = [0; 148];
    out[0..8].copy_from_slice(&game_id(session));
    let name = name.to_bytes();
    let len = name.len().min(NAME_SIZE - 1);
    out[9..9 + len].copy_from_slice(&name[..len]);
    out[140..144].copy_from_slice(&progress.to_le_bytes());
    out[144..148].copy_from_slice(&max.to_le_bytes());
    out
}

fn now() -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(1, |d| d.as_secs() as u32)
}

fn cstring(mut s: String) -> CString {
    s.retain(|c| c != '\0');
    CString::new(s).unwrap_or_default()
}

/// The game's name argument, if it is one.
///
/// # Safety
/// `name` must be null or a C string.
pub(crate) unsafe fn arg<'a>(name: *const c_char) -> Option<&'a str> {
    if name.is_null() {
        return None;
    }
    // SAFETY: the caller promised a C string.
    unsafe { CStr::from_ptr(name) }.to_str().ok()
}

/// Writes `value` to `out` if it isn't null.
///
/// # Safety
/// `out` must be null or writable.
pub(crate) unsafe fn put<T>(out: *mut T, value: T) {
    if !out.is_null() {
        // SAFETY: the caller promised a writable `T`.
        unsafe { out.write_unaligned(value) };
    }
}

pub const CODE: Code = &[
    ("RequestCurrentStats", request_current_stats as Slot),
    ("GetStat", get_stat_int as Slot),
    ("GetStat_2", get_stat_float as Slot),
    ("SetStat", set_stat_int as Slot),
    ("SetStat_2", set_stat_float as Slot),
    ("GetAchievement", get_achievement as Slot),
    ("SetAchievement", set_achievement as Slot),
    ("ClearAchievement", clear_achievement as Slot),
    ("GetAchievementAndUnlockTime", get_achievement_and_unlock_time as Slot),
    ("StoreStats", store_stats as Slot),
    (
        "GetAchievementDisplayAttribute",
        get_achievement_display_attribute as Slot,
    ),
    ("IndicateAchievementProgress", indicate_achievement_progress as Slot),
    ("GetNumAchievements", get_num_achievements as Slot),
    ("GetAchievementName", get_achievement_name as Slot),
    ("GetUserStat", get_user_stat_int as Slot),
    ("GetUserStat_2", get_user_stat_float as Slot),
    ("GetUserAchievement", get_user_achievement as Slot),
    (
        "GetUserAchievementAndUnlockTime",
        get_user_achievement_and_unlock_time as Slot,
    ),
    ("ResetAllStats", reset_all_stats as Slot),
    (
        "FindOrCreateLeaderboard",
        leaderboards::find_or_create_leaderboard as Slot,
    ),
    ("FindLeaderboard", leaderboards::find_leaderboard as Slot),
    ("GetLeaderboardName", leaderboards::get_leaderboard_name as Slot),
    (
        "GetLeaderboardEntryCount",
        leaderboards::get_leaderboard_entry_count as Slot,
    ),
    (
        "GetLeaderboardSortMethod",
        leaderboards::get_leaderboard_sort_method as Slot,
    ),
    (
        "GetLeaderboardDisplayType",
        leaderboards::get_leaderboard_display_type as Slot,
    ),
    (
        "DownloadLeaderboardEntries",
        leaderboards::download_leaderboard_entries as Slot,
    ),
    (
        "DownloadLeaderboardEntriesForUsers",
        leaderboards::download_leaderboard_entries_for_users as Slot,
    ),
    (
        "GetDownloadedLeaderboardEntry",
        leaderboards::get_downloaded_leaderboard_entry as Slot,
    ),
    ("UploadLeaderboardScore", leaderboards::upload_leaderboard_score as Slot),
];

/// `bool RequestCurrentStats()`: `false` if not signed in.
extern "C" fn request_current_stats(_: *mut c_void) -> bool {
    session::get().logged_on() && request()
}

/// Reads a stat of one of `kinds`.
///
/// # Safety
/// `name` must be null or a C string.
unsafe fn get_stat(name: *const c_char, kinds: &[StatKind]) -> Option<u32> {
    // SAFETY: passed on from the caller.
    let name = unsafe { arg(name) }?;
    with(|s| s.stat(name).filter(|st| kinds.contains(&st.kind)).map(|st| st.value))
}

/// Changes a stat of `kind`; an increment-only stat can't go down.
///
/// # Safety
/// `name` must be null or a C string.
unsafe fn set_stat(name: *const c_char, kind: StatKind, value: u32, less: impl Fn(u32, u32) -> bool) -> bool {
    // SAFETY: passed on from the caller.
    let Some(name) = (unsafe { arg(name) }) else {
        return false;
    };
    with(|s| {
        let Some(stat) = s.stat(name).filter(|st| st.kind == kind) else {
            return false;
        };
        if stat.increment_only && less(value, stat.value) {
            return false;
        }
        stat.value = value;
        let id = stat.id;
        s.changed.insert(id);
        true
    })
}

unsafe extern "C" fn get_stat_int(_: *mut c_void, name: *const c_char, out: *mut i32) -> bool {
    // SAFETY: passed on from the game.
    let Some(v) = (unsafe { get_stat(name, &[StatKind::Int]) }) else {
        return false;
    };
    // SAFETY: the game gives a writable int.
    unsafe { put(out, v as i32) };
    true
}

unsafe extern "C" fn get_stat_float(_: *mut c_void, name: *const c_char, out: *mut f32) -> bool {
    // SAFETY: passed on from the game.
    let Some(v) = (unsafe { get_stat(name, &[StatKind::Float, StatKind::AvgRate]) }) else {
        return false;
    };
    // SAFETY: the game gives a writable float.
    unsafe { put(out, f32::from_bits(v)) };
    true
}

unsafe extern "C" fn set_stat_int(_: *mut c_void, name: *const c_char, value: i32) -> bool {
    // SAFETY: passed on from the game.
    unsafe {
        set_stat(name, StatKind::Int, value as u32, |new, old| {
            (new as i32) < (old as i32)
        })
    }
}

unsafe extern "C" fn set_stat_float(_: *mut c_void, name: *const c_char, value: f32) -> bool {
    // SAFETY: passed on from the game.
    unsafe {
        set_stat(name, StatKind::Float, value.to_bits(), |new, old| {
            f32::from_bits(new) < f32::from_bits(old)
        })
    }
}

/// Unlocks or locks an achievement.
///
/// # Safety
/// `name` must be null or a C string.
unsafe fn set_achievement_to(name: *const c_char, unlocked: bool) -> bool {
    // SAFETY: passed on from the caller.
    let Some(name) = (unsafe { arg(name) }) else {
        return false;
    };
    with(|s| {
        let Some(i) = s.achievement(name) else {
            return false;
        };
        let a = &mut s.achievements[i];
        if (a.unlock_time != 0) != unlocked {
            a.unlock_time = if unlocked { now() } else { 0 };
            let block = a.block;
            s.changed.insert(block);
            if unlocked {
                s.unlocked.push(i);
            } else {
                s.unlocked.retain(|&u| u != i);
            }
        }
        true
    })
}

unsafe extern "C" fn set_achievement(_: *mut c_void, name: *const c_char) -> bool {
    // SAFETY: passed on from the game.
    unsafe { set_achievement_to(name, true) }
}

unsafe extern "C" fn clear_achievement(_: *mut c_void, name: *const c_char) -> bool {
    // SAFETY: passed on from the game.
    unsafe { set_achievement_to(name, false) }
}

/// An achievement's unlock time (0 while locked).
///
/// # Safety
/// `name` must be null or a C string.
unsafe fn unlock_time(name: *const c_char) -> Option<u32> {
    // SAFETY: passed on from the caller.
    let name = unsafe { arg(name) }?;
    with(|s| s.achievement(name).map(|i| s.achievements[i].unlock_time))
}

unsafe extern "C" fn get_achievement(_: *mut c_void, name: *const c_char, achieved: *mut bool) -> bool {
    // SAFETY: passed on from the game, which gives a writable bool.
    unsafe { get_achievement_and_unlock_time(std::ptr::null_mut(), name, achieved, std::ptr::null_mut()) }
}

unsafe extern "C" fn get_achievement_and_unlock_time(
    _: *mut c_void,
    name: *const c_char,
    achieved: *mut bool,
    time: *mut u32,
) -> bool {
    // SAFETY: passed on from the game.
    let Some(t) = (unsafe { unlock_time(name) }) else {
        return false;
    };
    // SAFETY: the game gives writable pointers, or null.
    unsafe {
        put(achieved, t != 0);
        put(time, t);
    }
    true
}

/// `bool StoreStats()`: sends what changed. `false` before the stats came.
extern "C" fn store_stats(_: *mut c_void) -> bool {
    let session = session::get();
    let values = with(|s| {
        if !s.loaded {
            return None;
        }
        let changed = std::mem::take(&mut s.changed);
        let values: Vec<StatValue> = changed
            .into_iter()
            .map(|id| StatValue {
                id,
                value: s
                    .stats
                    .iter()
                    .find(|st| st.id == id)
                    .map_or_else(|| s.block(id), |st| st.value),
            })
            .collect();
        let unlocked = std::mem::take(&mut s.unlocked);
        if !values.is_empty() {
            s.storing.push_back(unlocked);
        }
        Some(values)
    });
    let Some(values) = values else {
        return false;
    };
    if values.is_empty() {
        // Nothing to send; the game still hears that all is kept.
        callbacks::post(USER_STATS_STORED, &user_stats_stored(session, RESULT_OK));
        return true;
    }
    if session.send(from_game::Msg::StoreStats(StoreStats { values: values.clone() })) {
        return true;
    }
    // Not sent: keep the changes for the next try.
    with(|s| {
        s.changed.extend(values.iter().map(|v| v.id));
        let unlocked = s.storing.pop_back().unwrap_or_default();
        s.unlocked.extend(unlocked);
    });
    false
}

/// `const char *GetAchievementDisplayAttribute(const char *name, const char *key)`:
/// `name`, `desc` or `hidden` ("0" or "1").
unsafe extern "C" fn get_achievement_display_attribute(
    _: *mut c_void,
    name: *const c_char,
    key: *const c_char,
) -> *const c_char {
    // SAFETY: the game gives C strings.
    let (Some(name), Some(key)) = (unsafe { arg(name) }, unsafe { arg(key) }) else {
        return c"".as_ptr();
    };
    with(|s| {
        let Some(i) = s.achievement(name) else {
            return c"".as_ptr();
        };
        let a = &s.achievements[i];
        match key {
            "name" => a.display_name.as_ptr(),
            "desc" => a.description.as_ptr(),
            "hidden" if a.hidden => c"1".as_ptr(),
            "hidden" => c"0".as_ptr(),
            _ => c"".as_ptr(),
        }
    })
}

/// `bool IndicateAchievementProgress(const char *name, uint32 progress, uint32 max)`:
/// tells the game, as Steam would after showing it. `false` if unlocked already.
unsafe extern "C" fn indicate_achievement_progress(
    _: *mut c_void,
    name: *const c_char,
    progress: u32,
    max: u32,
) -> bool {
    // SAFETY: passed on from the game.
    let Some(name) = (unsafe { arg(name) }) else {
        return false;
    };
    let found = with(|s| {
        s.achievement(name)
            .map(|i| &s.achievements[i])
            .filter(|a| a.unlock_time == 0)
            .map(|a| a.name.clone())
    });
    let Some(name) = found else {
        return false;
    };
    let session = session::get();
    callbacks::post(
        USER_ACHIEVEMENT_STORED,
        &achievement_stored(session, &name, progress, max),
    );
    true
}

extern "C" fn get_num_achievements(_: *mut c_void) -> u32 {
    with(|s| s.achievements.len() as u32)
}

extern "C" fn get_achievement_name(_: *mut c_void, index: u32) -> *const c_char {
    with(|s| {
        s.achievements
            .get(index as usize)
            .map_or(c"".as_ptr(), |a| a.name.as_ptr())
    })
}

/// Another player's stats aren't known; the player's own are.
fn is_me(steamid: u64) -> bool {
    steamid != 0 && steamid == session::get().steamid()
}

unsafe extern "C" fn get_user_stat_int(_: *mut c_void, steamid: u64, name: *const c_char, out: *mut i32) -> bool {
    // SAFETY: passed on from the game.
    is_me(steamid) && unsafe { get_stat_int(std::ptr::null_mut(), name, out) }
}

unsafe extern "C" fn get_user_stat_float(_: *mut c_void, steamid: u64, name: *const c_char, out: *mut f32) -> bool {
    // SAFETY: passed on from the game.
    is_me(steamid) && unsafe { get_stat_float(std::ptr::null_mut(), name, out) }
}

unsafe extern "C" fn get_user_achievement(
    _: *mut c_void,
    steamid: u64,
    name: *const c_char,
    achieved: *mut bool,
) -> bool {
    // SAFETY: passed on from the game.
    is_me(steamid) && unsafe { get_achievement(std::ptr::null_mut(), name, achieved) }
}

unsafe extern "C" fn get_user_achievement_and_unlock_time(
    _: *mut c_void,
    steamid: u64,
    name: *const c_char,
    achieved: *mut bool,
    time: *mut u32,
) -> bool {
    // SAFETY: passed on from the game.
    is_me(steamid) && unsafe { get_achievement_and_unlock_time(std::ptr::null_mut(), name, achieved, time) }
}

/// `bool ResetAllStats(bool achievements_too)`: back to the defaults, kept
/// on Steam with the next `StoreStats`.
extern "C" fn reset_all_stats(_: *mut c_void, achievements_too: bool) -> bool {
    with(|s| {
        if !s.loaded {
            return false;
        }
        for stat in &mut s.stats {
            stat.value = stat.default;
            s.changed.insert(stat.id);
        }
        if achievements_too {
            for a in &mut s.achievements {
                a.unlock_time = 0;
                s.changed.insert(a.block);
            }
            s.unlocked.clear();
        }
        true
    })
}

// The method order of each version, from the Steamworks headers.
pub const VERSIONS: &[Version] = &[
    Version::new(
        "STEAMUSERSTATS_INTERFACE_VERSION010",
        &[
            "RequestCurrentStats",
            "GetStat",
            "GetStat_2",
            "SetStat",
            "SetStat_2",
            "UpdateAvgRateStat",
            "GetAchievement",
            "SetAchievement",
            "ClearAchievement",
            "GetAchievementAndUnlockTime",
            "StoreStats",
            "GetAchievementIcon",
            "GetAchievementDisplayAttribute",
            "IndicateAchievementProgress",
            "RequestUserStats",
            "GetUserStat",
            "GetUserStat_2",
            "GetUserAchievement",
            "GetUserAchievementAndUnlockTime",
            "ResetAllStats",
            "FindOrCreateLeaderboard",
            "FindLeaderboard",
            "GetLeaderboardName",
            "GetLeaderboardEntryCount",
            "GetLeaderboardSortMethod",
            "GetLeaderboardDisplayType",
            "DownloadLeaderboardEntries",
            "DownloadLeaderboardEntriesForUsers",
            "GetDownloadedLeaderboardEntry",
            "UploadLeaderboardScore",
            "AttachLeaderboardUGC",
            "GetNumberOfCurrentPlayers",
            "RequestGlobalAchievementPercentages",
            "GetMostAchievedAchievementInfo",
            "GetNextMostAchievedAchievementInfo",
            "GetAchievementAchievedPercent",
            "RequestGlobalStats",
            "GetGlobalStat",
            "GetGlobalStat_2",
            "GetGlobalStatHistory",
            "GetGlobalStatHistory_2",
        ],
        CODE,
    ),
    Version::new(
        "STEAMUSERSTATS_INTERFACE_VERSION011",
        &[
            "RequestCurrentStats",
            "GetStat",
            "GetStat_2",
            "SetStat",
            "SetStat_2",
            "UpdateAvgRateStat",
            "GetAchievement",
            "SetAchievement",
            "ClearAchievement",
            "GetAchievementAndUnlockTime",
            "StoreStats",
            "GetAchievementIcon",
            "GetAchievementDisplayAttribute",
            "IndicateAchievementProgress",
            "GetNumAchievements",
            "GetAchievementName",
            "RequestUserStats",
            "GetUserStat",
            "GetUserStat_2",
            "GetUserAchievement",
            "GetUserAchievementAndUnlockTime",
            "ResetAllStats",
            "FindOrCreateLeaderboard",
            "FindLeaderboard",
            "GetLeaderboardName",
            "GetLeaderboardEntryCount",
            "GetLeaderboardSortMethod",
            "GetLeaderboardDisplayType",
            "DownloadLeaderboardEntries",
            "DownloadLeaderboardEntriesForUsers",
            "GetDownloadedLeaderboardEntry",
            "UploadLeaderboardScore",
            "AttachLeaderboardUGC",
            "GetNumberOfCurrentPlayers",
            "RequestGlobalAchievementPercentages",
            "GetMostAchievedAchievementInfo",
            "GetNextMostAchievedAchievementInfo",
            "GetAchievementAchievedPercent",
            "RequestGlobalStats",
            "GetGlobalStat",
            "GetGlobalStat_2",
            "GetGlobalStatHistory",
            "GetGlobalStatHistory_2",
        ],
        CODE,
    ),
    Version::new(
        "STEAMUSERSTATS_INTERFACE_VERSION012",
        &[
            "RequestCurrentStats",
            "GetStat",
            "GetStat_2",
            "SetStat",
            "SetStat_2",
            "UpdateAvgRateStat",
            "GetAchievement",
            "SetAchievement",
            "ClearAchievement",
            "GetAchievementAndUnlockTime",
            "StoreStats",
            "GetAchievementIcon",
            "GetAchievementDisplayAttribute",
            "IndicateAchievementProgress",
            "GetNumAchievements",
            "GetAchievementName",
            "RequestUserStats",
            "GetUserStat",
            "GetUserStat_2",
            "GetUserAchievement",
            "GetUserAchievementAndUnlockTime",
            "ResetAllStats",
            "FindOrCreateLeaderboard",
            "FindLeaderboard",
            "GetLeaderboardName",
            "GetLeaderboardEntryCount",
            "GetLeaderboardSortMethod",
            "GetLeaderboardDisplayType",
            "DownloadLeaderboardEntries",
            "DownloadLeaderboardEntriesForUsers",
            "GetDownloadedLeaderboardEntry",
            "UploadLeaderboardScore",
            "AttachLeaderboardUGC",
            "GetNumberOfCurrentPlayers",
            "RequestGlobalAchievementPercentages",
            "GetMostAchievedAchievementInfo",
            "GetNextMostAchievedAchievementInfo",
            "GetAchievementAchievedPercent",
            "RequestGlobalStats",
            "GetGlobalStat",
            "GetGlobalStat_2",
            "GetGlobalStatHistory",
            "GetGlobalStatHistory_2",
            "GetAchievementProgressLimits",
            "GetAchievementProgressLimits_2",
        ],
        CODE,
    ),
    Version::new(
        "STEAMUSERSTATS_INTERFACE_VERSION013",
        &[
            "GetStat",
            "GetStat_2",
            "SetStat",
            "SetStat_2",
            "UpdateAvgRateStat",
            "GetAchievement",
            "SetAchievement",
            "ClearAchievement",
            "GetAchievementAndUnlockTime",
            "StoreStats",
            "GetAchievementIcon",
            "GetAchievementDisplayAttribute",
            "IndicateAchievementProgress",
            "GetNumAchievements",
            "GetAchievementName",
            "RequestUserStats",
            "GetUserStat",
            "GetUserStat_2",
            "GetUserAchievement",
            "GetUserAchievementAndUnlockTime",
            "ResetAllStats",
            "FindOrCreateLeaderboard",
            "FindLeaderboard",
            "GetLeaderboardName",
            "GetLeaderboardEntryCount",
            "GetLeaderboardSortMethod",
            "GetLeaderboardDisplayType",
            "DownloadLeaderboardEntries",
            "DownloadLeaderboardEntriesForUsers",
            "GetDownloadedLeaderboardEntry",
            "UploadLeaderboardScore",
            "AttachLeaderboardUGC",
            "GetNumberOfCurrentPlayers",
            "RequestGlobalAchievementPercentages",
            "GetMostAchievedAchievementInfo",
            "GetNextMostAchievedAchievementInfo",
            "GetAchievementAchievedPercent",
            "RequestGlobalStats",
            "GetGlobalStat",
            "GetGlobalStat_2",
            "GetGlobalStatHistory",
            "GetGlobalStatHistory_2",
            "GetAchievementProgressLimits",
            "GetAchievementProgressLimits_2",
        ],
        CODE,
    ),
];
