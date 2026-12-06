//! The shim as a game sees it: objects from `CreateInterface`, methods
//! called through their tables, and a fake rusty-vapor on the other end.
//!
//! The session is global, so this is the only test that connects.

use std::ffi::{CStr, c_char, c_void};
use std::os::unix::net::UnixListener;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use game_ipc::{Dlc, FromGame, InstalledApp, Logon, Session, ToGame, from_game, to_game};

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
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(5) {
        let mut msg = std::mem::MaybeUninit::<CallbackMsg>::uninit();
        // SAFETY: room for one CallbackMsg.
        if unsafe { Steam_BGetCallback(pipe, msg.as_mut_ptr()) } {
            // SAFETY: filled in on success.
            let msg = unsafe { msg.assume_init() };
            let (user, id) = (msg.user, msg.id);
            assert_eq!(user, 1);
            assert!(Steam_FreeLastCallback(pipe));
            return Some(id);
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
        // Signed out when the test says so.
        wait.recv().unwrap();
        let logon = Logon {
            logged_on: false,
            steamid: STEAMID,
        };
        let msg = ToGame {
            msg: Some(to_game::Msg::Logon(logon)),
        };
        game_ipc::write_message(&mut stream, &msg).unwrap();
        let _ = wait.recv();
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
