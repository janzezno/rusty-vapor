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
    Achievement, AuthSessionValidated, AuthTicket, AuthTicketConfirmed, Dlc, FromGame, InstalledApp,
    LeaderboardEntries, LeaderboardEntry, LeaderboardFound, Logon, Persona, Personas, RESULT_OK, ScoreUploaded,
    Session, Stat, StatKind, StatValue, Stats, StatsStored, ToGame, from_game, to_game,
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
                let replies = match msg {
                    from_game::Msg::RequestStats(_) => vec![to_game::Msg::Stats(stats())],
                    from_game::Msg::StoreStats(store) => {
                        stored_tx.send(store.values).unwrap();
                        vec![to_game::Msg::StatsStored(StatsStored {
                            eresult: RESULT_OK,
                            reverted: vec![],
                        })]
                    }
                    // A ticket at once, and Steam's confirmation right after:
                    // sooner than a real one, which the shim must cope with.
                    from_game::Msg::GetAuthTicket(get) => vec![
                        to_game::Msg::AuthTicket(AuthTicket {
                            handle: get.handle,
                            eresult: RESULT_OK,
                            ticket: vec![0xAB; 240],
                        }),
                        to_game::Msg::AuthTicketConfirmed(AuthTicketConfirmed {
                            handle: get.handle,
                            eresult: RESULT_OK,
                        }),
                    ],
                    from_game::Msg::BeginAuthSession(begin) => {
                        vec![to_game::Msg::AuthSessionValidated(AuthSessionValidated {
                            steamid: begin.steamid,
                            response: 0,
                            owner_steamid: begin.steamid,
                        })]
                    }
                    from_game::Msg::CancelAuthTicket(_) | from_game::Msg::EndAuthSession(_) => vec![],
                    from_game::Msg::FindLeaderboard(find) => vec![to_game::Msg::LeaderboardFound(found(find))],
                    from_game::Msg::UploadScore(upload) => {
                        assert_eq!(
                            (upload.leaderboard, upload.method, upload.details.as_slice()),
                            (42, 1, &[7, 8][..])
                        );
                        vec![to_game::Msg::ScoreUploaded(ScoreUploaded {
                            call: upload.call,
                            eresult: RESULT_OK,
                            score_changed: true,
                            rank_previous: 0,
                            rank_new: 2,
                            entry_count: 4,
                        })]
                    }
                    // Names first, as rusty-vapor sends them.
                    from_game::Msg::DownloadEntries(download) => {
                        let entries = entries(download);
                        let ids: Vec<u64> = entries.entries.iter().map(|e| e.steamid).collect();
                        vec![
                            to_game::Msg::Personas(personas(&ids)),
                            to_game::Msg::LeaderboardEntries(entries),
                        ]
                    }
                    from_game::Msg::RequestPersonas(req) => vec![to_game::Msg::Personas(personas(&req.steamids))],
                    from_game::Msg::Hello(_) => panic!("a second hello"),
                };
                for reply in replies {
                    let reply = ToGame { msg: Some(reply) };
                    game_ipc::write_message(&mut *answers.lock().unwrap(), &reply).unwrap();
                }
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
    leaderboards(pipe);
    other_players(friends, pipe);
    remote_storage(
        client,
        user,
        pipe,
        &userdata.join(format!("{}/10/remote", STEAMID as u32)),
    );
    auth_tickets(steam_user, pipe);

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
    // SteamFriends017: RequestUserInformation 37. Offline, nothing to wait for.
    assert!(!call!(friends, 37, fn(u64, bool) -> bool, STEAMID + 3, true));
    // Offline, a leaderboard call fails at once.
    let stats = interface(c"STEAMUSERSTATS_INTERFACE_VERSION012");
    let call = call!(stats, 23, fn(*const c_char) -> u64, c"Fastest".as_ptr());
    let result = call_result(pipe, call, 1104, 12);
    assert_eq!(result[8], 0, "not found");

    assert!(!call!(client, 23, fn() -> bool), "a pipe is still open");
    assert!(call!(client, 1, fn(i32) -> bool, pipe));
    assert!(call!(client, 23, fn() -> bool));
    drop(go);
    server.join().unwrap();
}

/// Another player's session ticket for `appid`, good for years.
fn peer_ticket(steamid: u64, appid: u32) -> Vec<u8> {
    let mut t = vec![0u8; 56 + 40 + 128];
    t[0..4].copy_from_slice(&20u32.to_le_bytes());
    t[12..20].copy_from_slice(&steamid.to_le_bytes());
    t[24..28].copy_from_slice(&24u32.to_le_bytes());
    t[52..56].copy_from_slice(&(40u32 + 128).to_le_bytes());
    t[56..60].copy_from_slice(&40u32.to_le_bytes());
    t[64..72].copy_from_slice(&steamid.to_le_bytes());
    t[72..76].copy_from_slice(&appid.to_le_bytes());
    t[92..96].copy_from_slice(&u32::MAX.to_le_bytes());
    t
}

/// Auth session tickets through SteamUser023: GetAuthSessionTicket 13,
/// GetAuthTicketForWebApi 14, BeginAuthSession 15, EndAuthSession 16, CancelAuthTicket 17.
fn auth_tickets(steam_user: *mut c_void, pipe: i32) {
    let mut buf = [0u8; 1024];
    let mut size = 0u32;
    let get = |buf: &mut [u8], size: &mut u32, max: i32| {
        call!(
            steam_user,
            13,
            fn(*mut u8, i32, *mut u32, *const c_void) -> u32,
            buf.as_mut_ptr(),
            max,
            size,
            std::ptr::null()
        )
    };
    let handle = get(&mut buf, &mut size, 1024);
    assert_ne!(handle, 0);
    assert_eq!(size, 240);
    assert!(buf[..240].iter().all(|&b| b == 0xAB));
    let (id, data) = next_callback_data(pipe).unwrap();
    assert_eq!(id, 163, "GetAuthSessionTicketResponse_t");
    assert_eq!(&data[0..4], &handle.to_le_bytes());
    assert_eq!(&data[4..8], &RESULT_OK.to_le_bytes());
    // Too small a buffer gets no ticket, and the game hears nothing of it.
    assert_eq!(get(&mut buf, &mut size, 100), 0);
    assert_eq!(size, 0);
    call!(steam_user, 17, fn(u32) -> (), handle);

    let web = call!(steam_user, 14, fn(*const c_char) -> u32, c"MyService".as_ptr());
    assert_ne!(web, 0);
    let (id, data) = next_callback_data(pipe).unwrap();
    assert_eq!(id, 168, "GetTicketForWebApiResponse_t");
    assert_eq!(data.len(), 12 + 2560);
    assert_eq!(&data[0..4], &web.to_le_bytes());
    assert_eq!(&data[4..8], &RESULT_OK.to_le_bytes());
    assert_eq!(&data[8..12], &240i32.to_le_bytes());

    let peer = 76561197960287931u64;
    let begin = |ticket: &[u8], steamid: u64| {
        call!(
            steam_user,
            15,
            fn(*const u8, i32, u64) -> i32,
            ticket.as_ptr(),
            ticket.len() as i32,
            steamid
        )
    };
    assert_eq!(begin(&peer_ticket(peer, 20), peer), 4, "another game's ticket");
    assert_eq!(begin(&peer_ticket(peer, 10), STEAMID), 1, "someone else's ticket");
    assert_eq!(begin(&peer_ticket(peer, 10), peer), 0);
    assert_eq!(begin(&peer_ticket(peer, 10), peer), 2, "already checking them");
    let (id, data) = next_callback_data(pipe).unwrap();
    assert_eq!(id, 143, "ValidateAuthTicketResponse_t");
    assert_eq!(data.len(), 20);
    assert_eq!(&data[0..8], &peer.to_le_bytes());
    assert_eq!(&data[8..12], &0i32.to_le_bytes());
    assert_eq!(&data[12..20], &peer.to_le_bytes());
    call!(steam_user, 16, fn(u64) -> (), peer);
    assert_eq!(begin(&peer_ticket(peer, 10), peer), 0, "a new session after the end");
    assert_eq!(next_callback(pipe), Some(143));
    call!(steam_user, 16, fn(u64) -> (), peer);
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

/// `ISteamRemoteStorage` as a game saving through it sees it.
fn remote_storage(client: *mut c_void, user: i32, pipe: i32, folder: &std::path::Path) {
    // STEAMREMOTESTORAGE_INTERFACE_VERSION016: FileWrite 0, FileRead 1, FileWriteAsync 2,
    // FileReadAsync 3, FileReadAsyncComplete 4, FileDelete 6, FileWriteStreamOpen 9,
    // FileWriteStreamWriteChunk 10, FileWriteStreamClose 11, FileExists 13, GetFileSize 15,
    // GetFileCount 18, GetFileNameAndSize 19, GetQuota 20.
    let storage = call!(
        client,
        12,
        fn(i32, i32, *const c_char) -> *mut c_void,
        user,
        pipe,
        c"STEAMREMOTESTORAGE_INTERFACE_VERSION016".as_ptr()
    );
    let save = b"level 3, 120 coins";
    assert!(call!(
        storage,
        0,
        fn(*const c_char, *const u8, i32) -> bool,
        c"saves\\slot1.sav".as_ptr(),
        save.as_ptr(),
        save.len() as i32
    ));
    assert_eq!(std::fs::read(folder.join("saves/slot1.sav")).unwrap(), save);
    assert!(call!(
        storage,
        13,
        fn(*const c_char) -> bool,
        c"saves/slot1.sav".as_ptr()
    ));
    assert!(!call!(
        storage,
        13,
        fn(*const c_char) -> bool,
        c"saves/slot2.sav".as_ptr()
    ));
    assert_eq!(
        call!(storage, 15, fn(*const c_char) -> i32, c"saves/slot1.sav".as_ptr()),
        save.len() as i32
    );
    let mut buf = [0u8; 64];
    assert_eq!(
        call!(
            storage,
            1,
            fn(*const c_char, *mut u8, i32) -> i32,
            c"saves/slot1.sav".as_ptr(),
            buf.as_mut_ptr(),
            5
        ),
        5
    );
    assert_eq!(&buf[..5], b"level");
    // A name that would leave the folder is refused.
    assert!(!call!(
        storage,
        0,
        fn(*const c_char, *const u8, i32) -> bool,
        c"../escape".as_ptr(),
        save.as_ptr(),
        1
    ));
    assert!(!folder.parent().unwrap().join("escape").exists());

    // A stream is written whole on close.
    let stream = call!(storage, 9, fn(*const c_char) -> u64, c"options.cfg".as_ptr());
    assert_ne!(stream, u64::MAX);
    for chunk in [&b"vsync="[..], b"on"] {
        assert!(call!(
            storage,
            10,
            fn(u64, *const u8, i32) -> bool,
            stream,
            chunk.as_ptr(),
            chunk.len() as i32
        ));
    }
    assert!(!folder.join("options.cfg").exists());
    assert!(call!(storage, 11, fn(u64) -> bool, stream));
    assert_eq!(std::fs::read(folder.join("options.cfg")).unwrap(), b"vsync=on");

    assert_eq!(call!(storage, 18, fn() -> i32), 2);
    let mut size = 0i32;
    assert_eq!(
        string(call!(storage, 19, fn(i32, *mut i32) -> *const c_char, 0, &mut size)),
        "options.cfg"
    );
    assert_eq!(size, 8);
    assert_eq!(
        string(call!(storage, 19, fn(i32, *mut i32) -> *const c_char, 1, &mut size)),
        "saves/slot1.sav"
    );
    assert_eq!(
        string(call!(storage, 19, fn(i32, *mut i32) -> *const c_char, 2, &mut size)),
        ""
    );
    let (mut total, mut available) = (0u64, 0u64);
    assert!(call!(
        storage,
        20,
        fn(*mut u64, *mut u64) -> bool,
        &mut total,
        &mut available
    ));
    assert_eq!(total - available, save.len() as u64 + 8);

    // Async calls end with SteamAPICallCompleted_t, then hand out their result once.
    let call = call!(
        storage,
        2,
        fn(*const c_char, *const u8, u32) -> u64,
        c"async.sav".as_ptr(),
        save.as_ptr(),
        save.len() as u32
    );
    assert_ne!(call, 0);
    let (id, data) = next_callback_data(pipe).unwrap();
    assert_eq!(id, 703, "SteamAPICallCompleted_t");
    assert_eq!(&data[0..8], &call.to_le_bytes());
    assert_eq!(&data[8..12], &1331i32.to_le_bytes());
    assert_eq!(&data[12..16], &4u32.to_le_bytes());
    let (mut result, mut failed) = ([0u8; 4], true);
    // SAFETY: four writable bytes and a bool.
    assert!(unsafe { Steam_GetAPICallResult(pipe, call, result.as_mut_ptr().cast(), 4, 1331, &mut failed) });
    assert!(!failed);
    assert_eq!(i32::from_le_bytes(result), RESULT_OK);
    // SAFETY: as above.
    assert!(!unsafe { Steam_GetAPICallResult(pipe, call, result.as_mut_ptr().cast(), 4, 1331, &mut failed) });

    let call = call!(
        storage,
        3,
        fn(*const c_char, u32, u32) -> u64,
        c"async.sav".as_ptr(),
        9,
        100
    );
    let (id, _) = next_callback_data(pipe).unwrap();
    assert_eq!(id, 703);
    let mut result = [0u8; 20];
    // SAFETY: twenty writable bytes and a bool.
    assert!(unsafe { Steam_GetAPICallResult(pipe, call, result.as_mut_ptr().cast(), 20, 1332, &mut failed) });
    assert_eq!(&result[0..8], &call.to_le_bytes());
    assert_eq!(&result[8..12], &RESULT_OK.to_le_bytes());
    assert_eq!(&result[12..16], &9u32.to_le_bytes());
    assert_eq!(&result[16..20], &9u32.to_le_bytes(), "bytes read");
    assert!(call!(
        storage,
        4,
        fn(u64, *mut u8, u32) -> bool,
        call,
        buf.as_mut_ptr(),
        9
    ));
    assert_eq!(&buf[..9], b"120 coins");

    assert!(call!(storage, 6, fn(*const c_char) -> bool, c"async.sav".as_ptr()));
    assert!(!folder.join("async.sav").exists());

    // Version 012 takes int32s in GetQuota (slot 17).
    let old = interface(c"STEAMREMOTESTORAGE_INTERFACE_VERSION012");
    let (mut total, mut available) = ([0i32, -1], [0i32, -1]);
    assert!(call!(
        old,
        17,
        fn(*mut i32, *mut i32) -> bool,
        total.as_mut_ptr(),
        available.as_mut_ptr()
    ));
    assert_eq!((total[1], available[1]), (-1, -1), "wrote past an int32");
    assert_eq!(total[0] - available[0], save.len() as i32 + 8);
}

/// The fake rusty-vapor's answer to a find: only "Fastest" exists.
fn found(find: game_ipc::FindLeaderboard) -> LeaderboardFound {
    if find.name != "Fastest" {
        return LeaderboardFound {
            call: find.call,
            eresult: 9,
            ..LeaderboardFound::default()
        };
    }
    LeaderboardFound {
        call: find.call,
        eresult: RESULT_OK,
        id: 42,
        name: find.name,
        entry_count: 3,
        sort_method: 1,
        display_type: 3,
    }
}

/// The fake rusty-vapor's answer to a download: the players asked for, or
/// two from the top.
fn entries(download: game_ipc::DownloadEntries) -> LeaderboardEntries {
    let entry = |steamid, rank| LeaderboardEntry {
        steamid,
        rank,
        score: 1000 - rank,
        details: vec![rank, rank * 10, rank * 100],
        ugc: u64::MAX,
    };
    let entries = match download.request {
        3 => download.steamids.iter().map(|&id| entry(id, 3)).collect(),
        _ => vec![entry(STEAMID + 1, 1), entry(STEAMID, 2)],
    };
    LeaderboardEntries {
        call: download.call,
        eresult: RESULT_OK,
        entries,
        entry_count: 4,
    }
}

/// Waits for `SteamAPICallCompleted_t` for `call`, then takes its result,
/// `size` bytes of callback `id`.
fn call_result(pipe: i32, call: u64, id: i32, size: usize) -> Vec<u8> {
    assert_ne!(call, 0);
    let (done, data) = next_callback_data(pipe).unwrap();
    assert_eq!(done, 703, "SteamAPICallCompleted_t");
    assert_eq!(&data[0..8], &call.to_le_bytes());
    assert_eq!(&data[8..12], &id.to_le_bytes());
    assert_eq!(&data[12..16], &(size as u32).to_le_bytes());
    let (mut result, mut failed) = (vec![0u8; size], true);
    // SAFETY: `size` writable bytes and a bool.
    assert!(unsafe { Steam_GetAPICallResult(pipe, call, result.as_mut_ptr().cast(), size as i32, id, &mut failed) });
    assert!(!failed);
    result
}

/// Leaderboards in STEAMUSERSTATS_INTERFACE_VERSION012, against the fake's
/// [`found`] and [`entries`].
fn leaderboards(pipe: i32) {
    let stats = interface(c"STEAMUSERSTATS_INTERFACE_VERSION012");
    let int = |b: &[u8], at: usize| i32::from_le_bytes(b[at..at + 4].try_into().unwrap());
    let long = |b: &[u8], at: usize| u64::from_le_bytes(b[at..at + 8].try_into().unwrap());

    // FindLeaderboard 23, FindOrCreateLeaderboard 22.
    let call = call!(stats, 23, fn(*const c_char) -> u64, c"Slowest".as_ptr());
    let result = call_result(pipe, call, 1104, 12);
    assert_eq!((long(&result, 0), result[8]), (0, 0), "no such leaderboard");
    let call = call!(stats, 22, fn(*const c_char, i32, i32) -> u64, c"Fastest".as_ptr(), 1, 3);
    let result = call_result(pipe, call, 1104, 12);
    assert_eq!((long(&result, 0), result[8]), (42, 1));
    let board = 42u64;

    // GetLeaderboardName 24, GetLeaderboardEntryCount 25, GetLeaderboardSortMethod 26,
    // GetLeaderboardDisplayType 27.
    assert_eq!(string(call!(stats, 24, fn(u64) -> *const c_char, board)), "Fastest");
    assert_eq!(string(call!(stats, 24, fn(u64) -> *const c_char, 7)), "");
    assert_eq!(call!(stats, 25, fn(u64) -> i32, board), 3);
    assert_eq!(call!(stats, 26, fn(u64) -> i32, board), 1);
    assert_eq!(call!(stats, 27, fn(u64) -> i32, board), 3);

    // UploadLeaderboardScore 31.
    let details = [7i32, 8];
    let call = call!(
        stats,
        31,
        fn(u64, i32, i32, *const i32, i32) -> u64,
        board,
        1,
        555,
        details.as_ptr(),
        2
    );
    let result = call_result(pipe, call, 1106, 28);
    assert_eq!((result[0], long(&result, 4), int(&result, 12)), (1, board, 555));
    assert_eq!((result[16], int(&result, 20), int(&result, 24)), (1, 2, 0));
    assert_eq!(call!(stats, 25, fn(u64) -> i32, board), 4, "the new count");
    assert_eq!(
        call!(
            stats,
            31,
            fn(u64, i32, i32, *const i32, i32) -> u64,
            board,
            1,
            1,
            details.as_ptr(),
            65
        ),
        0,
        "too many details"
    );

    // DownloadLeaderboardEntries 28, GetDownloadedLeaderboardEntry 30.
    let call = call!(stats, 28, fn(u64, i32, i32, i32) -> u64, board, 0, 1, 10);
    assert_eq!(persona_change(pipe), STEAMID + 1, "names come before the entries");
    let result = call_result(pipe, call, 1105, 20);
    assert_eq!((long(&result, 0), int(&result, 16)), (board, 2));
    let entries = long(&result, 8);
    assert_ne!(entries, 0);
    let (mut entry, mut details) = ([0u8; 28], [0i32; 2]);
    assert!(call!(
        stats,
        30,
        fn(u64, i32, *mut u8, *mut i32, i32) -> bool,
        entries,
        1,
        entry.as_mut_ptr(),
        details.as_mut_ptr(),
        2
    ));
    assert_eq!((long(&entry, 0), int(&entry, 8), int(&entry, 12)), (STEAMID, 2, 998));
    assert_eq!(int(&entry, 16), 3, "all the details there are");
    assert_eq!(details, [2, 20], "as many as there's room for");
    assert!(!call!(
        stats,
        30,
        fn(u64, i32, *mut u8, *mut i32, i32) -> bool,
        entries,
        2,
        entry.as_mut_ptr(),
        details.as_mut_ptr(),
        2
    ));

    // DownloadLeaderboardEntriesForUsers 29.
    let users = [STEAMID + 5];
    let call = call!(stats, 29, fn(u64, *const u64, i32) -> u64, board, users.as_ptr(), 1);
    assert_eq!(persona_change(pipe), STEAMID + 5);
    let result = call_result(pipe, call, 1105, 20);
    assert_eq!(int(&result, 16), 1);
    assert!(call!(
        stats,
        30,
        fn(u64, i32, *mut u8, *mut i32, i32) -> bool,
        long(&result, 8),
        0,
        entry.as_mut_ptr(),
        std::ptr::null_mut(),
        0
    ));
    assert_eq!(long(&entry, 0), STEAMID + 5);
}

/// The fake rusty-vapor's names: "Player n" for the player's SteamID plus n,
/// none for the player, who the shim knows, or for n = 9.
fn personas(steamids: &[u64]) -> Personas {
    Personas {
        personas: steamids
            .iter()
            .filter(|&&id| id != STEAMID && id != STEAMID + 9)
            .map(|&id| Persona {
                steamid: id,
                name: format!("Player {}", id - STEAMID),
            })
            .collect(),
    }
}

/// Waits for `PersonaStateChange_t` about a new name, and gives its player.
fn persona_change(pipe: i32) -> u64 {
    let (id, data) = next_callback_data(pipe).unwrap();
    assert_eq!((id, data.len()), (304, 12), "PersonaStateChange_t");
    assert_eq!(&data[8..12], &1i32.to_le_bytes(), "k_EPersonaChangeName");
    u64::from_le_bytes(data[0..8].try_into().unwrap())
}

/// Other players' names in SteamFriends017: GetFriendPersonaName 7,
/// RequestUserInformation 37. Runs after [`leaderboards`], which named
/// players 1 and 5.
fn other_players(friends: *mut c_void, pipe: i32) {
    let name = |id: u64| string(call!(friends, 7, fn(u64) -> *const c_char, id));
    let request = |id: u64| call!(friends, 37, fn(u64, bool) -> bool, id, true);
    assert_eq!(name(STEAMID), "Player");
    assert_eq!(name(STEAMID + 1), "Player 1", "named by a leaderboard download");
    assert!(!request(STEAMID + 1), "already known");
    assert!(!request(STEAMID), "the player");
    assert!(!request(0));

    assert_eq!(name(STEAMID + 2), "");
    assert!(request(STEAMID + 2));
    assert!(request(STEAMID + 2), "still on its way");
    assert_eq!(persona_change(pipe), STEAMID + 2);
    assert_eq!(name(STEAMID + 2), "Player 2");
    assert!(!request(STEAMID + 2));
}
