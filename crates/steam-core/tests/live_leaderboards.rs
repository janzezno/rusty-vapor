//! Live check of leaderboards, signed in with the login saved in the
//! keyring: finds a leaderboard, reads its top entries and the friends'
//! entries, and gets the names of the top players. It uploads no score.
//!
//! `cargo test -p steam-core --test live_leaderboards -- --ignored --nocapture`
//!
//! By default it reads "Feet Traveled" of Spacewar (480), Valve's free test
//! app; `RUSTY_VAPOR_LB_APPID` and `RUSTY_VAPOR_LB_NAME` pick another. Close
//! rusty-vapor first: a second session on the same account drops the first.

use std::sync::Arc;
use std::time::Duration;

use game_ipc::{DownloadEntries, FindLeaderboard, RESULT_OK};
use steam_core::leaderboards;
use steam_core::personas::PersonaNames;
use steam_net::{Connection, Event, cm};

#[tokio::test]
#[ignore = "talks to the live Steam network with the saved login"]
async fn finds_a_leaderboard_and_reads_it() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("steam_core=debug,steam_net=info")
        .with_test_writer()
        .try_init();
    let appid: u32 = std::env::var("RUSTY_VAPOR_LB_APPID").map_or(480, |id| id.parse().expect("an app id"));
    let name = std::env::var("RUSTY_VAPOR_LB_NAME").unwrap_or_else(|_| "Feet Traveled".into());
    let saved = tokio::task::spawn_blocking(steam_auth::store::load)
        .await
        .unwrap()
        .expect("keyring")
        .expect("a login saved by rusty-vapor");

    let http = cm::HttpClient::new();
    let server = cm::fetch_servers(&http, 0).await.unwrap().remove(0);
    let (conn, mut events) = Connection::connect(&server).await.unwrap();
    steam_auth::logon(
        &conn,
        &saved.account_name,
        &saved.refresh_token,
        "rusty-vapor live test",
    )
    .await
    .expect("logon");
    // As the client does: every packet goes past the names.
    let personas = Arc::new(PersonaNames::default());
    let names = personas.clone();
    tokio::spawn(async move {
        while let Some(Event::Packet(packet)) = events.recv().await {
            names.on_packet(&packet);
        }
    });

    let missing = FindLeaderboard {
        call: 1,
        name: "rusty-vapor: no such leaderboard".into(),
        ..FindLeaderboard::default()
    };
    let got = leaderboards::find(&conn, appid, &missing).await.expect("an answer");
    eprintln!("missing leaderboard: EResult {}", got.eresult);
    assert_ne!(got.eresult, RESULT_OK, "found a leaderboard that shouldn't exist");

    let find = FindLeaderboard {
        call: 2,
        name: name.clone(),
        ..FindLeaderboard::default()
    };
    let board = leaderboards::find(&conn, appid, &find).await.expect("an answer");
    eprintln!("{board:?}");
    assert_eq!(board.eresult, RESULT_OK, "{name} of app {appid}");
    assert_ne!(board.id, 0);
    assert_eq!(board.name, name);

    let top = DownloadEntries {
        call: 3,
        leaderboard: board.id,
        request: 0,
        start: 1,
        end: 10,
        steamids: vec![],
    };
    let got = leaderboards::entries(&conn, appid, &top).await.expect("an answer");
    eprintln!(
        "top: EResult {}, {} of {} entries",
        got.eresult,
        got.entries.len(),
        got.entry_count
    );
    for e in &got.entries {
        eprintln!("  #{} score {} details {:?}", e.rank, e.score, e.details);
    }
    assert_eq!(got.eresult, RESULT_OK);
    assert!(got.entries.len() <= 10);
    assert!(got.entries.windows(2).all(|w| w[0].rank < w[1].rank), "in rank order");
    if board.entry_count > 0 {
        assert!(!got.entries.is_empty());
    }

    let ids: Vec<u64> = got.entries.iter().map(|e| e.steamid).collect();
    let named = personas.names(&conn, &ids, Duration::from_secs(5)).await;
    eprintln!("names: {} of {} top players", named.len(), ids.len());
    assert!(
        !ids.is_empty() && !named.is_empty(),
        "Steam named none of the top players"
    );
    let again = personas.names(&conn, &ids, Duration::ZERO).await;
    assert!(named.iter().all(|p| again.contains(p)), "kept for the next download");

    let friends = DownloadEntries {
        call: 4,
        request: 2,
        start: 0,
        end: 0,
        ..top
    };
    let got = leaderboards::entries(&conn, appid, &friends).await.expect("an answer");
    eprintln!("friends: EResult {}, {} entries", got.eresult, got.entries.len());
    assert_eq!(got.eresult, RESULT_OK);
}
