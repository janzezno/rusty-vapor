//! The layout of an auth session ticket, as games pass them to each other.
//!
//! All numbers are little-endian:
//! ```text
//!  0  u32  game connect token length (20)
//!  4       game connect token: u64 token, u64 SteamID, u32 when Steam made it
//! 24  u32  session header length (24)
//! 28       session header: u32 1, u32 ticket type, u32 external IP,
//!          u32 internal IP, u32 ms since connecting, u32 connection count
//! 52  u32  ownership ticket length
//! 56       ownership ticket, with its signature
//! ```
//! The part up to the ownership ticket is what the client reports to Steam
//! as being in use. Web API tickets may carry padding after the ownership
//! ticket. The offsets are those of a 20-byte token, which is all Steam hands
//! out; [`parse`] goes by the length fields.

/// The ticket type in the session header of a ticket for a game server or peer.
pub const TYPE_SESSION: u32 = 2;
/// The ticket type in the session header of a ticket for a web service.
pub const TYPE_WEB_API: u32 = 5;
/// The size of the session header.
pub const SESSION_HEADER_LEN: usize = 24;

/// What a ticket says, as far as the client checks it. Steam checks the rest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionTicket {
    /// The length of the part reported to Steam: token and session header,
    /// with their length fields.
    pub auth_len: usize,
    /// The player, from the ownership ticket.
    pub steamid: u64,
    /// The game, from the ownership ticket.
    pub appid: u32,
    /// When the ownership ticket stops being good, Unix time.
    pub expires: u32,
}

/// Reads `bytes` as a session ticket. `None` if a length field points past
/// the end, or the token or ownership ticket is too short to hold its fields.
pub fn parse(bytes: &[u8]) -> Option<SessionTicket> {
    let u32_at = |at: usize| Some(u32::from_le_bytes(bytes.get(at..at.checked_add(4)?)?.try_into().ok()?));
    let token_len = u32_at(0)? as usize;
    // The token holds the player's SteamID after its own 8 bytes.
    if token_len < 16 {
        return None;
    }
    let header_at = 4usize.checked_add(token_len)?;
    let header_len = u32_at(header_at)? as usize;
    if header_len != SESSION_HEADER_LEN {
        return None;
    }
    let auth_len = header_at + 4 + header_len;
    let owned_len = u32_at(auth_len)? as usize;
    let owned = bytes.get(auth_len + 4..)?;
    // The ownership ticket's own first field is its unsigned length; 40 bytes
    // of fields come before the licences.
    let unsigned_len = u32::from_le_bytes(owned.get(0..4)?.try_into().ok()?) as usize;
    if owned_len > owned.len() || unsigned_len < 40 || unsigned_len > owned_len {
        return None;
    }
    Some(SessionTicket {
        auth_len,
        steamid: u64::from_le_bytes(owned.get(8..16)?.try_into().ok()?),
        appid: u32::from_le_bytes(owned.get(16..20)?.try_into().ok()?),
        expires: u32::from_le_bytes(owned.get(36..40)?.try_into().ok()?),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A ticket of the real shape: 20-byte token, header, a 40-byte
    /// ownership ticket and its 128-byte signature.
    fn ticket(steamid: u64, appid: u32, expires: u32) -> Vec<u8> {
        let mut t = Vec::new();
        t.extend_from_slice(&20u32.to_le_bytes());
        t.extend_from_slice(&[7; 8]);
        t.extend_from_slice(&steamid.to_le_bytes());
        t.extend_from_slice(&1_000u32.to_le_bytes());
        t.extend_from_slice(&24u32.to_le_bytes());
        t.extend_from_slice(&[1, 0, 0, 0, 2, 0, 0, 0]);
        t.extend_from_slice(&[0; 16]);
        let mut owned = vec![0u8; 40 + 128];
        owned[0..4].copy_from_slice(&40u32.to_le_bytes());
        owned[8..16].copy_from_slice(&steamid.to_le_bytes());
        owned[16..20].copy_from_slice(&appid.to_le_bytes());
        owned[36..40].copy_from_slice(&expires.to_le_bytes());
        t.extend_from_slice(&(owned.len() as u32).to_le_bytes());
        t.extend_from_slice(&owned);
        t
    }

    #[test]
    fn reads_a_ticket() {
        let t = ticket(76561197960287930, 440, 2_000);
        assert_eq!(
            parse(&t),
            Some(SessionTicket {
                auth_len: 52,
                steamid: 76561197960287930,
                appid: 440,
                expires: 2_000,
            })
        );
        // Padding after the ownership ticket, as web API tickets have.
        let mut padded = t.clone();
        padded.resize(2560, 0xAA);
        assert_eq!(parse(&padded).map(|p| p.appid), Some(440));
    }

    #[test]
    fn refuses_broken_tickets() {
        let t = ticket(1, 2, 3);
        assert_eq!(parse(&[]), None);
        assert_eq!(parse(&t[..60]), None, "cut short");
        let mut huge_token = t.clone();
        huge_token[0..4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(parse(&huge_token), None);
        let mut long_header = t.clone();
        long_header[24..28].copy_from_slice(&25u32.to_le_bytes());
        assert_eq!(parse(&long_header), None);
        let mut lying_owned = t.clone();
        lying_owned[52..56].copy_from_slice(&10_000u32.to_le_bytes());
        assert_eq!(parse(&lying_owned), None);
    }
}
