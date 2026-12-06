//! Friends while signed in. Keeps the friends list current from Steam's
//! messages, fetches avatars and the names of games friends play, sets the
//! player's status, and sends and answers friend requests.

use std::collections::HashMap;
use std::sync::Arc;

use steam_net::cm::HttpClient;
use steam_net::eresult;
use steam_net::{Connection, Packet};
use steam_proto::{
    CMsgClientAddFriend, CMsgClientAddFriendResponse, CMsgClientChangeStatus, CMsgClientFriendsList,
    CMsgClientPersonaState, CMsgClientPlayerNicknameList, CMsgClientRemoveFriend, CMsgClientRequestFriendData, EMsg,
};
use tokio::sync::mpsc;

use crate::avatars::Avatars;
use crate::friends::{AddTarget, Friends, FriendsView, REQUESTED_FLAGS, Relationship, Status, parse_add};
use crate::library::{self, OwnedApp};
use crate::vdf::Vdf;

pub struct Social {
    http: HttpClient,
    status: Status,
    /// `Some` while signed in.
    friends: Option<Friends>,
    avatars: Avatars,
    /// Names of games friends play that aren't in the library. `None`: being
    /// looked up, or Steam has no name.
    game_names: HashMap<u32, Option<String>>,
    fetched_tx: mpsc::UnboundedSender<Fetched>,
    fetched_rx: mpsc::UnboundedReceiver<Fetched>,
    /// Who the player last asked to add, until Steam answers.
    adding: Option<u64>,
    /// How the last "add friend" went.
    notice: Option<String>,
    /// The UI hasn't seen the latest view.
    dirty: bool,
}

impl Social {
    pub fn new(http: HttpClient, status: Status) -> Self {
        let (fetched_tx, fetched_rx) = mpsc::unbounded_channel();
        Social {
            http,
            status,
            friends: None,
            avatars: Avatars::new(),
            game_names: HashMap::new(),
            fetched_tx,
            fetched_rx,
            adding: None,
            notice: None,
            dirty: true,
        }
    }

    /// Called once logged on: shows the player as their status. A session
    /// that never sends a status stays offline to friends.
    pub fn start(&mut self, conn: &Connection) {
        self.friends = Some(Friends::new(conn.steamid().0));
        if self.status != Status::Offline {
            self.send_status(conn);
        }
        self.dirty = true;
    }

    /// Called when the connection ends. What friends do is unknown until the next logon.
    pub fn stop(&mut self) {
        self.friends = None;
        self.adding = None;
        self.notice = None;
        self.dirty = true;
    }

    /// Sets the status. Returns true when the connection must be made again
    /// for it to apply: Steam answers "offline" from an online session with
    /// "online", so going offline means logging on again without a status.
    #[must_use]
    pub fn set_status(&mut self, status: Status, conn: Option<&Connection>) -> bool {
        let was = std::mem::replace(&mut self.status, status);
        tokio::task::spawn_blocking(move || status.save(Status::path().as_deref()));
        self.dirty = true;
        let Some(conn) = conn else { return false };
        if status == Status::Offline {
            was != Status::Offline
        } else {
            self.send_status(conn);
            false
        }
    }

    fn send_status(&self, conn: &Connection) {
        let body = CMsgClientChangeStatus {
            persona_state: Some(self.status.persona_state()),
            persona_set_by_user: Some(true),
            ..Default::default()
        };
        if let Err(err) = conn.send(EMsg::ClientChangeStatus, &body) {
            tracing::warn!(%err, "could not set the friends status");
        }
    }

    /// Handles a friends message. Returns false for other messages.
    pub fn on_packet(&mut self, packet: &Packet, conn: &Connection, library: &[OwnedApp]) -> bool {
        let Some(friends) = &mut self.friends else {
            return false;
        };
        let changed = match packet.emsg {
            EMsg::ClientFriendsList => match packet.decode_body::<CMsgClientFriendsList>() {
                Ok(list) => {
                    let unknown = friends.apply_list(&list);
                    if !unknown.is_empty() {
                        let request = CMsgClientRequestFriendData {
                            persona_state_requested: Some(REQUESTED_FLAGS),
                            friends: unknown,
                        };
                        if let Err(err) = conn.send(EMsg::ClientRequestFriendData, &request) {
                            tracing::warn!(%err, "could not ask for friends' data");
                        }
                    }
                    true
                }
                Err(err) => {
                    tracing::warn!(%err, "bad friends list");
                    false
                }
            },
            EMsg::ClientPersonaState => match packet.decode_body::<CMsgClientPersonaState>() {
                Ok(state) => friends.apply_persona(&state),
                Err(err) => {
                    tracing::warn!(%err, "bad persona state");
                    false
                }
            },
            EMsg::ClientAddFriendResponse => match packet.decode_body::<CMsgClientAddFriendResponse>() {
                Ok(reply) => {
                    let id = reply.steam_id_added();
                    // Answers to accepting a request need no words; the list changes.
                    if self.adding.is_some_and(|adding| adding == id || id == 0) {
                        self.adding = None;
                        self.notice = Some(add_result(&reply));
                    }
                    true
                }
                Err(err) => {
                    tracing::warn!(%err, "bad add-friend reply");
                    false
                }
            },
            EMsg::ClientPlayerNicknameList => match packet.decode_body::<CMsgClientPlayerNicknameList>() {
                Ok(list) => friends.apply_nicknames(&list),
                Err(err) => {
                    tracing::warn!(%err, "bad nickname list");
                    false
                }
            },
            _ => return false,
        };
        if changed {
            self.dirty = true;
            self.fetch_missing(conn, library);
        }
        true
    }

    /// Starts fetching avatars and game names that aren't known yet.
    fn fetch_missing(&mut self, conn: &Connection, library: &[OwnedApp]) {
        let Some(friends) = &self.friends else { return };
        if self.avatars.want(friends.avatars(), &self.http) {
            self.dirty = true;
        }

        let mut unknown: Vec<u32> = friends
            .apps_played()
            .filter(|id| !self.game_names.contains_key(id) && !library.iter().any(|a| a.appid == *id))
            .collect();
        unknown.sort_unstable();
        unknown.dedup();
        if unknown.is_empty() {
            return;
        }
        for &id in &unknown {
            self.game_names.insert(id, None);
        }
        let (conn, names) = (conn.clone(), self.fetched_tx.clone());
        tokio::spawn(async move {
            match library::app_infos(&conn, &unknown).await {
                Ok(infos) => {
                    let found = infos
                        .into_iter()
                        .filter_map(|(id, info)| {
                            let name = info.path(&["common", "name"]).and_then(Vdf::as_str)?;
                            Some((id, name.to_owned()))
                        })
                        .collect();
                    let _ = names.send(Fetched::GameNames(found));
                }
                Err(err) => tracing::info!(%err, "could not look up the names of games friends play"),
            }
        });
    }

    /// Waits for an avatar, game names or a looked-up profile to arrive.
    pub async fn fetched(&mut self, conn: &Connection) {
        tokio::select! {
            () = self.avatars.downloaded() => {}
            Some(fetched) = self.fetched_rx.recv() => match fetched {
                Fetched::GameNames(names) => {
                    for (id, name) in names {
                        self.game_names.insert(id, Some(name));
                    }
                }
                Fetched::Profile(Ok(id)) => self.request(id, conn),
                Fetched::Profile(Err(message)) => self.notice = Some(message),
            },
        }
        self.dirty = true;
    }

    /// Sends a friend request to who the player typed: a friend code, a
    /// SteamID or a profile link.
    pub fn add_friend(&mut self, input: &str, conn: Option<&Connection>) {
        self.dirty = true;
        let Some(conn) = conn.filter(|_| self.friends.is_some()) else {
            self.notice = Some("Friends can be added while signed in to Steam.".into());
            return;
        };
        match parse_add(input) {
            Err(message) => self.notice = Some(message.into()),
            Ok(AddTarget::Id(id)) => self.request(id, conn),
            Ok(AddTarget::CustomUrl(name)) => {
                self.notice = Some("Looking up the profile…".into());
                let (http, done) = (self.http.clone(), self.fetched_tx.clone());
                tokio::spawn(async move {
                    let _ = done.send(Fetched::Profile(resolve_custom_url(&http, &name).await));
                });
            }
        }
    }

    fn request(&mut self, id: u64, conn: &Connection) {
        let Some(friends) = &self.friends else { return };
        let name = friends.name(id).unwrap_or("them").to_owned();
        let done = if id == friends.me_id() {
            Some("That's you.".to_owned())
        } else {
            match friends.relationship(id) {
                Some(Relationship::Friend) => Some(format!("You're already friends with {name}.")),
                Some(Relationship::RequestSent) => Some(format!("You already sent {name} a friend request.")),
                Some(Relationship::RequestReceived) => {
                    // Adding someone who asked first accepts their request.
                    send_add(conn, id);
                    Some(format!("You're now friends with {name}."))
                }
                None => None,
            }
        };
        if let Some(message) = done {
            self.notice = Some(message);
            return;
        }
        self.adding = Some(id);
        self.notice = Some("Sending the friend request…".into());
        send_add(conn, id);
    }

    /// Accepts a friend request the player got.
    pub fn accept(&mut self, id: u64, conn: Option<&Connection>) {
        let received = self.friends.as_ref().and_then(|f| f.relationship(id)) == Some(Relationship::RequestReceived);
        if let (true, Some(conn)) = (received, conn) {
            send_add(conn, id);
        }
    }

    /// Ignores a friend request the player got, or takes back one they sent.
    /// Never removes a friend.
    pub fn decline(&mut self, id: u64, conn: Option<&Connection>) {
        let request = matches!(
            self.friends.as_ref().and_then(|f| f.relationship(id)),
            Some(Relationship::RequestReceived | Relationship::RequestSent)
        );
        if let (true, Some(conn)) = (request, conn)
            && let Err(err) = conn.send(EMsg::ClientRemoveFriend, &CMsgClientRemoveFriend { friendid: Some(id) })
        {
            tracing::warn!(%err, "could not answer a friend request");
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// The current view, which the UI then has.
    pub fn take_view(&mut self, library: &[OwnedApp]) -> Arc<FriendsView> {
        self.dirty = false;
        let Some(friends) = &self.friends else {
            return Arc::new(FriendsView {
                status: self.status,
                ..FriendsView::default()
            });
        };
        let game_name = |appid: u32| {
            library
                .iter()
                .find(|a| a.appid == appid)
                .map(|a| a.name.clone())
                .or_else(|| self.game_names.get(&appid).cloned().flatten())
        };
        let avatar = |hash| self.avatars.path(hash);
        // Steam doesn't send friends' states to an offline session: all would look offline.
        let rows = |relationship| {
            if self.status == Status::Offline {
                Vec::new()
            } else {
                friends.rows(relationship, game_name, avatar)
            }
        };
        Arc::new(FriendsView {
            online: true,
            status: self.status,
            me: friends.me(avatar),
            friends: rows(Relationship::Friend),
            requests: rows(Relationship::RequestReceived),
            sent: rows(Relationship::RequestSent),
            notice: self.notice.clone(),
        })
    }
}

/// What a background task found.
enum Fetched {
    GameNames(Vec<(u32, String)>),
    /// The SteamID behind a custom profile URL, or why there is none.
    Profile(Result<u64, String>),
}

/// `ClientAddFriend` both sends a request and accepts one.
fn send_add(conn: &Connection, id: u64) {
    let body = CMsgClientAddFriend {
        steamid_to_add: Some(id),
        ..Default::default()
    };
    if let Err(err) = conn.send(EMsg::ClientAddFriend, &body) {
        tracing::warn!(%err, "could not send a friend request");
    }
}

/// Words for Steam's answer to a friend request.
fn add_result(reply: &CMsgClientAddFriendResponse) -> String {
    let name = reply.persona_name_added().trim();
    let name = if name.is_empty() { "them" } else { name };
    match reply.eresult() {
        eresult::OK => format!("Friend request sent to {name}."),
        // "The target is ignoring the sender."
        41 => format!("Steam didn't send the friend request: {name} is ignoring requests from you."),
        40 => format!("Steam didn't send the friend request: {name} has blocked it."),
        25 => "Steam didn't send the friend request: too many requests. Try again later.".into(),
        code => {
            let why = eresult::name(code).map_or_else(|| format!("error {code}"), str::to_owned);
            format!("Steam didn't send the friend request ({why}).")
        }
    }
}

/// Finds the SteamID behind `steamcommunity.com/id/<name>`, from the
/// profile's public XML. `name` is already checked to be a valid custom URL.
async fn resolve_custom_url(http: &HttpClient, name: &str) -> Result<u64, String> {
    fn failed(err: impl std::fmt::Display) -> String {
        format!("Couldn't look up that profile ({err}).")
    }
    let xml = http
        .get(format!("https://steamcommunity.com/id/{name}/?xml=1"))
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(failed)?
        .text()
        .await
        .map_err(failed)?;
    steamid_in_profile_xml(&xml).ok_or_else(|| "No Steam profile has that link.".into())
}

fn steamid_in_profile_xml(xml: &str) -> Option<u64> {
    const OPEN: &str = "<steamID64>";
    let start = xml.find(OPEN)? + OPEN.len();
    let end = start + xml[start..].find("</steamID64>")?;
    xml[start..end].trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_xml() {
        let xml = "<?xml version=\"1.0\"?><profile><steamID64>76561197960287930</steamID64><steamID><![CDATA[Rabscuttle]]></steamID></profile>";
        assert_eq!(steamid_in_profile_xml(xml), Some(76561197960287930));
        let missing = "<response><error><![CDATA[The specified profile could not be found.]]></error></response>";
        assert_eq!(steamid_in_profile_xml(missing), None);
    }

    #[test]
    fn add_results() {
        let reply = |eresult, name: &str| CMsgClientAddFriendResponse {
            eresult: Some(eresult),
            steam_id_added: Some(1),
            persona_name_added: Some(name.into()),
        };
        assert_eq!(add_result(&reply(1, "Alice")), "Friend request sent to Alice.");
        assert_eq!(add_result(&reply(1, "")), "Friend request sent to them.");
        assert!(add_result(&reply(2, "Alice")).starts_with("Steam didn't send the friend request ("));
        assert_eq!(
            add_result(&reply(41, "Alice")),
            "Steam didn't send the friend request: Alice is ignoring requests from you."
        );
        assert!(add_result(&reply(42, "Alice")).ends_with("(NoMatch)."));
    }
}
