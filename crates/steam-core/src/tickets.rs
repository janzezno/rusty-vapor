//! App ownership tickets: Steam's signed statement that an account owns an app.
//!
//! Some games ask for one at start through `ISteamAppTicket`, above all
//! those wrapped in Steam's DRM (SteamStub), and refuse to run without it.
//! When a game is started while signed in, rusty-vapor asks Steam for its
//! ticket and keeps it on disk, so the game also starts offline later, until
//! the ticket expires.
//!
//! A ticket as Steam sends it (little-endian):
//! ```text
//!  0  u32  length of everything before the signature
//!  4  u32  version
//!  8  u64  SteamID
//! 16  u32  app id
//! 20  u32  external IP
//! 24  u32  internal IP
//! 28  u32  ownership flags
//! 32  u32  issued, Unix time
//! 36  u32  expires, Unix time
//! 40  ...  licenses and DLC
//! length   RSA signature (128 bytes)
//! ```

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use steam_net::{Connection, eresult};
use steam_proto::{CMsgClientGetAppOwnershipTicket, CMsgClientGetAppOwnershipTicketResponse, EMsg};

/// How long a game's start waits for Steam to send its ticket.
const FETCH_TIMEOUT: Duration = Duration::from_secs(5);

/// What a ticket says, from its unsigned part.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ticket {
    pub steamid: u64,
    pub appid: u32,
    pub issued: u32,
    pub expires: u32,
}

/// Reads the fields of `bytes` that rusty-vapor checks. `None` if it is too
/// short or its length field doesn't fit.
pub fn parse(bytes: &[u8]) -> Option<Ticket> {
    let u32_at = |at: usize| Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    let length = u32_at(0)? as usize;
    if length < 40 || length > bytes.len() {
        return None;
    }
    Some(Ticket {
        steamid: u64::from_le_bytes(bytes.get(8..16)?.try_into().ok()?),
        appid: u32_at(16)?,
        issued: u32_at(32)?,
        expires: u32_at(36)?,
    })
}

/// Asks Steam for the account's ticket for `appid`.
pub async fn fetch(conn: &Connection, appid: u32) -> steam_net::Result<Vec<u8>> {
    let reply: CMsgClientGetAppOwnershipTicketResponse = conn
        .call(
            EMsg::ClientGetAppOwnershipTicket,
            &CMsgClientGetAppOwnershipTicket { app_id: Some(appid) },
        )
        .await?
        .decode_body()?;
    match reply.eresult() as i32 {
        eresult::OK => Ok(reply.ticket.unwrap_or_default()),
        code => Err(steam_net::Error::EResult {
            eresult: code,
            message: Some(format!("ownership ticket for {appid}")),
        }),
    }
}

/// The ticket a start of `appid` gets: a new one from Steam if `conn` is
/// given, else (or if that fails) the one kept from before. Kept tickets of
/// another account than `steamid` are not used; 0 means the account isn't known.
pub async fn for_launch(conn: Option<&Connection>, dir: &Path, appid: u32, steamid: u64) -> Option<Vec<u8>> {
    if let Some(conn) = conn {
        match tokio::time::timeout(FETCH_TIMEOUT, fetch(conn, appid)).await {
            Ok(Ok(bytes)) => {
                describe(appid, &bytes, "got");
                let (dir, keep) = (dir.to_path_buf(), bytes.clone());
                let saved = tokio::task::spawn_blocking(move || save(&dir, appid, &keep))
                    .await
                    .expect("ticket save task");
                if let Err(err) = saved {
                    tracing::warn!(appid, %err, "could not keep the ownership ticket");
                }
                return Some(bytes);
            }
            Ok(Err(err)) => tracing::warn!(appid, %err, "no ownership ticket from Steam"),
            Err(_) => tracing::warn!(appid, "Steam did not send the ownership ticket in time"),
        }
    }
    let dir = dir.to_path_buf();
    let bytes = tokio::task::spawn_blocking(move || load(&dir, appid, steamid))
        .await
        .expect("ticket load task")?;
    describe(appid, &bytes, "using the kept");
    Some(bytes)
}

/// Logs what a ticket says, so its lifetime shows in the log.
fn describe(appid: u32, bytes: &[u8], what: &str) {
    match parse(bytes) {
        Some(t) => {
            let days = (i64::from(t.expires) - i64::from(t.issued)) / 86_400;
            let expired = i64::from(t.expires) < now();
            tracing::info!(
                appid,
                size = bytes.len(),
                issued = t.issued,
                expires = t.expires,
                days,
                expired,
                "{what} ownership ticket"
            );
        }
        None => tracing::warn!(
            appid,
            size = bytes.len(),
            "{what} ownership ticket, in a form we can't read"
        ),
    }
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

fn path(dir: &Path, appid: u32) -> PathBuf {
    dir.join(format!("{appid}.bin"))
}

/// The kept ticket for `appid`, if it is readable and for `steamid` (any
/// account if 0). Expired tickets are still given: the game decides.
pub fn load(dir: &Path, appid: u32, steamid: u64) -> Option<Vec<u8>> {
    let bytes = std::fs::read(path(dir, appid)).ok()?;
    let ticket = parse(&bytes)?;
    (ticket.appid == appid && (steamid == 0 || ticket.steamid == steamid)).then_some(bytes)
}

/// Keeps `bytes` as the ticket for `appid`, readable only by the user.
pub fn save(dir: &Path, appid: u32, bytes: &[u8]) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!("{appid}.tmp"));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    std::io::Write::write_all(&mut options.open(&tmp)?, bytes)?;
    std::fs::rename(tmp, path(dir, appid))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A ticket of the shape Steam sends, with a dummy signature.
    pub(crate) fn ticket(steamid: u64, appid: u32) -> Vec<u8> {
        let mut t = Vec::new();
        t.extend_from_slice(&0u32.to_le_bytes()); // length, set below
        t.extend_from_slice(&4u32.to_le_bytes());
        t.extend_from_slice(&steamid.to_le_bytes());
        t.extend_from_slice(&appid.to_le_bytes());
        t.extend_from_slice(&[0; 12]); // IPs, flags
        t.extend_from_slice(&1_000u32.to_le_bytes());
        t.extend_from_slice(&(1_000 + 21 * 86_400u32).to_le_bytes());
        t.extend_from_slice(&[0; 6]); // no licenses, no DLC, reserved
        let length = t.len() as u32;
        t[0..4].copy_from_slice(&length.to_le_bytes());
        t.extend_from_slice(&[0xAB; 128]);
        t
    }

    #[test]
    fn reads_the_unsigned_part() {
        let t = parse(&ticket(76561197960287930, 503560)).unwrap();
        assert_eq!((t.steamid, t.appid, t.issued), (76561197960287930, 503560, 1_000));
        assert_eq!(t.expires - t.issued, 21 * 86_400);
        assert_eq!(parse(&[1, 2, 3]), None);
        let mut lying = ticket(1, 2);
        lying[0..4].copy_from_slice(&10_000u32.to_le_bytes());
        assert_eq!(parse(&lying), None);
    }

    #[test]
    fn keeps_tickets_per_app_and_account() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("tickets");
        assert_eq!(load(&dir, 10, 0), None);
        let bytes = ticket(7, 10);
        save(&dir, 10, &bytes).unwrap();
        assert_eq!(load(&dir, 10, 7).as_deref(), Some(&bytes[..]));
        assert_eq!(
            load(&dir, 10, 0).as_deref(),
            Some(&bytes[..]),
            "account not known offline"
        );
        assert_eq!(load(&dir, 10, 8), None, "another account's ticket");
        // A ticket filed under the wrong app isn't handed out.
        save(&dir, 11, &bytes).unwrap();
        assert_eq!(load(&dir, 11, 7), None);
    }

    #[tokio::test]
    async fn offline_starts_use_the_kept_ticket() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(for_launch(None, tmp.path(), 10, 7).await, None);
        save(tmp.path(), 10, &ticket(7, 10)).unwrap();
        assert_eq!(for_launch(None, tmp.path(), 10, 7).await, Some(ticket(7, 10)));
    }
}
