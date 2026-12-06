//! What the CM hands out before a download: depot keys and manifest request codes.

use steam_net::{Connection, eresult};
use steam_proto::{
    CContentServerDirectoryGetManifestRequestCodeRequest, CContentServerDirectoryGetManifestRequestCodeResponse,
    CMsgClientGetDepotDecryptionKey, CMsgClientGetDepotDecryptionKeyResponse, EMsg,
};

use crate::crypto::DepotKey;
use crate::{Error, Result};

const ACCESS_DENIED: i32 = 15;

/// The AES key of `depot`, or `None` if the account doesn't own it.
pub async fn depot_key(conn: &Connection, app_id: u32, depot_id: u32) -> Result<Option<DepotKey>> {
    let reply: CMsgClientGetDepotDecryptionKeyResponse = conn
        .call(
            EMsg::ClientGetDepotDecryptionKey,
            &CMsgClientGetDepotDecryptionKey {
                depot_id: Some(depot_id),
                app_id: Some(app_id),
            },
        )
        .await?
        .decode_body()?;
    match reply.eresult() {
        eresult::OK => DepotKey::try_from(reply.depot_encryption_key())
            .map(Some)
            .map_err(|_| Error::BadData("depot key is not 32 bytes")),
        ACCESS_DENIED => Ok(None),
        code => Err(steam_net::Error::EResult {
            eresult: code,
            message: Some(format!("depot key for {depot_id}")),
        }
        .into()),
    }
}

/// The short-lived code the CDN wants in a manifest URL.
pub async fn manifest_request_code(conn: &Connection, app_id: u32, depot_id: u32, manifest_id: u64) -> Result<u64> {
    let reply: CContentServerDirectoryGetManifestRequestCodeResponse = conn
        .call_service(
            "ContentServerDirectory.GetManifestRequestCode#1",
            &CContentServerDirectoryGetManifestRequestCodeRequest {
                app_id: Some(app_id),
                depot_id: Some(depot_id),
                manifest_id: Some(manifest_id),
                app_branch: Some("public".into()),
                branch_password_hash: None,
            },
        )
        .await?;
    match reply.manifest_request_code() {
        0 => Err(Error::NoAccess(depot_id)),
        code => Ok(code),
    }
}
