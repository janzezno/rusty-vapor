//! Messages between rusty-vapor and the `steamclient` shim that games load.
//!
//! rusty-vapor listens on a Unix socket. A game it starts gets the socket's
//! path in [`ENV_SOCKET`] and a token in [`ENV_TOKEN`]. The shim inside the
//! game connects, sends [`Hello`] with the token, and gets a [`Session`]: what
//! the shim needs to answer most Steamworks calls on its own. Later changes
//! (signing in or out) follow as more [`ToGame`] messages.
//!
//! Each message is a protobuf, preceded by its length as a little-endian
//! `u32`. This crate only uses `std` and `prost`, so the shim stays small.

use std::io::{self, Read, Write};

use prost::Message;

/// The socket's path, set for games rusty-vapor starts.
pub const ENV_SOCKET: &str = "RUSTY_VAPOR_IPC";
/// The token that ties a connection to the game it was made for.
pub const ENV_TOKEN: &str = "RUSTY_VAPOR_IPC_TOKEN";
/// A larger frame means a broken or hostile peer.
pub const MAX_FRAME: usize = 16 << 20;

/// From the game to rusty-vapor.
#[derive(Clone, PartialEq, Message)]
pub struct FromGame {
    #[prost(oneof = "from_game::Msg", tags = "1")]
    pub msg: Option<from_game::Msg>,
}

pub mod from_game {
    #[derive(Clone, PartialEq, prost::Oneof)]
    pub enum Msg {
        #[prost(message, tag = "1")]
        Hello(super::Hello),
    }
}

/// From rusty-vapor to the game.
#[derive(Clone, PartialEq, Message)]
pub struct ToGame {
    #[prost(oneof = "to_game::Msg", tags = "1, 2")]
    pub msg: Option<to_game::Msg>,
}

pub mod to_game {
    #[derive(Clone, PartialEq, prost::Oneof)]
    pub enum Msg {
        #[prost(message, tag = "1")]
        Session(super::Session),
        #[prost(message, tag = "2")]
        Logon(super::Logon),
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
