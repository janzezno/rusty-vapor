//! Live check of library loading, without any account, using the free package
//! of Steam's dedicated-server tools.
//! `cargo test -p steam-core -- --ignored --nocapture`

use steam_core::cache::LibraryCache;
use steam_core::library;
use steam_net::{Connection, PROTOCOL_VERSION, SteamId, cm};
use steam_proto::CMsgClientLogon;
use steam_proto::c_msg_client_license_list::License;

const ANON_DEDICATED_SERVER_PACKAGE: u32 = 17906;

#[tokio::test]
#[ignore = "talks to the live Steam network"]
async fn anonymous_library_loads() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("steam_core=debug,steam_net=info")
        .with_test_writer()
        .try_init();
    let server = cm::fetch_servers(&cm::HttpClient::new(), 0).await.unwrap().remove(0);
    let (conn, mut events) = Connection::connect(&server).await.unwrap();
    conn.logon(
        SteamId::ANONYMOUS,
        &CMsgClientLogon {
            protocol_version: Some(PROTOCOL_VERSION),
            ..Default::default()
        },
    )
    .await
    .expect("anonymous logon");

    // Anonymous logons get no license list, so ask for the free package that
    // holds Steam's dedicated-server tools directly.
    let _ = &mut events;
    let licenses = vec![License {
        package_id: Some(ANON_DEDICATED_SERVER_PACKAGE),
        ..Default::default()
    }];
    eprintln!("{} license(s)", licenses.len());

    let mut cache = LibraryCache::default();
    let changed = library::refresh(&conn, &licenses, &mut cache).await.expect("library");
    assert!(changed, "first refresh fills the cache");
    assert!(cache.change_number > 0, "PICS change number recorded");
    let apps = cache.apps();
    eprintln!("{} apps at change {}, e.g.:", apps.len(), cache.change_number);
    for app in apps.iter().take(8) {
        eprintln!("  {:>8}  {:?}  {}", app.appid, app.kind, app.name);
    }
    assert!(!apps.is_empty());
    let named = apps.iter().filter(|a| !a.name.starts_with("App ")).count();
    assert!(named * 2 > apps.len(), "most apps should have real names");

    let launchable: Vec<_> = cache.apps.iter().filter(|(_, a)| !a.launch.is_empty()).collect();
    eprintln!("{} apps with launch options, e.g.:", launchable.len());
    for (id, app) in launchable.iter().take(8) {
        for o in &app.launch {
            eprintln!("  {id:>8}  [{}] {:?} {:?}", o.oslist, o.executable, o.arguments);
        }
    }
    assert!(!launchable.is_empty(), "dedicated servers have launch options");

    // Second refresh: only what changed in the last moments, normally nothing.
    let before = cache.clone();
    let changed = library::refresh(&conn, &licenses, &mut cache)
        .await
        .expect("second refresh");
    eprintln!("second refresh changed: {changed}");
    assert_eq!(cache.apps.len(), before.apps.len());
    assert!(cache.change_number >= before.change_number);

    // Pretend the cache is older: the apps changed since then are fetched again.
    cache.change_number -= 300;
    library::refresh(&conn, &licenses, &mut cache)
        .await
        .expect("refresh from an older change number");
    assert_eq!(cache.apps.len(), before.apps.len());
    conn.disconnect();
}
