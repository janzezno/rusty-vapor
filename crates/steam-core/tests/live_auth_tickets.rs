//! Live check of auth session tickets, signed in with the login saved in the
//! keyring: Steam sends game connect tokens, takes a ticket made from one,
//! and checks it when this same session asks it to, as a game server would.
//!
//! `RUSTY_VAPOR_AUTH_APPID=<an app with a licence on the account> cargo test -p steam-core --test live_auth_tickets -- --ignored --nocapture`
//!
//! A free game counts only once the account has its licence: Steam refuses
//! the ownership ticket otherwise. Close rusty-vapor first: a second session
//! on the same account drops the first.

use std::future::Future;
use std::time::Duration;

use game_ipc::to_game;
use steam_core::auth_tickets::AuthTickets;
use steam_core::tickets;
use steam_net::{Connection, Event, cm};
use tokio::sync::mpsc;

#[tokio::test]
#[ignore = "talks to the live Steam network with the saved login"]
async fn steam_takes_and_checks_our_ticket() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("steam_core=debug,steam_net=info")
        .with_test_writer()
        .try_init();
    let Ok(appid) = std::env::var("RUSTY_VAPOR_AUTH_APPID") else {
        eprintln!("skipped: set RUSTY_VAPOR_AUTH_APPID to an app the account has a licence for");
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
    let (conn, mut events) = Connection::connect(&server).await.unwrap();
    steam_auth::logon(
        &conn,
        &saved.account_name,
        &saved.refresh_token,
        "rusty-vapor live test",
    )
    .await
    .expect("logon");
    let steamid = conn.steamid().0;

    let auth = AuthTickets::default();
    auth.connected(&conn);
    let ownership = tickets::fetch(&conn, appid).await.expect("ownership ticket");
    let (notes_tx, mut notes) = mpsc::unbounded_channel();
    let game = auth.add_game(notes_tx);

    // Tokens come soon after logon; a ticket can't be made before.
    let made = pump(&auth, &mut events, async {
        loop {
            match auth.create(&conn, game, 1, appid, &ownership, None) {
                Ok(made) => return made,
                Err(_) => tokio::time::sleep(Duration::from_millis(200)).await,
            }
        }
    })
    .await
    .expect("a ticket within the time");
    let (ticket, confirmed) = made;
    eprintln!("made a session ticket of {} bytes", ticket.len());
    pump(&auth, &mut events, confirmed)
        .await
        .expect("Steam confirmed the ticket in time")
        .expect("the ticket was still in use");

    // Checked as a server would check it, here by the player's own session.
    assert!(auth.begin(&conn, game, appid, steamid, &ticket));
    let verdict = pump(&auth, &mut events, notes.recv())
        .await
        .expect("Steam's verdict in time")
        .unwrap();
    let to_game::Msg::AuthSessionValidated(verdict) = verdict else {
        panic!("{verdict:?}");
    };
    eprintln!("{verdict:?}");
    assert_eq!((verdict.steamid, verdict.response), (steamid, 0), "the ticket is good");
    auth.end(Some(&conn), game, steamid);

    let (web, confirmed) = pump(&auth, &mut events, async {
        auth.create(&conn, game, 2, appid, &ownership, Some("rusty-vapor-live-test"))
    })
    .await
    .unwrap()
    .expect("a web API ticket");
    assert_eq!(&web[32..36], &5u32.to_le_bytes(), "web API ticket type");
    pump(&auth, &mut events, confirmed)
        .await
        .expect("Steam confirmed the web API ticket in time")
        .expect("still in use");

    auth.remove_game(game, Some(&conn));
    conn.disconnect();
}

/// Runs `until` while handing Steam's messages to `auth`. `None` if it
/// takes more than 30 seconds.
async fn pump<T>(
    auth: &AuthTickets,
    events: &mut mpsc::UnboundedReceiver<Event>,
    until: impl Future<Output = T>,
) -> Option<T> {
    let until = tokio::time::timeout(Duration::from_secs(30), until);
    tokio::pin!(until);
    loop {
        tokio::select! {
            done = &mut until => return done.ok(),
            event = events.recv() => match event {
                Some(Event::Packet(packet)) => {
                    auth.on_packet(&packet);
                }
                Some(Event::Disconnected) | None => panic!("Steam closed the connection"),
            },
        }
    }
}
