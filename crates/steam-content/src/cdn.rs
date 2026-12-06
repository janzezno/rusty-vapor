//! Content servers (the CDN) and fetching manifests and chunks from them.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use steam_net::Connection;
use steam_proto::{
    CContentServerDirectoryGetServersForSteamPipeRequest, CContentServerDirectoryGetServersForSteamPipeResponse,
};

use crate::manifest::Chunk;
use crate::{Error, Result};

/// HTTP client for the CDN. Cheap to clone; clones share connections.
pub type HttpClient = reqwest::Client;

/// How often one request is tried, moving to the next server each time.
const ATTEMPTS: usize = 5;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// Requests are spread over this many of the least loaded servers.
const SPREAD: usize = 4;

#[derive(Debug, Clone, PartialEq)]
pub struct CdnServer {
    /// `https://host` (or `http://` when the server has no TLS).
    pub base_url: String,
    pub load: f32,
}

/// Asks Steam for content servers near `cell_id`, least loaded first.
/// Servers limited to other apps are left out.
pub async fn servers(conn: &Connection, cell_id: u32, app_id: u32) -> Result<Vec<CdnServer>> {
    let reply: CContentServerDirectoryGetServersForSteamPipeResponse = conn
        .call_service(
            "ContentServerDirectory.GetServersForSteamPipe#1",
            &CContentServerDirectoryGetServersForSteamPipeRequest {
                cell_id: Some(cell_id),
                max_servers: Some(20),
                ..Default::default()
            },
        )
        .await?;
    let mut servers: Vec<CdnServer> = reply
        .servers
        .iter()
        .filter(|s| matches!(s.r#type(), "CDN" | "SteamCache"))
        .filter(|s| !s.steam_china_only())
        .filter(|s| s.allowed_app_ids.is_empty() || s.allowed_app_ids.contains(&app_id))
        .filter_map(|s| {
            let host = s.vhost.as_deref().filter(|h| !h.is_empty()).or(s.host.as_deref())?;
            let scheme = if s.https_support() == "unavailable" {
                "http"
            } else {
                "https"
            };
            Some(CdnServer {
                base_url: format!("{scheme}://{host}"),
                load: s.weighted_load(),
            })
        })
        .collect();
    servers.sort_by(|a, b| a.load.total_cmp(&b.load));
    servers.dedup_by(|a, b| a.base_url == b.base_url);
    tracing::debug!(count = servers.len(), first = ?servers.first(), "content servers");
    if servers.is_empty() {
        return Err(Error::NoServers);
    }
    Ok(servers)
}

/// Downloads from a set of content servers, retrying on the next one when a
/// request fails.
pub struct CdnClient {
    http: HttpClient,
    servers: Vec<CdnServer>,
    next: AtomicUsize,
}

impl CdnClient {
    pub fn new(http: HttpClient, servers: Vec<CdnServer>) -> Self {
        assert!(!servers.is_empty(), "CdnClient needs at least one server");
        CdnClient {
            http,
            servers,
            next: AtomicUsize::new(0),
        }
    }

    /// A manifest, as served (zipped). `request_code` comes from
    /// [`manifest_request_code`](crate::keys::manifest_request_code).
    pub async fn manifest(&self, depot_id: u32, manifest_id: u64, request_code: u64) -> Result<Bytes> {
        self.get(&format!("/depot/{depot_id}/manifest/{manifest_id}/5/{request_code}"))
            .await
    }

    /// A chunk, as served (encrypted and compressed): see [`crate::chunk::decode`].
    pub async fn chunk(&self, depot_id: u32, chunk: &Chunk) -> Result<Bytes> {
        self.get(&format!("/depot/{depot_id}/chunk/{}", chunk.id_hex())).await
    }

    async fn get(&self, path: &str) -> Result<Bytes> {
        let spread = self.servers.len().min(SPREAD);
        let start = self.next.fetch_add(1, Ordering::Relaxed) % spread;
        let mut last_error = Error::NoServers;
        for attempt in 0..ATTEMPTS {
            if attempt > 0 {
                // 0.25 s, 0.5 s, 1 s, 2 s.
                tokio::time::sleep(Duration::from_millis(250 << (attempt - 1))).await;
            }
            let server = &self.servers[(start + attempt) % self.servers.len()];
            let url = format!("{}{path}", server.base_url);
            match self.fetch(&url).await {
                Ok(body) => return Ok(body),
                Err(err) => {
                    tracing::debug!(%url, %err, attempt, "CDN request failed");
                    last_error = err;
                }
            }
        }
        Err(last_error)
    }

    async fn fetch(&self, url: &str) -> Result<Bytes> {
        let response = self.http.get(url).timeout(REQUEST_TIMEOUT).send().await?;
        let status = response.status();
        if !status.is_success() {
            return Err(Error::HttpStatus(status.as_u16()));
        }
        Ok(response.bytes().await?)
    }
}
