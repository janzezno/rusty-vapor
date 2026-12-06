//! The shim as a game sees it: objects from `CreateInterface`, methods
//! called through their tables, and a fake rusty-vapor on the other end.
//!
//! The session is global, so this is the only test that connects.

use std::ffi::{CStr, c_char, c_void};
use std::os::unix::net::UnixListener;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use std::sync::{Arc, Mutex};

use game_ipc::{
    Achievement, Dlc, FromGame, InstalledApp, Logon, RESULT_OK, Session, Stat, StatKind, StatValue, Stats, StatsStored,
    ToGame, from_game, to_game,
};

use crate::callbacks::CallbackMsg;
use crate::*;

const STEAMID: u64 = 76561197960287930;

/// An ownership ticket's shape: 40 bytes of fields, then a 128-byte signature.
fn ownership_ticket() -> Vec<u8> {
    let mut t = vec![0u8; 40 + 128];
    t[0..4].copy_from_slice(&40u32.to_le_bytes());
    t[8..16].copy_from_slice(&STEAMID.to_le_bytes());
    t[16..20].copy_from_slice(&10u32.to_le_bytes());
    t
}

/// Calls method `slot` of `object` as `fn(this, args...) -> ret`.
macro_rules! call {
    ($object:expr, $slot:expr, fn($($ty:ty),*) -> $ret:ty $(, $arg:expr)*) => {{
        let object: *mut c_void = $object;
        assert!(!object.is_null());
        // SAFETY: objects start with a pointer to their method table, and the
        // slot and signature come from the version's method list.
        unsafe {
            let table = *(object as *const *const *const ());
            let f: unsafe extern "C" fn(*mut c_void $(, $ty)*) -> $ret = std::mem::transmute(*table.add($slot));
            f(object $(, $arg)*)
        }
    }};
}

fn interface(version: &CStr) -> *mut c_void {
    let mut code = -1;
    // SAFETY: a C string and an int to write.
    let object = unsafe { CreateInterface(version.as_ptr(), &mut code) };
    assert_eq!(code, 0);
    object
}

fn string(s: *const c_char) -> String {
    assert!(!s.is_null());
    // SAFETY: our methods return C strings that live as long as the session.
    unsafe { CStr::from_ptr(s) }.to_str().unwrap().to_owned()
}

/// The next callback's id, waiting up to a few seconds.
fn next_callback(pipe: i32) -> Option<i32> {
    next_callback_data(pipe).map(|(id, _)| id)
}

/// The next callback's id and data, waiting up to a few seconds.
fn next_callback_data(pipe: i32) -> Option<(i32, Vec<u8>)> {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(5) {
        let mut msg = std::mem::MaybeUninit::<CallbackMsg>::uninit();
        // SAFETY: room for one CallbackMsg.
        if unsafe { Steam_BGetCallback(pipe, msg.as_mut_ptr()) } {
            // SAFETY: filled in on success.
            let msg = unsafe { msg.assume_init() };
            let (user, id, param, size) = (msg.user, msg.id, msg.param, msg.size);
            assert_eq!(user, 1);
            // SAFETY: the callback's data stays valid until it is freed.
            let data = unsafe { std::slice::from_raw_parts(param, size as usize) }.to_vec();
            assert!(Steam_FreeLastCallback(pipe));
            return Some((id, data));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    None
}

#[test]
fn game_sees_the_account_through_the_interfaces() {
    let tmp = tempfile::tempdir().unwrap();
    let socket = tmp.path().join("ipc.sock");
    let userdata = tmp.path().join("userdata");
    let listener = UnixListener::bind(&socket).unwrap();
    let (go, wait) = mpsc::channel::<()>();
    let session = Session {
        appid: 10,
        steamid: STEAMID,
        persona_name: "Player".into(),
        logged_on: true,
        language: "english".into(),
        owned_apps: vec![10, 11, 20],
        dlc: vec![Dlc {
            appid: 11,
            name: "Extra".into(),
        }],
        installed: vec![InstalledApp {
            appid: 10,
            dir: "/games/Test".into(),
            buildid: 7,
        }],
        country: "CZ".into(),
        userdata: userdata.to_string_lossy().into_owned(),
        ownership_ticket: ownership_ticket(),
    };
    let (stored_tx, stored) = mpsc::channel::<Vec<StatValue>>();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let hello: FromGame = game_ipc::read_message(&mut stream).unwrap();
        let Some(from_game::Msg::Hello(hello)) = hello.msg else {
            panic!()
        };
        assert_eq!(hello.token, "token");
        let reply = ToGame {
            msg: Some(to_game::Msg::Session(session)),
        };
        game_ipc::write_message(&mut stream, &reply).unwrap();
        // Answers requests, as rusty-vapor would after asking Steam.
        let writer = Arc::new(Mutex::new(stream.try_clone().unwrap()));
        let answers = writer.clone();
        let requests = std::thread::spawn(move || {
            while let Ok(FromGame { msg: Some(msg) }) = game_ipc::read_message(&mut stream) {
                let reply = match msg {
                    from_game::Msg::RequestStats(_) => to_game::Msg::Stats(stats()),
                    from_game::Msg::StoreStats(store) => {
                        stored_tx.send(store.values).unwrap();
                        to_game::Msg::StatsStored(StatsStored {
                            eresult: RESULT_OK,
                            reverted: vec![],
                        })
                    }
                    from_game::Msg::Hello(_) => panic!("a second hello"),
                };
                let reply = ToGame { msg: Some(reply) };
                game_ipc::write_message(&mut *answers.lock().unwrap(), &reply).unwrap();
            }
        });
        // Signed out when the test says so.
        wait.recv().unwrap();
        let logon = Logon {
            logged_on: false,
            steamid: STEAMID,
        };
        let msg = ToGame {
            msg: Some(to_game::Msg::Logon(logon)),
        };
        game_ipc::write_message(&mut *writer.lock().unwrap(), &msg).unwrap();
        let _ = wait.recv();
        writer.lock().unwrap().shutdown(std::net::Shutdown::Both).unwrap();
        requests.join().unwrap();
    });
    crate::session::connect_to(&socket, "token").unwrap();

    // ISteamClient020: CreateSteamPipe 0, ConnectToGlobalUser 2, GetISteamUser 5,
    // GetISteamUtils 9, GetISteamGenericInterface 12, GetISteamApps 15.
    let client = interface(c"SteamClient020");
    let pipe = call!(client, 0, fn() -> i32);
    assert!(pipe > 0);
    let user = call!(client, 2, fn(i32) -> i32, pipe);
    assert_eq!(user, 1);
    assert_eq!(next_callback(pipe), Some(101), "SteamServersConnected_t");
    // The stats were asked for on connecting, as Steam does for a starting game.
    let (id, data) = next_callback_data(pipe).unwrap();
    assert_eq!(id, 1101, "UserStatsReceived_t");
    assert_eq!(data.len(), 20);
    assert_eq!(&data[0..8], &10u64.to_le_bytes());
    assert_eq!(&data[8..12], &RESULT_OK.to_le_bytes());
    assert_eq!(&data[12..20], &STEAMID.to_le_bytes());

    // ISteamUser023: BLoggedOn 1, GetSteamID 2, GetUserDataFolder 6, UserHasLicenseForApp 18.
    let steam_user = call!(
        client,
        5,
        fn(i32, i32, *const c_char) -> *mut c_void,
        user,
        pipe,
        c"SteamUser023".as_ptr()
    );
    assert!(call!(steam_user, 1, fn() -> bool));
    assert_eq!(call!(steam_user, 2, fn() -> u64), STEAMID);
    let mut buf = [0 as c_char; 512];
    assert!(call!(
        steam_user,
        6,
        fn(*mut c_char, i32) -> bool,
        buf.as_mut_ptr(),
        buf.len() as i32
    ));
    let folder = userdata.join(format!("{}/10/local", STEAMID as u32));
    assert_eq!(string(buf.as_ptr()), folder.to_str().unwrap());
    assert!(folder.is_dir());
    assert_eq!(call!(steam_user, 18, fn(u64, u32) -> i32, STEAMID, 20), 0);
    assert_eq!(call!(steam_user, 18, fn(u64, u32) -> i32, STEAMID, 30), 1);
    // Too small a buffer fails rather than giving half a path.
    assert!(!call!(steam_user, 6, fn(*mut c_char, i32) -> bool, buf.as_mut_ptr(), 4));

    // STEAMAPPS_INTERFACE_VERSION008, through the generic getter as newer SDKs do:
    // GetCurrentGameLanguage 4, BIsSubscribedApp 6, BIsDlcInstalled 7, GetDLCCount 10,
    // BGetDLCDataByIndex 11, GetAppInstallDir 18, GetAppBuildId 23.
    let apps = call!(
        client,
        12,
        fn(i32, i32, *const c_char) -> *mut c_void,
        user,
        pipe,
        c"STEAMAPPS_INTERFACE_VERSION008".as_ptr()
    );
    assert_eq!(string(call!(apps, 4, fn() -> *const c_char)), "english");
    assert!(call!(apps, 6, fn(u32) -> bool, 20));
    assert!(!call!(apps, 6, fn(u32) -> bool, 30));
    assert!(call!(apps, 7, fn(u32) -> bool, 11));
    assert_eq!(call!(apps, 10, fn() -> i32), 1);
    let (mut dlc, mut available) = (0u32, false);
    assert!(call!(
        apps,
        11,
        fn(i32, *mut u32, *mut bool, *mut c_char, i32) -> bool,
        0,
        &mut dlc,
        &mut available,
        buf.as_mut_ptr(),
        buf.len() as i32
    ));
    assert_eq!((dlc, available, string(buf.as_ptr()).as_str()), (11, true, "Extra"));
    assert!(!call!(
        apps,
        11,
        fn(i32, *mut u32, *mut bool, *mut c_char, i32) -> bool,
        1,
        &mut dlc,
        &mut available,
        buf.as_mut_ptr(),
        buf.len() as i32
    ));
    assert_eq!(
        call!(
            apps,
            18,
            fn(u32, *mut c_char, u32) -> u32,
            10,
            buf.as_mut_ptr(),
            buf.len() as u32
        ),
        11
    );
    assert_eq!(string(buf.as_ptr()), "/games/Test");
    assert_eq!(call!(apps, 23, fn() -> i32), 7);

    // SteamUtils010: GetIPCountry 4, GetAppID 9. SteamFriends017: GetPersonaName 0.
    let utils = call!(
        client,
        9,
        fn(i32, *const c_char) -> *mut c_void,
        pipe,
        c"SteamUtils010".as_ptr()
    );
    assert_eq!(call!(utils, 9, fn() -> u32), 10);
    assert_eq!(string(call!(utils, 4, fn() -> *const c_char)), "CZ");
    let friends = interface(c"SteamFriends017");
    assert_eq!(string(call!(friends, 0, fn() -> *const c_char)), "Player");

    // STEAMAPPTICKET_INTERFACE_VERSION001: GetAppOwnershipTicketData 0, as Steam's DRM calls it.
    let app_ticket = interface(c"STEAMAPPTICKET_INTERFACE_VERSION001");
    let mut ticket = [0u8; 1024];
    let (mut appid_at, mut steamid_at, mut signature_at, mut signature_size) = (0u32, 0u32, 0u32, 0u32);
    let ticket_data = |appid: u32, size: u32, at: [*mut u32; 4], buf: *mut u8| {
        call!(
            app_ticket,
            0,
            fn(u32, *mut u8, u32, *mut u32, *mut u32, *mut u32, *mut u32) -> u32,
            appid,
            buf,
            size,
            at[0],
            at[1],
            at[2],
            at[3]
        )
    };
    let at = [
        &mut appid_at as *mut u32,
        &mut steamid_at,
        &mut signature_at,
        &mut signature_size,
    ];
    assert_eq!(ticket_data(10, 1024, at, ticket.as_mut_ptr()), 168);
    assert_eq!(&ticket[..168], ownership_ticket());
    assert_eq!((appid_at, steamid_at, signature_at, signature_size), (16, 8, 40, 128));
    assert_eq!(
        ticket_data(20, 1024, at, ticket.as_mut_ptr()),
        0,
        "another app's ticket"
    );
    assert_eq!(ticket_data(10, 100, at, ticket.as_mut_ptr()), 0, "too small a buffer");

    user_stats(client, user, pipe, &stored);

    // The same version gives the same object.
    assert_eq!(interface(c"SteamFriends017"), friends);
    // A version we don't implement is still "known", and its methods return 0.
    assert!(Steam_IsKnownInterface(c"SteamNetworkingSockets012".as_ptr()));
    let sockets = interface(c"SteamNetworkingSockets012");
    assert_eq!(call!(sockets, 40, fn(u64, u64) -> u64, 1, 2), 0);

    // Signing out reaches the game as SteamServersDisconnected_t.
    go.send(()).unwrap();
    assert_eq!(next_callback(pipe), Some(103));
    assert!(!call!(steam_user, 1, fn() -> bool));

    assert!(!call!(client, 23, fn() -> bool), "a pipe is still open");
    assert!(call!(client, 1, fn(i32) -> bool, pipe));
    assert!(call!(client, 23, fn() -> bool));
    drop(go);
    server.join().unwrap();
}

/// What the fake rusty-vapor says the game's stats are.
fn stats() -> Stats {
    let achievement = |name: &str, bit, unlock_time| Achievement {
        name: name.into(),
        block: 1,
        bit,
        display_name: format!("{name} shown"),
        description: "Lose a game".into(),
        hidden: bit == 1,
        unlock_time,
    };
    Stats {
        eresult: RESULT_OK,
        stats: vec![
            Stat {
                id: 2,
                name: "kills".into(),
                kind: StatKind::Int as i32,
                value: 5,
                default: 0,
                increment_only: true,
            },
            Stat {
                id: 3,
                name: "speed".into(),
                kind: StatKind::Float as i32,
                value: 1.5f32.to_bits(),
                default: 0,
                increment_only: false,
            },
        ],
        achievements: vec![achievement("ACH_WIN", 0, 100), achievement("ACH_LOSE", 1, 0)],
    }
}

/// STEAMUSERSTATS_INTERFACE_VERSION012, with the stats from [`stats`].
fn user_stats(client: *mut c_void, user: i32, pipe: i32, stored: &mpsc::Receiver<Vec<StatValue>>) {
    // ISteamClient020: GetISteamUserStats 13.
    let stats = call!(
        client,
        13,
        fn(i32, i32, *const c_char) -> *mut c_void,
        user,
        pipe,
        c"STEAMUSERSTATS_INTERFACE_VERSION012".as_ptr()
    );
    // GetStat 1, GetStat_2 2, SetStat 3, SetStat_2 4.
    let (mut int, mut float) = (0i32, 0f32);
    assert!(call!(
        stats,
        1,
        fn(*const c_char, *mut i32) -> bool,
        c"kills".as_ptr(),
        &mut int
    ));
    assert_eq!(int, 5);
    assert!(
        !call!(
            stats,
            1,
            fn(*const c_char, *mut i32) -> bool,
            c"speed".as_ptr(),
            &mut int
        ),
        "not an int"
    );
    assert!(!call!(
        stats,
        1,
        fn(*const c_char, *mut i32) -> bool,
        c"nope".as_ptr(),
        &mut int
    ));
    assert!(
        !call!(stats, 3, fn(*const c_char, i32) -> bool, c"kills".as_ptr(), 4),
        "increment-only"
    );
    assert!(call!(stats, 3, fn(*const c_char, i32) -> bool, c"kills".as_ptr(), 6));
    assert!(call!(
        stats,
        2,
        fn(*const c_char, *mut f32) -> bool,
        c"speed".as_ptr(),
        &mut float
    ));
    assert_eq!(float, 1.5);
    assert!(call!(stats, 4, fn(*const c_char, f32) -> bool, c"speed".as_ptr(), 2.5));
    assert!(call!(
        stats,
        2,
        fn(*const c_char, *mut f32) -> bool,
        c"speed".as_ptr(),
        &mut float
    ));
    assert_eq!(float, 2.5);

    // GetNumAchievements 14, GetAchievementName 15, GetAchievementDisplayAttribute 12,
    // GetAchievementAndUnlockTime 9.
    assert_eq!(call!(stats, 14, fn() -> u32), 2);
    assert_eq!(string(call!(stats, 15, fn(u32) -> *const c_char, 1)), "ACH_LOSE");
    let attribute = |key: &CStr| {
        string(call!(
            stats,
            12,
            fn(*const c_char, *const c_char) -> *const c_char,
            c"ACH_LOSE".as_ptr(),
            key.as_ptr()
        ))
    };
    assert_eq!(attribute(c"name"), "ACH_LOSE shown");
    assert_eq!(attribute(c"desc"), "Lose a game");
    assert_eq!(attribute(c"hidden"), "1");
    let (mut achieved, mut time) = (false, 0u32);
    assert!(call!(
        stats,
        9,
        fn(*const c_char, *mut bool, *mut u32) -> bool,
        c"ACH_WIN".as_ptr(),
        &mut achieved,
        &mut time
    ));
    assert_eq!((achieved, time), (true, 100));

    // SetAchievement 7, GetAchievement 6, StoreStats 10.
    assert!(call!(stats, 7, fn(*const c_char) -> bool, c"ACH_LOSE".as_ptr()));
    assert!(call!(
        stats,
        6,
        fn(*const c_char, *mut bool) -> bool,
        c"ACH_LOSE".as_ptr(),
        &mut achieved
    ));
    assert!(achieved);
    assert!(call!(stats, 10, fn() -> bool));
    let values = stored.recv_timeout(Duration::from_secs(5)).unwrap();
    let values: Vec<_> = values.iter().map(|v| (v.id, v.value)).collect();
    assert_eq!(
        values,
        [(1, 0b11), (2, 6), (3, 2.5f32.to_bits())],
        "the block holds both bits"
    );
    assert_eq!(next_callback(pipe), Some(1102), "UserStatsStored_t");
    let (id, data) = next_callback_data(pipe).unwrap();
    assert_eq!(id, 1103, "UserAchievementStored_t");
    assert_eq!(data.len(), 148);
    assert_eq!(&data[9..18], b"ACH_LOSE\0");
    // Nothing changed since: stored at once, without asking Steam.
    assert!(call!(stats, 10, fn() -> bool));
    assert_eq!(next_callback(pipe), Some(1102));
    assert!(stored.try_recv().is_err());
}
