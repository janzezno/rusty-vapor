//! Auth session tickets: how a player proves who they are to a game server,
//! another player or a game's web service, the way the official client does it.
//!
//! After logon Steam sends a few game connect tokens, and more as they are
//! used up (`ClientGameConnectTokens`). A ticket is one token, a session
//! header and the game's ownership ticket (see [`game_ipc::session_ticket`]).
//! The client tells Steam which tickets are in use in one list
//! (`ClientAuthList`), sent whole on every change: the player's own, and those
//! of other players that games asked to check. Steam confirms the list
//! (`ClientAuthListAck`, naming the tickets it took by CRC) and reports how
//! each check went (`ClientTicketAuthComplete`).
//!
//! [`AuthTickets`] keeps that state for every game the shim connects. Tokens
//! and tickets are secrets: they never reach a log line or an error.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::Mutex;
use std::time::Instant;

use game_ipc::session_ticket::{self, SESSION_HEADER_LEN, TYPE_SESSION, TYPE_WEB_API};
use game_ipc::{AuthSessionValidated, to_game};
use steam_net::{Connection, Packet};
use steam_proto::{
    CMsgAuthTicket, CMsgClientAuthList, CMsgClientAuthListAck, CMsgClientGameConnectTokens,
    CMsgClientTicketAuthComplete, EMsg,
};
use tokio::sync::{mpsc, oneshot};

/// How many tokens to keep when Steam doesn't say.
const DEFAULT_TOKENS_KEPT: usize = 10;
/// `EAuthSessionResponse::OK`.
const RESPONSE_OK: u32 = 0;
/// `CMsgAuthTicket.estate` of a ticket another player gave us to check.
const STATE_CHECKING: u32 = 1;

/// A game connected through the shim, as [`AuthTickets`] tells them apart.
pub type GameId = u64;

/// Why no ticket could be made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CreateError {
    /// Steam hasn't sent tokens, or they are used up until it sends more.
    #[error("no game connect token left")]
    NoToken,
    /// The game's ownership ticket is missing or unreadable.
    #[error("no usable ownership ticket")]
    NoOwnershipTicket,
    /// The connection to Steam is gone.
    #[error("not connected to Steam")]
    Closed,
}

/// The tickets in use by every connected game, and the tokens to make more.
/// One lives as long as the program; signing in again keeps the tickets.
#[derive(Default)]
pub struct AuthTickets {
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// Oldest first.
    tokens: VecDeque<Vec<u8>>,
    tickets: Vec<InUse>,
    /// Every app that had a ticket since the program started. The list names
    /// them all, so that Steam drops the tickets of an app that has none left.
    apps: BTreeSet<u32>,
    /// Who to tell when Steam confirms one of our tickets, by its CRC.
    acks: HashMap<u32, oneshot::Sender<()>>,
    /// Where each game's messages from Steam go.
    games: HashMap<GameId, mpsc::UnboundedSender<to_game::Msg>>,
    last_game: GameId,
    /// When the current connection was made, for the session header.
    connected: Option<Instant>,
    /// Tickets made on this connection, for the session header.
    made: u32,
    /// The last list's sequence number.
    sequence: u32,
    /// The sequence number of Steam's last confirmation.
    sequence_from_server: u32,
}

/// A ticket Steam has been told about.
struct InUse {
    game: GameId,
    appid: u32,
    /// Ours: the game's handle and 0. Another player's: 0 and their SteamID.
    handle: u32,
    steamid: u64,
    crc: u32,
    /// The part Steam is told about: token and session header.
    auth: Vec<u8>,
    /// For a web API ticket, the service it is for.
    server_secret: Option<Vec<u8>>,
    /// As Steam last reported it.
    estate: u32,
}

impl AuthTickets {
    /// Takes Steam's messages about tickets. `false` if `packet` is not one.
    pub fn on_packet(&self, packet: &Packet) -> bool {
        match packet.emsg {
            EMsg::ClientGameConnectTokens => {
                match packet.decode_body::<CMsgClientGameConnectTokens>() {
                    Ok(msg) => self.lock().add_tokens(msg),
                    Err(err) => tracing::warn!(%err, "bad game connect tokens"),
                }
                true
            }
            EMsg::ClientAuthListAck => {
                match packet.decode_body::<CMsgClientAuthListAck>() {
                    Ok(ack) => self.lock().acknowledged(&ack),
                    Err(err) => tracing::warn!(%err, "bad auth list acknowledgement"),
                }
                true
            }
            EMsg::ClientTicketAuthComplete => {
                match packet.decode_body::<CMsgClientTicketAuthComplete>() {
                    Ok(done) => self.lock().checked(&done),
                    Err(err) => tracing::warn!(%err, "bad ticket check report"),
                }
                true
            }
            _ => false,
        }
    }

    /// A new connection to Steam: tokens from the last one are dropped, as it
    /// sends new ones, and Steam hears again about the tickets still in use.
    pub fn connected(&self, conn: &Connection) {
        let mut state = self.lock();
        state.tokens.clear();
        state.connected = Some(Instant::now());
        state.made = 0;
        if !state.tickets.is_empty() {
            state.send_list(conn);
        }
    }

    /// Makes room for a game's tickets. Steam's verdicts on players it
    /// checks go to `notes`.
    pub fn add_game(&self, notes: mpsc::UnboundedSender<to_game::Msg>) -> GameId {
        let mut state = self.lock();
        state.last_game += 1;
        let game = state.last_game;
        state.games.insert(game, notes);
        game
    }

    /// The game is gone: its tickets are no longer in use. Steam hears of it
    /// through `conn`, if signed in.
    pub fn remove_game(&self, game: GameId, conn: Option<&Connection>) {
        let mut state = self.lock();
        state.games.remove(&game);
        state.remove(conn, |t| t.game == game);
    }

    /// Makes a ticket for the signed-in player in `appid`, for `game`'s
    /// `handle`, and tells Steam it is in use. `ownership` is Steam's
    /// ownership ticket for the app. `web_api` is `Some` with the service's
    /// name (maybe empty) for a web API ticket.
    ///
    /// Returns the ticket, and a receiver that is told when Steam confirms it.
    /// Steam doesn't always confirm a ticket it took, so don't wait forever.
    ///
    /// # Errors
    /// [`CreateError`] says why there is no ticket.
    pub fn create(
        &self,
        conn: &Connection,
        game: GameId,
        handle: u32,
        appid: u32,
        ownership: &[u8],
        web_api: Option<&str>,
    ) -> Result<(Vec<u8>, oneshot::Receiver<()>), CreateError> {
        let external_ip = match crate::tickets::parse(ownership) {
            Some(_) => ownership
                .get(20..24)
                .map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap())),
            None => return Err(CreateError::NoOwnershipTicket),
        };
        let mut state = self.lock();
        let token = state.tokens.pop_front().ok_or(CreateError::NoToken)?;
        state.made = state.made.wrapping_add(1);
        let since_connected = state
            .connected
            .map_or(0, |t| u32::try_from(t.elapsed().as_millis()).unwrap_or(u32::MAX));
        let header = Header {
            ticket_type: if web_api.is_some() { TYPE_WEB_API } else { TYPE_SESSION },
            external_ip,
            since_connected,
            connection_count: state.made,
        };
        let (ticket, auth_len) = build(&token, &header, ownership);
        let auth = ticket[..auth_len].to_vec();
        let crc = crc32(&auth);
        // Steam spells the service as `str:<name>` with a NUL, as SteamKit found.
        let server_secret = web_api
            .filter(|name| !name.is_empty())
            .map(|name| format!("str:{name}\0").into_bytes());
        state.tickets.push(InUse {
            game,
            appid,
            handle,
            steamid: 0,
            crc,
            auth,
            server_secret,
            estate: 0,
        });
        state.apps.insert(appid);
        let (tx, rx) = oneshot::channel();
        state.acks.insert(crc, tx);
        if !state.send_list(conn) {
            state.tickets.pop();
            state.acks.remove(&crc);
            return Err(CreateError::Closed);
        }
        tracing::info!(
            appid,
            handle,
            crc,
            web_api = web_api.is_some(),
            tokens_left = state.tokens.len(),
            "made an auth ticket"
        );
        Ok((ticket, rx))
    }

    /// `game` no longer uses the ticket it knows as `handle`.
    pub fn cancel(&self, conn: Option<&Connection>, game: GameId, handle: u32) {
        let mut state = self.lock();
        state.remove(conn, |t| t.game == game && t.steamid == 0 && t.handle == handle);
    }

    /// Asks Steam to check `ticket`, which a player says is theirs in
    /// `appid`. A ticket of theirs that `game` was already checking is
    /// dropped first. `false` if the ticket can't be read, or the connection is gone.
    pub fn begin(&self, conn: &Connection, game: GameId, appid: u32, steamid: u64, ticket: &[u8]) -> bool {
        let Some(parsed) = session_ticket::parse(ticket) else {
            return false;
        };
        let auth = ticket[..parsed.auth_len].to_vec();
        let crc = crc32(&auth);
        let mut state = self.lock();
        state.tickets.retain(|t| !(t.game == game && t.steamid == steamid));
        state.tickets.push(InUse {
            game,
            appid,
            handle: 0,
            steamid,
            crc,
            auth,
            server_secret: None,
            estate: STATE_CHECKING,
        });
        state.apps.insert(appid);
        let sent = state.send_list(conn);
        tracing::info!(appid, steamid, crc, sent, "checking a player's auth ticket");
        sent
    }

    /// `game` is done with the player `steamid`.
    pub fn end(&self, conn: Option<&Connection>, game: GameId, steamid: u64) {
        let mut state = self.lock();
        state.remove(conn, |t| t.game == game && t.steamid == steamid);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        // Each change is made whole under the lock, so a poisoned one is fine.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl State {
    fn add_tokens(&mut self, msg: CMsgClientGameConnectTokens) {
        let keep = msg.max_tokens_to_keep.map_or(DEFAULT_TOKENS_KEPT, |n| n as usize);
        self.tokens.extend(msg.tokens);
        while self.tokens.len() > keep {
            self.tokens.pop_front();
        }
        tracing::debug!(tokens = self.tokens.len(), "game connect tokens");
    }

    fn acknowledged(&mut self, ack: &CMsgClientAuthListAck) {
        if let Some(sequence) = ack.message_sequence {
            self.sequence_from_server = sequence;
        }
        for crc in &ack.ticket_crc {
            if let Some(tx) = self.acks.remove(crc) {
                let _ = tx.send(());
            }
        }
    }

    fn checked(&mut self, done: &CMsgClientTicketAuthComplete) {
        let crc = done.ticket_crc();
        let response = done.eauth_session_response();
        // A player's ticket we check is named by their SteamID as well; ours
        // by that of whoever checked it. Both can have the same CRC when a
        // player checks their own ticket, as the live test does.
        let checking = self
            .tickets
            .iter()
            .position(|t| t.crc == crc && t.steamid != 0 && t.steamid == done.steam_id());
        let Some(at) = checking.or_else(|| self.tickets.iter().position(|t| t.crc == crc && t.steamid == 0)) else {
            tracing::debug!(crc, response, "a ticket check we don't know of");
            return;
        };
        let ticket = &mut self.tickets[at];
        ticket.estate = done.estate();
        if ticket.steamid == 0 {
            // A server checked one of ours, or it stopped being good.
            tracing::info!(appid = ticket.appid, crc, response, "Steam checked our auth ticket");
        } else {
            tracing::info!(
                appid = ticket.appid,
                steamid = ticket.steamid,
                response,
                "Steam checked a player's auth ticket"
            );
            if let Some(game) = self.games.get(&ticket.game) {
                let _ = game.send(to_game::Msg::AuthSessionValidated(AuthSessionValidated {
                    steamid: ticket.steamid,
                    response: response as i32,
                    owner_steamid: done.owner_steam_id(),
                }));
            }
        }
        // Steam is done with a ticket that isn't good; it needn't be listed.
        if response != RESPONSE_OK {
            self.tickets.remove(at);
        }
    }

    /// Drops the tickets `which` picks, and tells Steam if there were any.
    fn remove(&mut self, conn: Option<&Connection>, which: impl Fn(&InUse) -> bool) {
        let before = self.tickets.len();
        let acks = &mut self.acks;
        self.tickets.retain(|t| {
            let drop = which(t);
            if drop {
                acks.remove(&t.crc);
            }
            !drop
        });
        if self.tickets.len() != before
            && let Some(conn) = conn
        {
            self.send_list(conn);
        }
    }

    /// Tells Steam which tickets are in use. `false` if the connection is gone.
    fn send_list(&mut self, conn: &Connection) -> bool {
        let list = CMsgClientAuthList {
            tokens_left: Some(self.tokens.len() as u32),
            last_request_seq: Some(self.sequence),
            last_request_seq_from_server: Some(self.sequence_from_server),
            tickets: self
                .tickets
                .iter()
                .map(|t| CMsgAuthTicket {
                    estate: Some(t.estate),
                    steamid: (t.steamid != 0).then_some(t.steamid),
                    gameid: Some(u64::from(t.appid)),
                    ticket_crc: Some(t.crc),
                    ticket: Some(t.auth.clone()),
                    server_secret: t.server_secret.clone(),
                    ..CMsgAuthTicket::default()
                })
                .collect(),
            app_ids: self.apps.iter().copied().collect(),
            message_sequence: Some(self.sequence.wrapping_add(1)),
            filtered: None,
        };
        self.sequence = self.sequence.wrapping_add(1);
        match conn.send_job(EMsg::ClientAuthList, &list) {
            Ok(()) => true,
            Err(err) => {
                tracing::warn!(%err, "could not tell Steam which auth tickets are in use");
                false
            }
        }
    }
}

/// The parts of the session header that vary.
struct Header {
    ticket_type: u32,
    external_ip: u32,
    since_connected: u32,
    connection_count: u32,
}

/// A whole ticket, and how long the part Steam is told about is.
fn build(token: &[u8], header: &Header, ownership: &[u8]) -> (Vec<u8>, usize) {
    let mut t = Vec::with_capacity(4 + token.len() + 4 + SESSION_HEADER_LEN + 4 + ownership.len());
    t.extend_from_slice(&(token.len() as u32).to_le_bytes());
    t.extend_from_slice(token);
    t.extend_from_slice(&(SESSION_HEADER_LEN as u32).to_le_bytes());
    // Always 1, as both SteamKit and node-steam-user write it.
    t.extend_from_slice(&1u32.to_le_bytes());
    t.extend_from_slice(&header.ticket_type.to_le_bytes());
    t.extend_from_slice(&header.external_ip.to_le_bytes());
    // The internal IP, which Steam doesn't check.
    t.extend_from_slice(&0u32.to_le_bytes());
    t.extend_from_slice(&header.since_connected.to_le_bytes());
    t.extend_from_slice(&header.connection_count.to_le_bytes());
    let auth_len = t.len();
    t.extend_from_slice(&(ownership.len() as u32).to_le_bytes());
    t.extend_from_slice(ownership);
    (t, auth_len)
}

/// CRC-32 (IEEE), as Steam names tickets by. Only ever over a ticket's
/// first 52 bytes, so a table isn't worth it.
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    const STEAMID: u64 = 76561197960287930;

    #[test]
    fn crc32_is_the_ieee_one() {
        assert_eq!(crc32(b""), 0);
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn a_built_ticket_reads_back() {
        let token: Vec<u8> = [&[9u8; 8][..], &STEAMID.to_le_bytes(), &5u32.to_le_bytes()].concat();
        let ownership = crate::tickets::tests::ticket(STEAMID, 440);
        let header = Header {
            ticket_type: TYPE_SESSION,
            external_ip: 0x0100_007F,
            since_connected: 1_500,
            connection_count: 3,
        };
        let (ticket, auth_len) = build(&token, &header, &ownership);
        assert_eq!(auth_len, 52);
        assert_eq!(ticket.len(), 56 + ownership.len());
        assert_eq!(&ticket[4..24], &token[..]);
        assert_eq!(&ticket[32..36], &TYPE_SESSION.to_le_bytes());
        assert_eq!(&ticket[48..52], &3u32.to_le_bytes());
        let parsed = session_ticket::parse(&ticket).unwrap();
        assert_eq!((parsed.auth_len, parsed.steamid, parsed.appid), (52, STEAMID, 440));
    }

    fn tokens(n: u8, keep: u32) -> CMsgClientGameConnectTokens {
        CMsgClientGameConnectTokens {
            max_tokens_to_keep: Some(keep),
            tokens: (0..n).map(|i| vec![i; 20]).collect(),
        }
    }

    #[test]
    fn keeps_the_newest_tokens() {
        let mut state = State::default();
        state.add_tokens(tokens(3, 10));
        state.add_tokens(tokens(10, 10));
        assert_eq!(state.tokens.len(), 10);
        assert_eq!(
            state.tokens[0],
            vec![0; 20],
            "the oldest left is the second batch's first"
        );
    }

    #[test]
    fn steams_verdict_reaches_the_game_checking_the_player() {
        let tickets = AuthTickets::default();
        let (tx, mut notes) = mpsc::unbounded_channel();
        let game = tickets.add_game(tx);
        let (tx, mut other_notes) = mpsc::unbounded_channel();
        let other = tickets.add_game(tx);
        {
            let mut state = tickets.lock();
            for (game, steamid, crc) in [(game, 7, 100), (other, 8, 200), (game, 0, 300)] {
                state.tickets.push(InUse {
                    game,
                    appid: 440,
                    handle: 0,
                    steamid,
                    crc,
                    auth: vec![],
                    server_secret: None,
                    estate: STATE_CHECKING,
                });
            }
            state.checked(&CMsgClientTicketAuthComplete {
                steam_id: Some(7),
                ticket_crc: Some(100),
                eauth_session_response: Some(6),
                owner_steam_id: Some(9),
                ..Default::default()
            });
            // Our own ticket being checked tells no game.
            state.checked(&CMsgClientTicketAuthComplete {
                ticket_crc: Some(300),
                eauth_session_response: Some(0),
                ..Default::default()
            });
        }
        assert_eq!(
            notes.try_recv().unwrap(),
            to_game::Msg::AuthSessionValidated(AuthSessionValidated {
                steamid: 7,
                response: 6,
                owner_steamid: 9,
            })
        );
        assert!(notes.try_recv().is_err());
        assert!(other_notes.try_recv().is_err());
        let left: Vec<u32> = tickets.lock().tickets.iter().map(|t| t.crc).collect();
        assert_eq!(left, [200, 300], "a ticket that isn't good is dropped");

        tickets.remove_game(game, None);
        let left: Vec<u32> = tickets.lock().tickets.iter().map(|t| t.crc).collect();
        assert_eq!(left, [200]);
    }

    #[test]
    fn an_acknowledged_ticket_wakes_its_creator() {
        let mut state = State::default();
        let (tx, mut rx) = oneshot::channel();
        state.acks.insert(42, tx);
        state.acknowledged(&CMsgClientAuthListAck {
            ticket_crc: vec![1, 42],
            app_ids: vec![440],
            message_sequence: Some(5),
        });
        assert_eq!(rx.try_recv(), Ok(()));
        assert_eq!(state.sequence_from_server, 5);
    }
}
