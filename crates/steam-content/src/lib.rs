//! The Steam content system: how game files get from Steam to disk.
//!
//! - [`keys`]: depot keys and manifest request codes, from the CM.
//! - [`cdn`]: content servers, and fetching manifests and chunks over HTTP.
//! - [`manifest`]: a depot version's file list. [`chunk`]: one piece of a file.
//! - [`install`]: works out what an install or update has to do, and does it.
//! - [`verify`]: checks installed files against their manifest and plans a repair.
//! - [`zip`]: unpacks the single-file zip archives Steam sends.
//!
//! Nothing here knows about app info (VDF) or the UI: the caller picks the
//! depots and manifests, this crate brings the files.

pub mod cdn;
pub mod chunk;
pub mod crypto;
pub mod install;
pub mod keys;
pub mod manifest;
pub mod verify;
pub mod zip;

pub use cdn::{CdnClient, CdnServer};
pub use crypto::DepotKey;
pub use manifest::{Chunk, FileEntry, Manifest};

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Net(#[from] steam_net::Error),
    #[error("download failed: {0}")]
    Http(#[from] reqwest::Error),
    #[error("content server answered HTTP {0}")]
    HttpStatus(u16),
    #[error("content server timed out")]
    Timeout,
    #[error("protobuf decode error: {0}")]
    Decode(#[from] prost::DecodeError),
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("bad data from Steam: {0}")]
    BadData(&'static str),
    #[error("refusing unsafe path in manifest: {0}")]
    UnsafePath(String),
    #[error("no content servers available")]
    NoServers,
    #[error("no access to depot {0}")]
    NoAccess(u32),
}
