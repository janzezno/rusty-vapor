//! `ISteamUser`'s auth session tickets: the player proving who they are to a
//! game server, another player or the game's web service, and the game
//! checking another player's ticket.
//!
//! rusty-vapor makes the tickets and tells Steam about them (see `steam-core`'s
//! `auth_tickets`). `GetAuthSessionTicket` must return the ticket at once,
//! so it waits for rusty-vapor's answer, which comes from local state without
//! a trip to Steam. `GetAuthSessionTicketResponse_t` follows when Steam
//! confirms the ticket. `GetAuthTicketForWebApi` gives the ticket only in
//! `GetTicketForWebApiResponse_t`. `BeginAuthSession` checks a ticket's form
//! here, and `ValidateAuthTicketResponse_t` brings Steam's verdict.
//!
//! Tickets are secrets: the shim never logs them.

use std::collections::{BTreeSet, HashMap};
use std::ffi::{CStr, c_char, c_void};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use game_ipc::session_ticket;
use game_ipc::{
    AuthSessionValidated, AuthTicket, AuthTicketConfirmed, BeginAuthSession, CancelAuthTicket, EndAuthSession,
    GetAuthTicket, RESULT_FAIL, RESULT_OK, from_game,
};

use crate::callbacks;
use crate::session::{self, Session};

/// `GetAuthSessionTicketResponse_t`: the ticket's handle and an `EResult`.
pub const GET_AUTH_SESSION_TICKET_RESPONSE: i32 = 163;
/// `ValidateAuthTicketResponse_t`: SteamID, `EAuthSessionResponse`, owner's SteamID.
pub const VALIDATE_AUTH_TICKET_RESPONSE: i32 = 143;
/// `GetTicketForWebApiResponse_t`: handle, `EResult`, size, the ticket.
pub const GET_TICKET_FOR_WEB_API_RESPONSE: i32 = 168;

/// How long `GetAuthSessionTicket` waits for rusty-vapor. It answers from
/// what it has, unless the game's ownership ticket has to be fetched again.
const TICKET_TIMEOUT: Duration = Duration::from_secs(6);
/// The room `GetTicketForWebApiResponse_t` has for a ticket.
const WEB_API_TICKET_SIZE: usize = 2560;

/// `k_HAuthTicketInvalid`.
const INVALID_TICKET: u32 = 0;

/// `EBeginAuthSessionResult`.
mod begin {
    pub const OK: i32 = 0;
    pub const INVALID_TICKET: i32 = 1;
    pub const DUPLICATE_REQUEST: i32 = 2;
    pub const GAME_MISMATCH: i32 = 4;
    pub const EXPIRED_TICKET: i32 = 5;
}

/// What kind of ticket a handle stands for, until Steam confirms it.
enum Pending {
    /// From `GetAuthSessionTicket`. Its callback waits until the game has
    /// the handle, so a confirmation that comes sooner is kept.
    Session { given: bool, confirmed: Option<i32> },
    /// From `GetAuthTicketForWebApi`, with the ticket once it is made.
    WebApi(Option<Vec<u8>>),
}

/// `GetAuthSessionTicketResponse_t`.
fn post_session_ticket_response(handle: u32, eresult: i32) {
    let mut data = [0u8; 8];
    data[0..4].copy_from_slice(&handle.to_le_bytes());
    data[4..8].copy_from_slice(&eresult.to_le_bytes());
    callbacks::post(GET_AUTH_SESSION_TICKET_RESPONSE, &data);
}

#[derive(Default)]
struct State {
    last_handle: u32,
    pending: HashMap<u32, Pending>,
    /// rusty-vapor's answers to `GetAuthSessionTicket`, until its caller takes them.
    answers: HashMap<u32, AuthTicket>,
    /// Players whose tickets the game is checking.
    sessions: BTreeSet<u64>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
/// Signalled when an answer arrives in [`State::answers`].
static ANSWERED: Condvar = Condvar::new();

fn state() -> MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    f(state().get_or_insert_with(State::default))
}

impl State {
    fn new_handle(&mut self) -> u32 {
        self.last_handle = self.last_handle.wrapping_add(1).max(1);
        self.last_handle
    }
}

/// `HAuthTicket GetAuthSessionTicket(void *ticket, int max, uint32 *size,
/// const SteamNetworkingIdentity *)`. The identity, which older versions
/// don't pass, isn't used: SteamKit leaves it out of session tickets too.
pub unsafe extern "C" fn get_auth_session_ticket(
    _: *mut c_void,
    buf: *mut u8,
    max: i32,
    size: *mut u32,
    _identity: *const c_void,
) -> u32 {
    if !size.is_null() {
        // SAFETY: the game gives a u32 to write.
        unsafe { *size = 0 };
    }
    let session = session::get();
    if buf.is_null() || max <= 0 || !session.logged_on() {
        log!("no auth ticket while offline");
        return INVALID_TICKET;
    }
    let handle = with(|s| {
        let handle = s.new_handle();
        let pending = Pending::Session {
            given: false,
            confirmed: None,
        };
        s.pending.insert(handle, pending);
        handle
    });
    let request = GetAuthTicket {
        handle,
        for_web_api: false,
        identity: String::new(),
    };
    let answer = if session.send(from_game::Msg::GetAuthTicket(request)) {
        wait_for_answer(handle)
    } else {
        None
    };
    let Some(answer) = answer.filter(|a| a.eresult == RESULT_OK && !a.ticket.is_empty()) else {
        log!("no auth ticket for the game");
        // A ticket that comes after all, too late, isn't left in use.
        cancel(session, handle);
        return INVALID_TICKET;
    };
    if answer.ticket.len() > max as usize {
        log!(
            "the game's buffer is too small for the auth ticket ({max} < {})",
            answer.ticket.len()
        );
        cancel(session, handle);
        return INVALID_TICKET;
    }
    // SAFETY: the game gives `max` writable bytes, checked to be enough, and a u32.
    unsafe {
        std::ptr::copy_nonoverlapping(answer.ticket.as_ptr(), buf, answer.ticket.len());
        if !size.is_null() {
            *size = answer.ticket.len() as u32;
        }
    }
    log!("gave the game auth ticket {handle}");
    let early = with(|s| match s.pending.get_mut(&handle) {
        Some(Pending::Session { given, confirmed }) => {
            *given = true;
            let early = confirmed.take();
            if early.is_some() {
                s.pending.remove(&handle);
            }
            early
        }
        _ => None,
    });
    if let Some(eresult) = early {
        post_session_ticket_response(handle, eresult);
    }
    handle
}

/// Waits for rusty-vapor's answer about `handle`, which the IPC thread brings.
fn wait_for_answer(handle: u32) -> Option<AuthTicket> {
    let deadline = Instant::now() + TICKET_TIMEOUT;
    let mut state = state();
    loop {
        if let Some(answer) = state.get_or_insert_with(State::default).answers.remove(&handle) {
            return Some(answer);
        }
        let left = deadline.checked_duration_since(Instant::now())?;
        state = ANSWERED.wait_timeout(state, left).unwrap_or_else(|e| e.into_inner()).0;
    }
}

/// `HAuthTicket GetAuthTicketForWebApi(const char *identity)`.
pub unsafe extern "C" fn get_auth_ticket_for_web_api(_: *mut c_void, identity: *const c_char) -> u32 {
    let session = session::get();
    if !session.logged_on() {
        log!("no web API auth ticket while offline");
        return INVALID_TICKET;
    }
    let identity = match identity.is_null() {
        true => String::new(),
        // SAFETY: the game gives a C string.
        false => unsafe { CStr::from_ptr(identity) }.to_string_lossy().into_owned(),
    };
    let handle = with(|s| {
        let handle = s.new_handle();
        s.pending.insert(handle, Pending::WebApi(None));
        handle
    });
    let request = GetAuthTicket {
        handle,
        for_web_api: true,
        identity,
    };
    if !session.send(from_game::Msg::GetAuthTicket(request)) {
        with(|s| s.pending.remove(&handle));
        return INVALID_TICKET;
    }
    handle
}

/// `void CancelAuthTicket(HAuthTicket)`.
pub extern "C" fn cancel_auth_ticket(_: *mut c_void, handle: u32) {
    if handle != INVALID_TICKET {
        cancel(session::get(), handle);
    }
}

fn cancel(session: &Session, handle: u32) {
    with(|s| s.pending.remove(&handle));
    session.send(from_game::Msg::CancelAuthTicket(CancelAuthTicket { handle }));
}

/// `EBeginAuthSessionResult BeginAuthSession(const void *ticket, int size, CSteamID)`.
pub unsafe extern "C" fn begin_auth_session(_: *mut c_void, ticket: *const u8, size: i32, steamid: u64) -> i32 {
    if ticket.is_null() || size <= 0 {
        return begin::INVALID_TICKET;
    }
    // SAFETY: the game gives `size` readable bytes.
    let ticket = unsafe { std::slice::from_raw_parts(ticket, size as usize) };
    let session = session::get();
    let verdict = check(session.appid, steamid, ticket, now());
    if verdict != begin::OK {
        log!("refused player {steamid}'s auth ticket ({verdict})");
        return verdict;
    }
    if !session.logged_on() {
        // Steam can't be asked, so the ticket can't be called good.
        log!("can't check player {steamid}'s auth ticket while offline");
        return begin::INVALID_TICKET;
    }
    if !with(|s| s.sessions.insert(steamid)) {
        return begin::DUPLICATE_REQUEST;
    }
    let request = BeginAuthSession {
        steamid,
        ticket: ticket.to_vec(),
    };
    if !session.send(from_game::Msg::BeginAuthSession(request)) {
        with(|s| s.sessions.remove(&steamid));
        return begin::INVALID_TICKET;
    }
    begin::OK
}

/// What can be told of a ticket without Steam: that it is one, from
/// `steamid`, for the game `appid`, and not expired at `now`.
fn check(appid: u32, steamid: u64, ticket: &[u8], now: u32) -> i32 {
    match session_ticket::parse(ticket) {
        None => begin::INVALID_TICKET,
        Some(t) if t.steamid != steamid => begin::INVALID_TICKET,
        Some(t) if t.appid != appid => begin::GAME_MISMATCH,
        Some(t) if t.expires < now => begin::EXPIRED_TICKET,
        Some(_) => begin::OK,
    }
}

/// `void EndAuthSession(CSteamID)`.
pub extern "C" fn end_auth_session(_: *mut c_void, steamid: u64) {
    if with(|s| s.sessions.remove(&steamid)) {
        session::get().send(from_game::Msg::EndAuthSession(EndAuthSession { steamid }));
    }
}

/// rusty-vapor's answer to a [`GetAuthTicket`].
pub fn received(ticket: AuthTicket) {
    let mut state = state();
    let s = state.get_or_insert_with(State::default);
    match s.pending.get_mut(&ticket.handle) {
        Some(Pending::Session { .. }) => {
            s.answers.insert(ticket.handle, ticket);
            ANSWERED.notify_all();
        }
        Some(Pending::WebApi(kept)) if ticket.eresult == RESULT_OK => *kept = Some(ticket.ticket),
        Some(Pending::WebApi(_)) => {
            s.pending.remove(&ticket.handle);
            drop(state);
            log!("no web API auth ticket for the game (EResult {})", ticket.eresult);
            callbacks::post(
                GET_TICKET_FOR_WEB_API_RESPONSE,
                &web_api_response(ticket.handle, ticket.eresult, &[]),
            );
        }
        // Given up on, or cancelled.
        None => {}
    }
}

/// Steam confirmed a ticket, or rusty-vapor gave up waiting.
pub fn confirmed(confirmed: AuthTicketConfirmed) {
    let AuthTicketConfirmed { handle, eresult } = confirmed;
    let pending = with(|s| match s.pending.get_mut(&handle) {
        Some(Pending::Session {
            given: false,
            confirmed,
        }) => {
            *confirmed = Some(eresult);
            None
        }
        _ => s.pending.remove(&handle),
    });
    match pending {
        None => {}
        Some(Pending::Session { .. }) => post_session_ticket_response(handle, eresult),
        Some(Pending::WebApi(ticket)) => {
            let ticket = ticket.unwrap_or_default();
            let eresult = if ticket.is_empty() { RESULT_FAIL } else { eresult };
            callbacks::post(
                GET_TICKET_FOR_WEB_API_RESPONSE,
                &web_api_response(handle, eresult, &ticket),
            );
        }
    }
}

/// Steam's verdict on a player's ticket.
pub fn validated(v: AuthSessionValidated) {
    if v.response != 0 {
        with(|s| s.sessions.remove(&v.steamid));
    }
    log!("Steam checked player {}'s auth ticket ({})", v.steamid, v.response);
    // Packed to 4 bytes on Linux: the owner follows the response directly.
    let mut data = [0u8; 20];
    data[0..8].copy_from_slice(&v.steamid.to_le_bytes());
    data[8..12].copy_from_slice(&v.response.to_le_bytes());
    data[12..20].copy_from_slice(&v.owner_steamid.to_le_bytes());
    callbacks::post(VALIDATE_AUTH_TICKET_RESPONSE, &data);
}

/// `GetTicketForWebApiResponse_t`: handle, `EResult`, size, then room for 2560 bytes.
fn web_api_response(handle: u32, eresult: i32, ticket: &[u8]) -> Vec<u8> {
    let (eresult, ticket) = match ticket.len() <= WEB_API_TICKET_SIZE {
        true => (eresult, ticket),
        false => (RESULT_FAIL, &[][..]),
    };
    let mut data = vec![0u8; 12 + WEB_API_TICKET_SIZE];
    data[0..4].copy_from_slice(&handle.to_le_bytes());
    data[4..8].copy_from_slice(&eresult.to_le_bytes());
    data[8..12].copy_from_slice(&(ticket.len() as i32).to_le_bytes());
    data[12..12 + ticket.len()].copy_from_slice(ticket);
    data
}

fn now() -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ticket(steamid: u64, appid: u32, expires: u32) -> Vec<u8> {
        let mut t = vec![0u8; 56 + 40];
        t[0..4].copy_from_slice(&20u32.to_le_bytes());
        t[24..28].copy_from_slice(&24u32.to_le_bytes());
        t[52..56].copy_from_slice(&40u32.to_le_bytes());
        t[56..60].copy_from_slice(&40u32.to_le_bytes());
        t[64..72].copy_from_slice(&steamid.to_le_bytes());
        t[72..76].copy_from_slice(&appid.to_le_bytes());
        t[92..96].copy_from_slice(&expires.to_le_bytes());
        t
    }

    #[test]
    fn checks_what_it_can_without_steam() {
        let good = ticket(7, 10, 2_000);
        assert_eq!(check(10, 7, &good, 1_000), begin::OK);
        assert_eq!(check(10, 8, &good, 1_000), begin::INVALID_TICKET, "someone else's");
        assert_eq!(check(20, 7, &good, 1_000), begin::GAME_MISMATCH);
        assert_eq!(check(10, 7, &good, 3_000), begin::EXPIRED_TICKET);
        assert_eq!(check(10, 7, &good[..50], 1_000), begin::INVALID_TICKET);
    }

    #[test]
    fn web_api_response_fits_its_struct() {
        let data = web_api_response(3, RESULT_OK, &[1, 2, 3]);
        assert_eq!(data.len(), 2572);
        assert_eq!(&data[8..12], &3i32.to_le_bytes());
        assert_eq!(&data[12..15], &[1, 2, 3]);
        let too_long = web_api_response(3, RESULT_OK, &[0; 3000]);
        assert_eq!(&too_long[4..8], &RESULT_FAIL.to_le_bytes());
    }
}
