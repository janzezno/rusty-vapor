//! Messages between rusty-vapor and the `steamclient` shim that games load.
//!
//! rusty-vapor listens on a Unix socket. A game it starts gets the socket's
//! path in [`ENV_SOCKET`] and a token in [`ENV_TOKEN`]. The shim inside the
//! game connects, sends [`Hello`] with the token, and gets a [`Session`]: what
//! the shim needs to answer most Steamworks calls on its own. Later changes
//! (signing in or out) follow as more [`ToGame`] messages. Stats and
//! achievements go through rusty-vapor to Steam: [`RequestStats`] is answered
//! by [`Stats`], and [`StoreStats`] by [`StatsStored`]. Auth session tickets
//! do too: [`GetAuthTicket`] is answered by [`AuthTicket`] and later
//! [`AuthTicketConfirmed`], and [`BeginAuthSession`] by
//! [`AuthSessionValidated`]. [`session_ticket`] reads such a ticket on both ends.
//! Leaderboard requests ([`FindLeaderboard`], [`UploadScore`],
//! [`DownloadEntries`]) carry the game's call handle, and their answers
//! ([`LeaderboardFound`], [`ScoreUploaded`], [`LeaderboardEntries`]) carry it
//! back, in whatever order Steam answers. [`RequestPersonas`] asks for
//! other players' names, which come in [`Personas`]; names of the players in
//! a leaderboard download come that way too, just before the entries.
//!
//! Each message is a protobuf, preceded by its length as a little-endian
//! `u32`. This crate only uses `std` and `prost`, so the shim stays small.

use std::io::{self, Read, Write};

use prost::Message;

pub mod session_ticket;

/// The socket's path, set for games rusty-vapor starts.
pub const ENV_SOCKET: &str = "RUSTY_VAPOR_IPC";
/// The token that ties a connection to the game it was made for.
pub const ENV_TOKEN: &str = "RUSTY_VAPOR_IPC_TOKEN";
/// A larger frame means a broken or hostile peer.
pub const MAX_FRAME: usize = 16 << 20;

/// From the game to rusty-vapor.
#[derive(Clone, PartialEq, Message)]
pub struct FromGame {
    #[prost(oneof = "from_game::Msg", tags = "1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11")]
    pub msg: Option<from_game::Msg>,
}

/// The kinds of [`FromGame`] message.
pub mod from_game {
    /// One message from the game.
    #[derive(Clone, PartialEq, prost::Oneof)]
    pub enum Msg {
        #[prost(message, tag = "1")]
        Hello(super::Hello),
        #[prost(message, tag = "2")]
        RequestStats(super::RequestStats),
        #[prost(message, tag = "3")]
        StoreStats(super::StoreStats),
        #[prost(message, tag = "4")]
        GetAuthTicket(super::GetAuthTicket),
        #[prost(message, tag = "5")]
        CancelAuthTicket(super::CancelAuthTicket),
        #[prost(message, tag = "6")]
        BeginAuthSession(super::BeginAuthSession),
        #[prost(message, tag = "7")]
        EndAuthSession(super::EndAuthSession),
        #[prost(message, tag = "8")]
        FindLeaderboard(super::FindLeaderboard),
        #[prost(message, tag = "9")]
        UploadScore(super::UploadScore),
        #[prost(message, tag = "10")]
        DownloadEntries(super::DownloadEntries),
        #[prost(message, tag = "11")]
        RequestPersonas(super::RequestPersonas),
    }
}

/// From rusty-vapor to the game.
#[derive(Clone, PartialEq, Message)]
pub struct ToGame {
    #[prost(oneof = "to_game::Msg", tags = "1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11")]
    pub msg: Option<to_game::Msg>,
}

/// The kinds of [`ToGame`] message.
pub mod to_game {
    /// One message to the game.
    #[derive(Clone, PartialEq, prost::Oneof)]
    pub enum Msg {
        #[prost(message, tag = "1")]
        Session(super::Session),
        #[prost(message, tag = "2")]
        Logon(super::Logon),
        #[prost(message, tag = "3")]
        Stats(super::Stats),
        #[prost(message, tag = "4")]
        StatsStored(super::StatsStored),
        #[prost(message, tag = "5")]
        AuthTicket(super::AuthTicket),
        #[prost(message, tag = "6")]
        AuthTicketConfirmed(super::AuthTicketConfirmed),
        #[prost(message, tag = "7")]
        AuthSessionValidated(super::AuthSessionValidated),
        #[prost(message, tag = "8")]
        LeaderboardFound(super::LeaderboardFound),
        #[prost(message, tag = "9")]
        ScoreUploaded(super::ScoreUploaded),
        #[prost(message, tag = "10")]
        LeaderboardEntries(super::LeaderboardEntries),
        #[prost(message, tag = "11")]
        Personas(super::Personas),
    }
}

/// The first message on a connection.
#[derive(Clone, PartialEq, Message)]
pub struct Hello {
    #[prost(string, tag = "1")]
    pub token: String,
    #[prost(uint32, tag = "2")]
    pub pid: u32,
}

/// The answer to [`Hello`]: the account and the game, as rusty-vapor knows them.
#[derive(Clone, PartialEq, Message)]
pub struct Session {
    /// The game the token was made for.
    #[prost(uint32, tag = "1")]
    pub appid: u32,
    /// 0 if not known (offline, never signed in).
    #[prost(fixed64, tag = "2")]
    pub steamid: u64,
    #[prost(string, tag = "3")]
    pub persona_name: String,
    /// Connected to Steam right now.
    #[prost(bool, tag = "4")]
    pub logged_on: bool,
    /// Steam's language name, such as "english".
    #[prost(string, tag = "5")]
    pub language: String,
    /// Every app the account owns, sorted.
    #[prost(uint32, repeated, tag = "6")]
    pub owned_apps: Vec<u32>,
    /// The game's DLC that the account owns.
    #[prost(message, repeated, tag = "7")]
    pub dlc: Vec<Dlc>,
    /// Apps installed in rusty-vapor's library.
    #[prost(message, repeated, tag = "8")]
    pub installed: Vec<InstalledApp>,
    /// Two-letter country code of the user's IP, as Steam reports it; may be empty.
    #[prost(string, tag = "9")]
    pub country: String,
    /// rusty-vapor's `userdata` folder, absolute. A game's own files go in
    /// `<userdata>/<account id>/<appid>/local`, as with the official client.
    #[prost(string, tag = "10")]
    pub userdata: String,
    /// Steam's ownership ticket for [`Session::appid`], as Steam sent it; empty
    /// if rusty-vapor has none. Games wrapped in Steam's DRM check it.
    #[prost(bytes = "vec", tag = "11")]
    pub ownership_ticket: Vec<u8>,
}

#[derive(Clone, PartialEq, Message)]
pub struct Dlc {
    #[prost(uint32, tag = "1")]
    pub appid: u32,
    #[prost(string, tag = "2")]
    pub name: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct InstalledApp {
    #[prost(uint32, tag = "1")]
    pub appid: u32,
    /// The install folder, absolute.
    #[prost(string, tag = "2")]
    pub dir: String,
    #[prost(uint32, tag = "3")]
    pub buildid: u32,
}

/// rusty-vapor signed in or lost its connection.
#[derive(Clone, PartialEq, Message)]
pub struct Logon {
    #[prost(bool, tag = "1")]
    pub logged_on: bool,
    /// The account's id, which may only now be known.
    #[prost(fixed64, tag = "2")]
    pub steamid: u64,
}

/// Asks for the player's stats and achievements in the game.
#[derive(Clone, PartialEq, Message)]
pub struct RequestStats {}

/// `EResult::OK`.
pub const RESULT_OK: i32 = 1;
/// `EResult::NoConnection`: rusty-vapor isn't signed in.
pub const RESULT_NO_CONNECTION: i32 = 3;

/// The player's stats and achievements in the game, with what the game's
/// schema says about them.
#[derive(Clone, PartialEq, Message)]
pub struct Stats {
    /// Steam's `EResult`; the lists are empty unless it is [`RESULT_OK`].
    #[prost(int32, tag = "1")]
    pub eresult: i32,
    #[prost(message, repeated, tag = "2")]
    pub stats: Vec<Stat>,
    #[prost(message, repeated, tag = "3")]
    pub achievements: Vec<Achievement>,
}

/// What kind of number a stat holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, prost::Enumeration)]
#[repr(i32)]
pub enum StatKind {
    Int = 0,
    Float = 1,
    /// A float Steam averages over time.
    AvgRate = 2,
}

#[derive(Clone, PartialEq, Message)]
pub struct Stat {
    #[prost(uint32, tag = "1")]
    pub id: u32,
    /// The API name the game uses.
    #[prost(string, tag = "2")]
    pub name: String,
    #[prost(enumeration = "StatKind", tag = "3")]
    pub kind: i32,
    /// The value's bits: an `i32` for [`StatKind::Int`], else an `f32`.
    #[prost(fixed32, tag = "4")]
    pub value: u32,
    /// The value it starts at, and is reset to, in the same form.
    #[prost(fixed32, tag = "5")]
    pub default: u32,
    /// The value may only grow.
    #[prost(bool, tag = "6")]
    pub increment_only: bool,
}

/// An achievement is one bit of a stat (its block), as Steam stores them.
#[derive(Clone, PartialEq, Message)]
pub struct Achievement {
    /// The API name the game uses.
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(uint32, tag = "2")]
    pub block: u32,
    #[prost(uint32, tag = "3")]
    pub bit: u32,
    /// In the session's language when the schema has it.
    #[prost(string, tag = "4")]
    pub display_name: String,
    #[prost(string, tag = "5")]
    pub description: String,
    #[prost(bool, tag = "6")]
    pub hidden: bool,
    /// When it was unlocked, Unix time; 0 while locked.
    #[prost(fixed32, tag = "7")]
    pub unlock_time: u32,
}

/// A stat's new value; for an achievement block, all its bits.
#[derive(Clone, Copy, PartialEq, Message)]
pub struct StatValue {
    #[prost(uint32, tag = "1")]
    pub id: u32,
    #[prost(fixed32, tag = "2")]
    pub value: u32,
}

/// Stats and achievement blocks the game changed, to keep on Steam.
#[derive(Clone, PartialEq, Message)]
pub struct StoreStats {
    #[prost(message, repeated, tag = "1")]
    pub values: Vec<StatValue>,
}

/// The answer to [`StoreStats`].
#[derive(Clone, PartialEq, Message)]
pub struct StatsStored {
    /// Steam's `EResult`.
    #[prost(int32, tag = "1")]
    pub eresult: i32,
    /// Values Steam refused, and the values it kept instead.
    #[prost(message, repeated, tag = "2")]
    pub reverted: Vec<StatValue>,
}

/// `EResult::Fail`.
pub const RESULT_FAIL: i32 = 2;

/// Asks for an auth session ticket for the signed-in player in the game.
/// Answered at once by [`AuthTicket`], then by [`AuthTicketConfirmed`] when
/// Steam knows the ticket is in use.
#[derive(Clone, PartialEq, Message)]
pub struct GetAuthTicket {
    /// The game's handle for the ticket (`HAuthTicket`), never 0. The answers carry it.
    #[prost(uint32, tag = "1")]
    pub handle: u32,
    /// A ticket for a web service (`GetAuthTicketForWebApi`) rather than
    /// for a game server or peer (`GetAuthSessionTicket`).
    #[prost(bool, tag = "2")]
    pub for_web_api: bool,
    /// The web service's name, which Steam checks the ticket against; may be empty.
    #[prost(string, tag = "3")]
    pub identity: String,
}

/// The ticket asked for with [`GetAuthTicket`], or why there is none.
#[derive(Clone, PartialEq, Message)]
#[prost(skip_debug)]
pub struct AuthTicket {
    #[prost(uint32, tag = "1")]
    pub handle: u32,
    /// Steam's `EResult`; the ticket is empty unless it is [`RESULT_OK`].
    #[prost(int32, tag = "2")]
    pub eresult: i32,
    /// A secret: whoever holds it can pass as the player until it is cancelled.
    #[prost(bytes = "vec", tag = "3")]
    pub ticket: Vec<u8>,
}

impl std::fmt::Debug for AuthTicket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthTicket")
            .field("handle", &self.handle)
            .field("eresult", &self.eresult)
            .field("ticket", &format_args!("<{} bytes>", self.ticket.len()))
            .finish()
    }
}

/// Steam's answer to a ticket from [`GetAuthTicket`] being put in use.
#[derive(Clone, PartialEq, Message)]
pub struct AuthTicketConfirmed {
    #[prost(uint32, tag = "1")]
    pub handle: u32,
    /// Steam's `EResult`.
    #[prost(int32, tag = "2")]
    pub eresult: i32,
}

/// The game no longer uses a ticket from [`GetAuthTicket`]; whoever checked
/// it is told so.
#[derive(Clone, PartialEq, Message)]
pub struct CancelAuthTicket {
    #[prost(uint32, tag = "1")]
    pub handle: u32,
}

/// Asks Steam to check another player's ticket. The shim has already checked
/// its form; [`AuthSessionValidated`] brings Steam's answer.
#[derive(Clone, PartialEq, Message)]
#[prost(skip_debug)]
pub struct BeginAuthSession {
    /// The player the ticket should be from.
    #[prost(fixed64, tag = "1")]
    pub steamid: u64,
    /// As the player sent it. A secret, as with [`AuthTicket::ticket`].
    #[prost(bytes = "vec", tag = "2")]
    pub ticket: Vec<u8>,
}

impl std::fmt::Debug for BeginAuthSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BeginAuthSession")
            .field("steamid", &self.steamid)
            .field("ticket", &format_args!("<{} bytes>", self.ticket.len()))
            .finish()
    }
}

/// The game is done with a player whose ticket it checked.
#[derive(Clone, PartialEq, Message)]
pub struct EndAuthSession {
    #[prost(fixed64, tag = "1")]
    pub steamid: u64,
}

/// Steam's verdict on a player's ticket, from [`BeginAuthSession`]. It can
/// come again later, when the ticket is cancelled or the player leaves Steam.
#[derive(Clone, PartialEq, Message)]
pub struct AuthSessionValidated {
    #[prost(fixed64, tag = "1")]
    pub steamid: u64,
    /// Steam's `EAuthSessionResponse`: 0 means the ticket is good.
    #[prost(int32, tag = "2")]
    pub response: i32,
    /// The account that owns the game the player is playing, which differs
    /// from [`AuthSessionValidated::steamid`] for a borrowed game; 0 if Steam didn't say.
    #[prost(fixed64, tag = "3")]
    pub owner_steamid: u64,
}

/// Asks Steam for one of the game's leaderboards by name. Answered by
/// [`LeaderboardFound`].
#[derive(Clone, PartialEq, Message)]
pub struct FindLeaderboard {
    /// The game's `SteamAPICall_t`, which the answer carries back.
    #[prost(fixed64, tag = "1")]
    pub call: u64,
    #[prost(string, tag = "2")]
    pub name: String,
    /// Create the leaderboard if the game has none of that name, with
    /// [`FindLeaderboard::sort_method`] and [`FindLeaderboard::display_type`].
    #[prost(bool, tag = "3")]
    pub create: bool,
    /// Steamworks' `ELeaderboardSortMethod`.
    #[prost(int32, tag = "4")]
    pub sort_method: i32,
    /// Steamworks' `ELeaderboardDisplayType`.
    #[prost(int32, tag = "5")]
    pub display_type: i32,
}

/// The answer to [`FindLeaderboard`].
#[derive(Clone, PartialEq, Message)]
pub struct LeaderboardFound {
    #[prost(fixed64, tag = "1")]
    pub call: u64,
    /// Steam's `EResult`; the rest is empty unless it is [`RESULT_OK`].
    #[prost(int32, tag = "2")]
    pub eresult: i32,
    /// Steam's id for the leaderboard, never 0 when found.
    #[prost(int32, tag = "3")]
    pub id: i32,
    #[prost(string, tag = "4")]
    pub name: String,
    #[prost(int32, tag = "5")]
    pub entry_count: i32,
    #[prost(int32, tag = "6")]
    pub sort_method: i32,
    #[prost(int32, tag = "7")]
    pub display_type: i32,
}

/// Sends the player's score to a leaderboard. Answered by [`ScoreUploaded`].
#[derive(Clone, PartialEq, Message)]
pub struct UploadScore {
    #[prost(fixed64, tag = "1")]
    pub call: u64,
    /// From [`LeaderboardFound::id`].
    #[prost(int32, tag = "2")]
    pub leaderboard: i32,
    /// Steamworks' `ELeaderboardUploadScoreMethod`: 1 keeps the better
    /// score, 2 always replaces it.
    #[prost(int32, tag = "3")]
    pub method: i32,
    #[prost(int32, tag = "4")]
    pub score: i32,
    /// Numbers the game keeps with the score, at most 64.
    #[prost(int32, repeated, tag = "5")]
    pub details: Vec<i32>,
}

/// The answer to [`UploadScore`].
#[derive(Clone, PartialEq, Message)]
pub struct ScoreUploaded {
    #[prost(fixed64, tag = "1")]
    pub call: u64,
    /// Steam's `EResult`.
    #[prost(int32, tag = "2")]
    pub eresult: i32,
    /// Whether the leaderboard now holds the uploaded score.
    #[prost(bool, tag = "3")]
    pub score_changed: bool,
    /// The player's rank, 1 for the top, before and after; 0 if unranked.
    #[prost(int32, tag = "4")]
    pub rank_previous: i32,
    #[prost(int32, tag = "5")]
    pub rank_new: i32,
    /// How many entries the leaderboard has now.
    #[prost(int32, tag = "6")]
    pub entry_count: i32,
}

/// Asks for some of a leaderboard's entries. Answered by [`LeaderboardEntries`].
#[derive(Clone, PartialEq, Message)]
pub struct DownloadEntries {
    #[prost(fixed64, tag = "1")]
    pub call: u64,
    #[prost(int32, tag = "2")]
    pub leaderboard: i32,
    /// Steamworks' `ELeaderboardDataRequest`: 0 global ranks, 1 around the
    /// player, 2 friends, 3 the players in [`DownloadEntries::steamids`].
    #[prost(int32, tag = "3")]
    pub request: i32,
    /// For 0, ranks from 1 for the top, both ends included; for 1, offsets
    /// from the player's rank. Unused otherwise.
    #[prost(int32, tag = "4")]
    pub start: i32,
    #[prost(int32, tag = "5")]
    pub end: i32,
    #[prost(fixed64, repeated, tag = "6")]
    pub steamids: Vec<u64>,
}

/// The answer to [`DownloadEntries`].
#[derive(Clone, PartialEq, Message)]
pub struct LeaderboardEntries {
    #[prost(fixed64, tag = "1")]
    pub call: u64,
    /// Steam's `EResult`; no entries unless it is [`RESULT_OK`].
    #[prost(int32, tag = "2")]
    pub eresult: i32,
    #[prost(message, repeated, tag = "3")]
    pub entries: Vec<LeaderboardEntry>,
    /// How many entries the leaderboard has in all.
    #[prost(int32, tag = "4")]
    pub entry_count: i32,
}

/// One player's place on a leaderboard.
#[derive(Clone, PartialEq, Message)]
pub struct LeaderboardEntry {
    #[prost(fixed64, tag = "1")]
    pub steamid: u64,
    /// 1 for the top.
    #[prost(int32, tag = "2")]
    pub rank: i32,
    #[prost(int32, tag = "3")]
    pub score: i32,
    #[prost(int32, repeated, tag = "4")]
    pub details: Vec<i32>,
    /// The Workshop file attached to the entry; `u64::MAX` if none.
    #[prost(fixed64, tag = "5")]
    pub ugc: u64,
}

/// Asks for other players' names. Answered by [`Personas`], with the names
/// Steam gave in time; players it gave none for are left out.
#[derive(Clone, PartialEq, Message)]
pub struct RequestPersonas {
    #[prost(fixed64, repeated, tag = "1")]
    pub steamids: Vec<u64>,
}

/// Players' names, answering [`RequestPersonas`] or sent ahead of
/// [`LeaderboardEntries`] for the players in them.
#[derive(Clone, PartialEq, Message)]
pub struct Personas {
    #[prost(message, repeated, tag = "1")]
    pub personas: Vec<Persona>,
}

/// One player's name.
#[derive(Clone, PartialEq, Message)]
pub struct Persona {
    #[prost(fixed64, tag = "1")]
    pub steamid: u64,
    #[prost(string, tag = "2")]
    pub name: String,
}

/// `msg` with its length in front, ready to write.
pub fn frame(msg: &impl Message) -> Vec<u8> {
    let len = msg.encoded_len();
    let mut out = Vec::with_capacity(4 + len);
    out.extend_from_slice(&(len as u32).to_le_bytes());
    msg.encode(&mut out).expect("a Vec grows as needed");
    out
}

/// Writes `msg` with its length in front.
pub fn write_message(w: &mut impl Write, msg: &impl Message) -> io::Result<()> {
    w.write_all(&frame(msg))
}

/// Reads one message.
pub fn read_message<M: Message + Default>(r: &mut impl Read) -> io::Result<M> {
    let mut len = [0; 4];
    r.read_exact(&mut len)?;
    let len = frame_len(len)?;
    let mut body = vec![0; len];
    r.read_exact(&mut body)?;
    M::decode(body.as_slice()).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// The body length from a frame's first four bytes, checked against [`MAX_FRAME`].
pub fn frame_len(header: [u8; 4]) -> io::Result<usize> {
    let len = u32::from_le_bytes(header) as usize;
    if len > MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("message of {len} bytes is too large"),
        ));
    }
    Ok(len)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let msg = ToGame {
            msg: Some(to_game::Msg::Session(Session {
                appid: 10,
                steamid: 76561197960287930,
                persona_name: "Player".into(),
                logged_on: true,
                language: "english".into(),
                owned_apps: vec![10, 20],
                dlc: vec![Dlc {
                    appid: 20,
                    name: "Extra".into(),
                }],
                installed: vec![InstalledApp {
                    appid: 10,
                    dir: "/games/Test".into(),
                    buildid: 3,
                }],
                country: "CZ".into(),
                userdata: "/data/userdata".into(),
                ownership_ticket: vec![1, 2, 3],
            })),
        };
        let mut buf = Vec::new();
        write_message(&mut buf, &msg).unwrap();
        write_message(&mut buf, &msg).unwrap();
        let mut r = buf.as_slice();
        assert_eq!(read_message::<ToGame>(&mut r).unwrap(), msg);
        assert_eq!(read_message::<ToGame>(&mut r).unwrap(), msg);
        assert!(r.is_empty());
    }

    #[test]
    fn rejects_huge_frames() {
        let mut buf = (u32::MAX).to_le_bytes().to_vec();
        buf.extend_from_slice(&[0; 8]);
        let err = read_message::<ToGame>(&mut buf.as_slice()).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn truncated_frame_is_an_error() {
        let mut buf = frame(&FromGame {
            msg: Some(from_game::Msg::Hello(Hello {
                token: "abc".into(),
                pid: 1,
            })),
        });
        buf.pop();
        assert!(read_message::<FromGame>(&mut buf.as_slice()).is_err());
    }
}
