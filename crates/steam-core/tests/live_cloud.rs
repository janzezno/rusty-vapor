//! Live check of Steam Cloud downloads, signed in with the login saved in the
//! keyring. It only reads the cloud: with empty folders and no record, a
//! sync has nothing to upload or delete. Auto-Cloud files go to folders in
//! the same temporary folder, mapped by the app's rules.
//!
//! `RUSTY_VAPOR_CLOUD_APPID=<an owned app with Cloud files> cargo test -p steam-core --test live_cloud -- --ignored --nocapture`
//!
//! The game runs as Windows (Proton) unless `RUSTY_VAPOR_CLOUD_PLATFORM=linux`.

use std::time::Duration;

use steam_core::auto_cloud::{self, Places, WindowsUser};
use steam_core::cloud::{self, Ctx, Outcome, Platform, SyncState};
use steam_core::library;
use steam_net::{Connection, cm};

#[tokio::test]
#[ignore = "talks to the live Steam network with the saved login"]
async fn downloads_an_apps_cloud_files() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("steam_core=debug,steam_net=info")
        .with_test_writer()
        .try_init();
    let Ok(appid) = std::env::var("RUSTY_VAPOR_CLOUD_APPID") else {
        eprintln!("skipped: set RUSTY_VAPOR_CLOUD_APPID to an owned app with Cloud files");
        return;
    };
    let appid: u32 = appid.parse().expect("an app id");
    let saved = tokio::task::spawn_blocking(steam_auth::store::load)
        .await
        .unwrap()
        .expect("keyring")
        .expect("a login saved by rusty-vapor");

    let http = cm::HttpClient::new();
    let server = cm::fetch_servers(&http, 0).await.unwrap().remove(0);
    let (conn, _events) = Connection::connect(&server).await.unwrap();
    let logon = steam_auth::logon(
        &conn,
        &saved.account_name,
        &saved.refresh_token,
        "rusty-vapor live test",
    )
    .await
    .expect("logon");

    let platform = match std::env::var("RUSTY_VAPOR_CLOUD_PLATFORM").as_deref() {
        Ok("linux") => Platform::Linux,
        _ => Platform::Windows,
    };
    let tmp = tempfile::tempdir().unwrap();
    let info = library::app_info(&conn, appid).await.unwrap().expect("app info");
    let places = Places {
        platform,
        install_dir: tmp.path().join("game"),
        home: Some(tmp.path().join("home")),
        xdg_data: Some(tmp.path().join("home/.local/share")),
        xdg_config: Some(tmp.path().join("home/.config")),
        windows: Some(WindowsUser::in_prefix(&tmp.path().join("pfx"))),
        steamid: conn.steamid().0,
    };
    let folders = auto_cloud::parse(&info).folders(&places);
    for folder in &folders {
        eprintln!("Auto-Cloud {} -> {}", folder.cloud_prefix, folder.dir.display());
    }
    let app_dir = tmp.path().join("app");
    let ctx = Ctx {
        conn: &conn,
        http: &http,
        appid,
        app_dir: &app_dir,
        platform,
        api_files: true,
        auto_cloud: &folders,
        launching: true,
        client_id: 1,
        machine_name: "rusty-vapor live test",
        cell_id: logon.cell_id(),
    };
    let outcome = tokio::time::timeout(Duration::from_secs(300), cloud::sync(&ctx, None))
        .await
        .expect("sync in time")
        .expect("sync");
    let Outcome::Synced(report) = outcome else {
        panic!("an empty folder can't conflict: {outcome:?}");
    };
    eprintln!("{report:?}");
    assert_eq!((report.uploaded, report.deleted_cloud, report.deleted_local), (0, 0, 0));

    let record = SyncState::load_from(&app_dir.join(cloud::STATE_FILE));
    assert!(
        record.change_number > 0,
        "the record moved to the cloud's change number"
    );
    assert_eq!(record.files.len(), report.downloaded);
    for file in record.files.values() {
        eprintln!("  {:>9} bytes  {}", file.size, file.name);
        let path = match auto_cloud::locate(&folders, &file.name) {
            Some((folder, rel)) => folder.dir.join(rel),
            None => app_dir.join("remote").join(file.name.replace('\\', "/")),
        };
        let on_disk = std::fs::metadata(&path).unwrap();
        assert_eq!(on_disk.len(), file.size);
    }

    // Nothing changed since, so a second sync has nothing to do.
    let Outcome::Synced(again) = cloud::sync(&ctx, None).await.expect("second sync") else {
        panic!("second sync conflicted");
    };
    assert_eq!(again, cloud::Report::default());
}
