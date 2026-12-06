//! `ISteamAppTicket`: the game's ownership ticket, signed by Steam.
//!
//! Games wrapped in Steam's DRM (SteamStub) ask for it before they start,
//! and check Steam's signature on it. rusty-vapor fetches the ticket and
//! sends it with the session (see `steam-core`'s `tickets` module for its layout).

use std::ffi::c_void;

use crate::interfaces::{Code, Slot, Version};
use crate::session;

pub const CODE: Code = &[("GetAppOwnershipTicketData", ownership_ticket_data as Slot)];

pub const VERSIONS: &[Version] = &[Version::new(
    "STEAMAPPTICKET_INTERFACE_VERSION001",
    &["GetAppOwnershipTicketData"],
    CODE,
)];

/// Where the ticket's fields are, as offsets into it.
const STEAMID_AT: u32 = 8;
const APPID_AT: u32 = 16;

/// `uint32 GetAppOwnershipTicketData(AppId_t, void *buffer, uint32 size,
/// uint32 *appid_at, uint32 *steamid_at, uint32 *signature_at, uint32 *signature_size)`:
/// copies the ticket into `buffer` and says where its fields are. Returns
/// the ticket's size, or 0 if there is none for `appid` or it doesn't fit.
#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn ownership_ticket_data(
    _: *mut c_void,
    appid: u32,
    buf: *mut u8,
    size: u32,
    appid_at: *mut u32,
    steamid_at: *mut u32,
    signature_at: *mut u32,
    signature_size: *mut u32,
) -> u32 {
    let session = session::get();
    let ticket = &session.ownership_ticket;
    if appid != session.appid || ticket.is_empty() {
        log!("the game asked for the ownership ticket of app {appid}, and there is none");
        return 0;
    }
    if buf.is_null() || (size as usize) < ticket.len() {
        log!(
            "the game's buffer is too small for the ownership ticket ({size} < {})",
            ticket.len()
        );
        return 0;
    }
    // The signature follows the part its first field gives the length of.
    let len = ticket.len() as u32;
    let signed = ticket
        .first_chunk::<4>()
        .map_or(len, |b| u32::from_le_bytes(*b))
        .min(len);
    // SAFETY: the game gives a buffer of `size` bytes, checked to be enough,
    // and null or writable pointers for the offsets.
    unsafe {
        std::ptr::copy_nonoverlapping(ticket.as_ptr(), buf, ticket.len());
        for (out, value) in [
            (appid_at, APPID_AT),
            (steamid_at, STEAMID_AT),
            (signature_at, signed),
            (signature_size, len - signed),
        ] {
            if !out.is_null() {
                out.write_unaligned(value);
            }
        }
    }
    log!("gave the game its ownership ticket");
    len
}
