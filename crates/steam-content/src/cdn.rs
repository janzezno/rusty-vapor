//! Content servers (the CDN) and fetching manifests and chunks from them.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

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
/// Recheck the live setting frequently while pacing a response.
const PACE: Duration = Duration::from_millis(50);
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
    bytes_per_sec: Arc<AtomicU64>,
    /// Bytes of response bodies received so far, as served (compressed).
    received: Arc<AtomicU64>,
    rate: tokio::sync::Mutex<RateState>,
    slow_request: tokio::sync::Semaphore,
}

struct RateState {
    last: Instant,
    available: f64,
    limit: u64,
}

impl CdnClient {
    pub fn new(http: HttpClient, servers: Vec<CdnServer>) -> Self {
        assert!(!servers.is_empty(), "CdnClient needs at least one server");
        CdnClient {
            http,
            servers,
            next: AtomicUsize::new(0),
            bytes_per_sec: Arc::new(AtomicU64::new(0)),
            received: Arc::new(AtomicU64::new(0)),
            rate: tokio::sync::Mutex::new(RateState {
                last: Instant::now(),
                available: 0.0,
                limit: 0,
            }),
            slow_request: tokio::sync::Semaphore::new(1),
        }
    }

    /// Share a live bandwidth setting with the installer.
    pub fn with_bandwidth_limit(mut self, bytes_per_sec: Arc<AtomicU64>) -> Self {
        self.bytes_per_sec = bytes_per_sec;
        self
    }

    /// Count the bytes received from the servers into `received`, for the
    /// installer's download speed.
    pub fn with_received_counter(mut self, received: Arc<AtomicU64>) -> Self {
        self.received = received;
        self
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
        // At low speeds, one response at a time keeps the other CDN
        // connections from sitting idle while they wait for shared capacity.
        let limit = self.bytes_per_sec.load(Ordering::Relaxed);
        let _slow_request = if limit > 0 && limit < 1_000_000 {
            Some(self.slow_request.acquire().await.expect("semaphore is never closed"))
        } else {
            None
        };
        let response = tokio::time::timeout(REQUEST_TIMEOUT, self.http.get(url).send())
            .await
            .map_err(|_| Error::Timeout)??;
        let status = response.status();
        if !status.is_success() {
            return Err(Error::HttpStatus(status.as_u16()));
        }
        let mut response = response;
        let mut body = Vec::new();
        while let Some(chunk) = tokio::time::timeout(REQUEST_TIMEOUT, response.chunk())
            .await
            .map_err(|_| Error::Timeout)??
        {
            self.pace(chunk.len()).await;
            self.received.fetch_add(chunk.len() as u64, Ordering::Relaxed);
            body.extend_from_slice(&chunk);
        }
        Ok(Bytes::from(body))
    }

    async fn pace(&self, bytes: usize) {
        let mut remaining = bytes as f64;
        while remaining > 0.0 {
            let limit = self.bytes_per_sec.load(Ordering::Relaxed);
            if limit == 0 {
                return;
            }
            let mut rate = self.rate.lock().await;
            let now = Instant::now();
            if rate.limit != limit {
                rate.limit = limit;
                rate.available = 0.0;
                rate.last = now;
            }
            let elapsed = now.duration_since(rate.last).as_secs_f64();
            // A small burst avoids per-byte sleeps while keeping the aggregate
            // response rate close to the configured cap.
            let burst = (limit as f64 * PACE.as_secs_f64()).max(16_384.0);
            rate.available = (rate.available + elapsed * limit as f64).min(burst);
            rate.last = now;
            let permitted = remaining.min(rate.available);
            remaining -= permitted;
            rate.available -= permitted;
            drop(rate);
            if remaining > 0.0 {
                tokio::time::sleep(PACE).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn removing_limit_releases_a_waiting_chunk() {
        let limit = Arc::new(AtomicU64::new(1));
        let client = Arc::new(
            CdnClient::new(
                HttpClient::new(),
                vec![CdnServer {
                    base_url: "http://unused".into(),
                    load: 0.0,
                }],
            )
            .with_bandwidth_limit(limit.clone()),
        );
        let task = tokio::spawn(async move { client.pace(1_000).await });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!task.is_finished());
        limit.store(0, Ordering::Relaxed);
        tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap();
    }
}
