//! CM server discovery through `ISteamDirectory/GetCMListForConnect`.

use serde::Deserialize;

use crate::{Error, Result};

/// HTTP client used for discovery, re-exported so callers need no direct `reqwest` dependency.
pub type HttpClient = reqwest::Client;

/// The error [`HttpClient`] requests fail with, re-exported for the same reason.
pub type HttpError = reqwest::Error;

const DIRECTORY_URL: &str = "https://api.steampowered.com/ISteamDirectory/GetCMListForConnect/v1/";

/// A CM server that accepts WebSocket connections.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CmServer {
    /// `host:port`, as given by the directory.
    pub endpoint: String,
    /// Weighted load reported by Steam; lower is better.
    pub load: u32,
}

impl CmServer {
    pub fn websocket_url(&self) -> String {
        format!("wss://{}/cmsocket/", self.endpoint)
    }
}

#[derive(Deserialize)]
struct DirectoryResponse {
    response: DirectoryBody,
}

#[derive(Deserialize)]
struct DirectoryBody {
    #[serde(default)]
    serverlist: Vec<DirectoryEntry>,
    #[serde(default)]
    success: bool,
}

#[derive(Deserialize)]
struct DirectoryEntry {
    endpoint: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    wtd_load: f64,
}

/// Fetches the WebSocket CM servers for `cell_id` (0 = let Steam choose),
/// ordered from least to most loaded.
pub async fn fetch_servers(http: &HttpClient, cell_id: u32) -> Result<Vec<CmServer>> {
    let body: DirectoryResponse = http
        .get(DIRECTORY_URL)
        .query(&[("cellid", cell_id)])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let servers = parse_servers(body.response)?;
    tracing::debug!(count = servers.len(), "fetched CM servers");
    Ok(servers)
}

fn parse_servers(body: DirectoryBody) -> Result<Vec<CmServer>> {
    if !body.success {
        return Err(Error::NoServers);
    }
    let mut servers: Vec<CmServer> = body
        .serverlist
        .into_iter()
        .filter(|e| e.kind == "websockets")
        .map(|e| CmServer {
            endpoint: e.endpoint,
            load: e.wtd_load.max(0.0) as u32,
        })
        .collect();
    if servers.is_empty() {
        return Err(Error::NoServers);
    }
    servers.sort_by_key(|s| s.load);
    Ok(servers)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_websockets_sorted_by_load() {
        let json = r#"{"response":{"serverlist":[
            {"endpoint":"a:27017","type":"netfilter","wtd_load":1},
            {"endpoint":"b:443","type":"websockets","wtd_load":50.5},
            {"endpoint":"c:443","type":"websockets","wtd_load":10}
        ],"success":true,"message":""}}"#;
        let body: DirectoryResponse = serde_json::from_str(json).unwrap();
        let servers = parse_servers(body.response).unwrap();
        let endpoints: Vec<_> = servers.iter().map(|s| s.endpoint.as_str()).collect();
        assert_eq!(endpoints, ["c:443", "b:443"]);
        assert_eq!(servers[0].websocket_url(), "wss://c:443/cmsocket/");
    }
}
