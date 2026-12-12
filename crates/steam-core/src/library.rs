//! Turns the account's licenses into a list of owned apps with names.
//!
//! licenses → package info (binary VDF, lists app ids)
//!          → app access tokens → app info (text VDF, has name and type).
//!
//! Results go into a [`LibraryCache`]. With a filled cache, PICS change
//! numbers tell which packages and apps changed, and only those are fetched.

use std::collections::{BTreeSet, HashMap};

use steam_net::{Connection, Packet};
use steam_proto::c_msg_client_license_list::License;
use steam_proto::c_msg_client_pics_product_info_request::{AppInfo, PackageInfo};
use steam_proto::{
    CMsgClientPicsAccessTokenRequest, CMsgClientPicsAccessTokenResponse, CMsgClientPicsChangesSinceRequest,
    CMsgClientPicsChangesSinceResponse, CMsgClientPicsProductInfoRequest, CMsgClientPicsProductInfoResponse, EMsg,
};

use crate::cache::{CachedApp, CachedPackage, LibraryCache};
use crate::vdf::{self, Vdf};

/// Apps per product-info request, to keep each reply a reasonable size.
const APP_BATCH: usize = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AppKind {
    Game,
    Application,
    Tool,
    Demo,
    Dlc,
    Other,
}

impl AppKind {
    fn parse(kind: &str) -> Self {
        match kind.to_ascii_lowercase().as_str() {
            "game" => AppKind::Game,
            "application" => AppKind::Application,
            "tool" => AppKind::Tool,
            "demo" => AppKind::Demo,
            "dlc" => AppKind::Dlc,
            _ => AppKind::Other,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnedApp {
    pub appid: u32,
    pub name: String,
    pub kind: AppKind,
    /// Every launch option; see [`crate::launch::for_platform`].
    pub launch: Vec<crate::launch::LaunchOption>,
    /// The Steam Linux Runtime the native Linux build runs inside, if any.
    pub linux_runtime: Option<String>,
    /// For DLC and demos, the game it belongs to.
    pub parent: Option<u32>,
    /// Where its pictures are on Steam's CDN.
    pub art: crate::art::AppArt,
    /// Its Auto-Cloud rules; empty for none.
    pub auto_cloud: crate::auto_cloud::AutoCloud,
}

/// Brings `cache` up to date with `licenses`, fetching only what changed.
///
/// Returns whether the list of owned apps changed. The cache's change number
/// moves forward only once everything was fetched, so after an error the next
/// call picks up the same changes again.
pub async fn refresh(conn: &Connection, licenses: &[License], cache: &mut LibraryCache) -> steam_net::Result<bool> {
    let tokens: HashMap<u32, Option<u64>> = licenses
        .iter()
        .filter_map(|l| Some((l.package_id?, l.access_token)))
        .collect();
    let licensed: BTreeSet<u32> = tokens.keys().copied().collect();
    let before = (cache.packages.len(), cache.apps.len());

    // Asked first, so that changes made while we fetch are picked up next time.
    let (current_change_number, changes) = changes_since(conn, cache).await?;

    let packages = packages_to_fetch(cache, &licensed, &changes);
    if !packages.is_empty() {
        let request = CMsgClientPicsProductInfoRequest {
            packages: packages
                .iter()
                .map(|&id| PackageInfo {
                    packageid: Some(id),
                    access_token: tokens.get(&id).copied().flatten(),
                })
                .collect(),
            ..Default::default()
        };
        for reply in product_info(conn, request).await? {
            for package in &reply.packages {
                if let Some(appids) = apps_in_package(package.buffer()) {
                    let entry = CachedPackage {
                        change_number: package.change_number(),
                        appids,
                    };
                    cache.packages.insert(package.packageid(), entry);
                }
            }
        }
    }
    cache.packages.retain(|id, _| licensed.contains(id));

    let owned: BTreeSet<u32> = cache.packages.values().flat_map(|p| p.appids.iter().copied()).collect();
    cache.apps.retain(|id, _| owned.contains(id));
    tracing::info!(packages = licensed.len(), apps = owned.len(), "resolved licenses");

    let apps = apps_to_fetch(cache, &owned, &changes);
    let fetched = fetch_apps(conn, &apps, cache).await?;
    tracing::info!(
        fetched_packages = packages.len(),
        fetched_apps = apps.len(),
        missing = apps.len().saturating_sub(fetched),
        "library refreshed"
    );

    cache.change_number = current_change_number;
    Ok(fetched > 0 || before != (cache.packages.len(), cache.apps.len()))
}

/// What changed since the cache was last brought up to date.
#[derive(Debug, Default)]
struct Changes {
    all_packages: bool,
    all_apps: bool,
    /// id → change number of the latest change.
    packages: HashMap<u32, u32>,
    apps: HashMap<u32, u32>,
}

/// Returns the current PICS change number and the changes since the cache's.
async fn changes_since(conn: &Connection, cache: &LibraryCache) -> steam_net::Result<(u32, Changes)> {
    // An empty cache fetches everything anyway: only the current number matters.
    let want_changes = cache.change_number > 0 && !cache.is_empty();
    let reply: CMsgClientPicsChangesSinceResponse = conn
        .call(
            EMsg::ClientPICSChangesSinceRequest,
            &CMsgClientPicsChangesSinceRequest {
                since_change_number: Some(if want_changes { cache.change_number } else { 0 }),
                send_app_info_changes: Some(want_changes),
                send_package_info_changes: Some(want_changes),
                num_app_info_cached: Some(cache.apps.len() as u32),
                num_package_info_cached: Some(cache.packages.len() as u32),
            },
        )
        .await?
        .decode_body()?;

    let full = reply.force_full_update();
    let changes = Changes {
        all_packages: want_changes && (full || reply.force_full_package_update()),
        all_apps: want_changes && (full || reply.force_full_app_update()),
        packages: reply
            .package_changes
            .iter()
            .map(|c| (c.packageid(), c.change_number()))
            .collect(),
        apps: reply
            .app_changes
            .iter()
            .map(|c| (c.appid(), c.change_number()))
            .collect(),
    };
    tracing::debug!(
        since = cache.change_number,
        current = reply.current_change_number(),
        package_changes = changes.packages.len(),
        app_changes = changes.apps.len(),
        all_packages = changes.all_packages,
        all_apps = changes.all_apps,
        "PICS changes"
    );
    Ok((reply.current_change_number(), changes))
}

/// Licensed packages that are new to the cache or changed since.
fn packages_to_fetch(cache: &LibraryCache, licensed: &BTreeSet<u32>, changes: &Changes) -> Vec<u32> {
    licensed
        .iter()
        .copied()
        .filter(|id| match cache.packages.get(id) {
            None => true,
            Some(cached) => changes.all_packages || is_newer(changes.packages.get(id), cached.change_number),
        })
        .collect()
}

/// Owned apps that are new to the cache or changed since.
fn apps_to_fetch(cache: &LibraryCache, owned: &BTreeSet<u32>, changes: &Changes) -> Vec<u32> {
    owned
        .iter()
        .copied()
        .filter(|id| match cache.apps.get(id) {
            None => true,
            Some(cached) => changes.all_apps || is_newer(changes.apps.get(id), cached.change_number),
        })
        .collect()
}

fn is_newer(change: Option<&u32>, cached: u32) -> bool {
    change.is_some_and(|&change| change > cached)
}

/// Fetches app info for `appids` into the cache. Returns how many it got.
async fn fetch_apps(conn: &Connection, appids: &[u32], cache: &mut LibraryCache) -> steam_net::Result<usize> {
    let mut fetched = 0;
    // Why apps came back without usable info, for the log.
    let (mut no_token, mut unknown, mut empty) = (0usize, 0usize, 0usize);
    for batch in appids.chunks(APP_BATCH) {
        let request = apps_request(batch, &access_tokens(conn, batch).await?);
        for reply in product_info(conn, request).await? {
            unknown += reply.unknown_appids.len();
            for app in &reply.apps {
                if let Some(entry) = parse_app(app.appid(), app.change_number(), app.buffer()) {
                    cache.apps.insert(app.appid(), entry);
                    fetched += 1;
                } else if app.missing_token() {
                    no_token += 1;
                } else {
                    empty += 1;
                }
            }
        }
    }
    if no_token + unknown + empty > 0 {
        tracing::warn!(no_token, unknown, empty, "apps without usable info");
    }
    Ok(fetched)
}

/// The full app info of `appid` (the text VDF under `"appinfo"`), or `None`
/// if Steam has none to give this account.
pub async fn app_info(conn: &Connection, appid: u32) -> steam_net::Result<Option<Vdf>> {
    Ok(app_infos(conn, &[appid]).await?.remove(&appid))
}

/// The full app info of each of `appids` that Steam has info on.
pub async fn app_infos(conn: &Connection, appids: &[u32]) -> steam_net::Result<HashMap<u32, Vdf>> {
    let mut found = HashMap::new();
    for batch in appids.chunks(APP_BATCH) {
        let request = apps_request(batch, &access_tokens(conn, batch).await?);
        for reply in product_info(conn, request).await? {
            for app in reply.apps.iter().filter(|a| !a.buffer().is_empty()) {
                let text = String::from_utf8_lossy(app.buffer());
                match vdf::parse_text(&text) {
                    Ok((_, root)) => {
                        found.insert(app.appid(), root);
                    }
                    Err(err) => tracing::warn!(appid = app.appid(), %err, "bad app info"),
                }
            }
        }
    }
    Ok(found)
}

/// Access tokens for the apps that need one to see their info.
async fn access_tokens(conn: &Connection, appids: &[u32]) -> steam_net::Result<HashMap<u32, u64>> {
    let reply: CMsgClientPicsAccessTokenResponse = conn
        .call(
            EMsg::ClientPICSAccessTokenRequest,
            &CMsgClientPicsAccessTokenRequest {
                appids: appids.to_vec(),
                ..Default::default()
            },
        )
        .await?
        .decode_body()?;
    Ok(reply
        .app_access_tokens
        .iter()
        .filter_map(|t| Some((t.appid(), t.access_token?)))
        .collect())
}

fn apps_request(appids: &[u32], tokens: &HashMap<u32, u64>) -> CMsgClientPicsProductInfoRequest {
    CMsgClientPicsProductInfoRequest {
        apps: appids
            .iter()
            .map(|&appid| AppInfo {
                appid: Some(appid),
                access_token: tokens.get(&appid).copied(),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    }
}

async fn product_info(
    conn: &Connection,
    request: CMsgClientPicsProductInfoRequest,
) -> steam_net::Result<Vec<CMsgClientPicsProductInfoResponse>> {
    let is_last = |p: &Packet| {
        !p.decode_body::<CMsgClientPicsProductInfoResponse>()
            .map(|r| r.response_pending())
            .unwrap_or(false)
    };
    conn.call_many(EMsg::ClientPICSProductInfoRequest, &request, is_last)
        .await?
        .iter()
        .map(Packet::decode_body)
        .collect()
}

/// App ids listed in a package-info buffer: a 4-byte prefix, then binary VDF.
/// `None` if the buffer is missing or unreadable.
fn apps_in_package(buffer: &[u8]) -> Option<Vec<u32>> {
    let kv = buffer.get(4..).filter(|kv| !kv.is_empty())?;
    match vdf::parse_binary(kv) {
        Ok((_, root)) => Some(
            root.get("appids")
                .map(|ids| {
                    ids.entries()
                        .iter()
                        .filter_map(|(_, v)| v.as_i64())
                        .map(|id| id as u32)
                        .collect()
                })
                .unwrap_or_default(),
        ),
        Err(err) => {
            tracing::warn!(%err, "bad package info");
            None
        }
    }
}

/// Reads name, type and launch options from an app-info buffer (text VDF ending in a NUL).
fn parse_app(appid: u32, change_number: u32, buffer: &[u8]) -> Option<CachedApp> {
    if buffer.is_empty() {
        return None;
    }
    let text = String::from_utf8_lossy(buffer);
    let (_, root) = vdf::parse_text(&text)
        .inspect_err(|err| tracing::warn!(appid, %err, "bad app info"))
        .ok()?;
    let common = root.get("common");
    let name = common
        .and_then(|c| c.get("name"))
        .and_then(Vdf::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| format!("App {appid}"));
    let kind = common
        .and_then(|c| c.get("type"))
        .and_then(Vdf::as_str)
        .map(AppKind::parse)
        .unwrap_or(AppKind::Other);
    // DLC and newer demos name their game in `common/parent`; older demos
    // only in `extended/demoofappid`.
    let app_id = |v: &Vdf| v.as_i64().and_then(|p| u32::try_from(p).ok()).filter(|&p| p != 0);
    let parent = common
        .and_then(|c| c.get("parent"))
        .and_then(app_id)
        .or_else(|| root.get("extended").and_then(|e| e.get("demoofappid")).and_then(app_id));
    Some(CachedApp {
        change_number,
        name,
        kind,
        launch: crate::launch::parse(&root),
        linux_runtime: crate::launch::linux_runtime(&root),
        parent,
        art: crate::art::parse(common),
        auto_cloud: crate::auto_cloud::parse(&root),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_info_text() {
        let buf = b"\"appinfo\"\n{\n\"appid\" \"10\"\n\"common\"\n{\n\"name\" \"Example\"\n\"type\" \"game\"\n}\n}\n\0";
        let app = parse_app(10, 3, buf).unwrap();
        assert_eq!(
            app,
            CachedApp {
                change_number: 3,
                name: "Example".into(),
                kind: AppKind::Game,
                launch: vec![],
                linux_runtime: None,
                parent: None,
                art: Default::default(),
                auto_cloud: Default::default(),
            }
        );
        assert_eq!(parse_app(10, 3, b""), None);

        let dlc = b"\"appinfo\"\n{\n\"common\"\n{\n\"name\" \"Extra\"\n\"type\" \"DLC\"\n\"parent\" \"10\"\n}\n}\n\0";
        let app = parse_app(11, 1, dlc).unwrap();
        assert_eq!((app.kind, app.parent), (AppKind::Dlc, Some(10)));

        let demo = br#""appinfo" { "common" { "name" "Try" "type" "Demo" } "extended" { "demoofappid" "10" } }"#;
        let app = parse_app(12, 1, demo).unwrap();
        assert_eq!((app.kind, app.parent), (AppKind::Demo, Some(10)));
    }

    #[test]
    fn app_info_launch_options() {
        let buf = br#""appinfo" { "common" { "name" "X" } "config" { "launch" { "0" { "executable" "x.exe" } } } }"#;
        let app = parse_app(10, 3, buf).unwrap();
        assert_eq!(app.launch.len(), 1);
        assert_eq!(app.launch[0].executable, "x.exe");
    }

    #[test]
    fn app_without_common_section() {
        let app = parse_app(7, 0, b"\"appinfo\" { \"appid\" \"7\" }").unwrap();
        assert_eq!(app.name, "App 7");
        assert_eq!(app.kind, AppKind::Other);
    }

    #[test]
    fn package_buffer_skips_prefix() {
        // prefix + "0" { "appids" { "0" int 5 } }
        let mut b = vec![1, 0, 0, 0, 0x00, b'0', 0, 0x00];
        b.extend_from_slice(b"appids\0");
        b.extend_from_slice(&[0x02, b'0', 0]);
        b.extend_from_slice(&5i32.to_le_bytes());
        b.extend_from_slice(&[0x08, 0x08, 0x08]);
        assert_eq!(apps_in_package(&b), Some(vec![5]));
        assert_eq!(apps_in_package(&[1, 2]), None);
        assert_eq!(apps_in_package(&[1, 2, 3, 4]), None);
    }

    fn cached(packages: &[(u32, u32, &[u32])], apps: &[(u32, u32)]) -> LibraryCache {
        LibraryCache {
            change_number: 100,
            packages: packages
                .iter()
                .map(|&(id, change_number, appids)| {
                    (
                        id,
                        CachedPackage {
                            change_number,
                            appids: appids.to_vec(),
                        },
                    )
                })
                .collect(),
            apps: apps
                .iter()
                .map(|&(id, change_number)| {
                    (
                        id,
                        CachedApp {
                            change_number,
                            name: format!("App {id}"),
                            kind: AppKind::Game,
                            launch: vec![],
                            linux_runtime: None,
                            parent: None,
                            art: Default::default(),
                            auto_cloud: Default::default(),
                        },
                    )
                })
                .collect(),
        }
    }

    fn set(ids: &[u32]) -> BTreeSet<u32> {
        ids.iter().copied().collect()
    }

    #[test]
    fn empty_cache_fetches_everything() {
        let cache = LibraryCache::default();
        let changes = Changes::default();
        assert_eq!(packages_to_fetch(&cache, &set(&[1, 2]), &changes), [1, 2]);
        assert_eq!(apps_to_fetch(&cache, &set(&[10, 20]), &changes), [10, 20]);
    }

    #[test]
    fn up_to_date_cache_fetches_nothing() {
        let cache = cached(&[(1, 50, &[10, 20])], &[(10, 50), (20, 60)]);
        let changes = Changes::default();
        assert!(packages_to_fetch(&cache, &set(&[1]), &changes).is_empty());
        assert!(apps_to_fetch(&cache, &set(&[10, 20]), &changes).is_empty());
    }

    #[test]
    fn fetches_new_and_changed_only() {
        let cache = cached(&[(1, 50, &[10]), (2, 50, &[20])], &[(10, 50), (20, 60)]);
        let changes = Changes {
            // Package 2 changed; package 1's change is one we already have.
            packages: HashMap::from([(1, 50), (2, 120), (99, 130)]),
            apps: HashMap::from([(10, 110), (20, 60), (77, 140)]),
            ..Default::default()
        };
        // Package 3 is a new license.
        assert_eq!(packages_to_fetch(&cache, &set(&[1, 2, 3]), &changes), [2, 3]);
        // App 30 is new; app 77 changed but is not owned.
        assert_eq!(apps_to_fetch(&cache, &set(&[10, 20, 30]), &changes), [10, 30]);
    }

    #[test]
    fn forced_full_update() {
        let cache = cached(&[(1, 50, &[10])], &[(10, 50)]);
        let packages_only = Changes {
            all_packages: true,
            ..Default::default()
        };
        assert_eq!(packages_to_fetch(&cache, &set(&[1]), &packages_only), [1]);
        assert!(apps_to_fetch(&cache, &set(&[10]), &packages_only).is_empty());

        let apps_only = Changes {
            all_apps: true,
            ..Default::default()
        };
        assert!(packages_to_fetch(&cache, &set(&[1]), &apps_only).is_empty());
        assert_eq!(apps_to_fetch(&cache, &set(&[10]), &apps_only), [10]);
    }

    /// Large public app-info entries arrive whole and parse.
    /// `cargo test -p steam-core --lib -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "talks to the live Steam network"]
    async fn large_app_info() {
        use steam_net::{PROTOCOL_VERSION, SteamId, cm};
        use steam_proto::CMsgClientLogon;

        let _ = tracing_subscriber::fmt()
            .with_env_filter("steam_core=debug")
            .with_test_writer()
            .try_init();
        let server = cm::fetch_servers(&cm::HttpClient::new(), 0).await.unwrap().remove(0);
        let (conn, _events) = Connection::connect(&server).await.unwrap();
        conn.logon(
            SteamId::ANONYMOUS,
            &CMsgClientLogon {
                protocol_version: Some(PROTOCOL_VERSION),
                ..Default::default()
            },
        )
        .await
        .expect("anonymous logon");

        // Dota 2, Counter-Strike 2, Team Fortress 2: large public entries.
        let appids = [570, 730, 440];
        let mut cache = LibraryCache::default();
        let fetched = fetch_apps(&conn, &appids, &mut cache).await.unwrap();
        for id in appids {
            eprintln!("{id}: {:?}", cache.apps.get(&id));
        }
        assert_eq!(fetched, appids.len());
        assert!(
            cache
                .apps
                .values()
                .all(|a| a.kind == AppKind::Game && !a.name.starts_with("App "))
        );
        conn.disconnect();
    }
}
