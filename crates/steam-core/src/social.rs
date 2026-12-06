//! Friends while signed in. Keeps the friends list current from Steam's
//! messages, fetches avatars and the names of games friends play, and sets
//! the player's status.

use std::collections::HashMap;
use std::sync::Arc;

use steam_net::cm::HttpClient;
use steam_net::{Connection, Packet};
use steam_proto::{
    CMsgClientChangeStatus, CMsgClientFriendsList, CMsgClientPersonaState, CMsgClientPlayerNicknameList,
    CMsgClientRequestFriendData, EMsg,
};
use tokio::sync::mpsc;

use crate::avatars::Avatars;
use crate::friends::{Friends, FriendsView, REQUESTED_FLAGS, Status};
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
    names_tx: mpsc::UnboundedSender<Vec<(u32, String)>>,
    names_rx: mpsc::UnboundedReceiver<Vec<(u32, String)>>,
    /// The UI hasn't seen the latest view.
    dirty: bool,
}

impl Social {
    pub fn new(http: HttpClient, status: Status) -> Self {
        let (names_tx, names_rx) = mpsc::unbounded_channel();
        Social {
            http,
            status,
            friends: None,
            avatars: Avatars::new(),
            game_names: HashMap::new(),
            names_tx,
            names_rx,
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
        let (conn, names) = (conn.clone(), self.names_tx.clone());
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
                    let _ = names.send(found);
                }
                Err(err) => tracing::info!(%err, "could not look up the names of games friends play"),
            }
        });
    }

    /// Waits for an avatar or game names to arrive.
    pub async fn fetched(&mut self) {
        tokio::select! {
            () = self.avatars.downloaded() => {}
            Some(names) = self.names_rx.recv() => {
                for (id, name) in names {
                    self.game_names.insert(id, Some(name));
                }
            }
        }
        self.dirty = true;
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
        Arc::new(FriendsView {
            online: true,
            status: self.status,
            me: friends.me(avatar),
            // Steam doesn't send friends' states to an offline session: all would look offline.
            friends: if self.status == Status::Offline {
                Vec::new()
            } else {
                friends.rows(game_name, avatar)
            },
        })
    }
}
