//! Live check of Steam Cloud downloads, signed in with the login saved in the
//! keyring. It only reads the cloud: with an empty folder and no record, a
//! sync has nothing to upload or delete.
//!
//! `RUSTY_VAPOR_CLOUD_APPID=<an owned app with Cloud files> cargo test -p steam-core --test live_cloud -- --ignored --nocapture`

use std::time::Duration;

use steam_core::cloud::{self, Ctx, Outcome, Platform, SyncState};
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

    let tmp = tempfile::tempdir().unwrap();
    let ctx = Ctx {
        conn: &conn,
        http: &http,
        appid,
        app_dir: tmp.path(),
        platform: Platform::Windows,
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

    let record = SyncState::load_from(&tmp.path().join(cloud::STATE_FILE));
    assert!(
        record.change_number > 0,
        "the record moved to the cloud's change number"
    );
    assert_eq!(record.files.len(), report.downloaded);
    for file in record.files.values() {
        eprintln!("  {:>9} bytes  {}", file.size, file.name);
        let on_disk = std::fs::metadata(tmp.path().join("remote").join(file.name.replace('\\', "/"))).unwrap();
        assert_eq!(on_disk.len(), file.size);
    }

    // Nothing changed since, so a second sync has nothing to do.
    let Outcome::Synced(again) = cloud::sync(&ctx, None).await.expect("second sync") else {
        panic!("second sync conflicted");
    };
    assert_eq!(again, cloud::Report::default());
}
