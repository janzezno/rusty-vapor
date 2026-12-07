//! Live check of the whole download path, without any account: app info →
//! depot key → content servers → manifest → chunks → a file on disk whose
//! SHA-1 matches the manifest. Uses the Steamworks SDK redistributables
//! (app 1007), which anonymous logons may download.
//! `cargo test -p steam-core --test live_download -- --ignored --nocapture`

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use sha1::{Digest, Sha1};
use steam_content::{CdnClient, Manifest, cdn, install, keys};
use steam_core::library;
use steam_core::vdf::Vdf;
use steam_net::{Connection, PROTOCOL_VERSION, SteamId, cm};
use steam_proto::CMsgClientLogon;

const APP: u32 = 1007;

#[tokio::test]
#[ignore = "talks to the live Steam network"]
async fn anonymous_download_matches_manifest() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            std::env::var("RUST_LOG").unwrap_or_else(|_| "steam_content=debug,steam_core=debug,steam_net=info".into()),
        )
        .with_test_writer()
        .try_init();
    let server = cm::fetch_servers(&cm::HttpClient::new(), 0).await.unwrap().remove(0);
    let (conn, _events) = Connection::connect(&server).await.unwrap();
    let logon = conn
        .logon(
            SteamId::ANONYMOUS,
            &CMsgClientLogon {
                protocol_version: Some(PROTOCOL_VERSION),
                ..Default::default()
            },
        )
        .await
        .expect("anonymous logon");

    let info = library::app_info(&conn, APP).await.unwrap().expect("app info for 1007");
    let depots = info.get("depots").expect("depots section");
    let (depot_id, gid) = depots
        .entries()
        .iter()
        .filter_map(|(id, depot)| Some((id.parse::<u32>().ok()?, public_gid(depot)?)))
        .inspect(|(id, gid)| eprintln!("depot {id}: public manifest {gid}"))
        .min_by_key(|&(id, _)| id)
        .expect("a depot with a public manifest");

    let key = keys::depot_key(&conn, APP, depot_id)
        .await
        .unwrap()
        .expect("anonymous access to the depot");
    let servers = cdn::servers(&conn, logon.cell_id(), APP).await.unwrap();
    eprintln!("{} content servers, first {:?}", servers.len(), servers[0]);
    let cdn = Arc::new(CdnClient::new(cdn::HttpClient::new(), servers));

    let code = keys::manifest_request_code(&conn, APP, depot_id, gid).await.unwrap();
    let raw = cdn.manifest(depot_id, gid, code).await.unwrap();
    eprintln!("manifest: {} bytes, starts {:02x?}", raw.len(), &raw[..4]);
    let manifest = Manifest::parse(&raw, Some(&key)).unwrap();
    assert_eq!((manifest.depot_id, manifest.gid), (depot_id, gid));
    eprintln!(
        "{} files, {} bytes, e.g. {:?}",
        manifest.files.len(),
        manifest.total_size(),
        manifest.files.iter().take(5).map(|f| &f.name).collect::<Vec<_>>()
    );

    // The disk copy reads back the same.
    assert_eq!(Manifest::parse(&manifest.to_bytes(), None).unwrap(), manifest);

    // Download the smallest file that spans more than one chunk if there is
    // one (else the smallest with data), and check it against the manifest.
    let pick = manifest
        .files
        .iter()
        .filter(|f| !f.is_dir() && !f.is_symlink() && f.size > 0)
        .min_by_key(|f| (f.chunks.len() < 2, f.size))
        .expect("a file with data")
        .clone();
    eprintln!(
        "downloading {:?}: {} bytes in {} chunk(s)",
        pick.name,
        pick.size,
        pick.chunks.len()
    );
    let one_file = Manifest {
        files: vec![pick.clone()],
        ..manifest.clone()
    };
    let plan = install::plan(None, &one_file, &HashSet::new()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let progress = AtomicU64::new(0);
    install::run(Some(cdn), depot_id, key, dir.path(), plan, &progress, |_| {})
        .await
        .unwrap();

    let written = std::fs::read(dir.path().join(install::safe_path(&pick.name).unwrap())).unwrap();
    assert_eq!(written.len() as u64, pick.size);
    assert_eq!(Sha1::digest(&written).as_slice(), pick.sha.as_slice(), "file SHA-1");
    conn.disconnect();
}

/// `manifests/public` is either `{ "gid" "…" … }` or, in older entries, the gid itself.
fn public_gid(depot: &Vdf) -> Option<u64> {
    let public = depot.path(&["manifests", "public"])?;
    public.get("gid").unwrap_or(public).as_str()?.parse().ok()
}
