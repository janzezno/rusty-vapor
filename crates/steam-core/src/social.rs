//! Friends while signed in. Keeps the friends list current from Steam's
//! messages, fetches avatars and the names of games friends play, sets the
//! player's status, sends and answers friend requests, and chats.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use steam_net::cm::HttpClient;
use steam_net::eresult;
use steam_net::{Connection, Packet};
use steam_proto::{
    CFriendMessagesAckMessageNotification, CFriendMessagesGetRecentMessagesRequest,
    CFriendMessagesGetRecentMessagesResponse, CFriendMessagesIncomingMessageNotification,
    CFriendMessagesSendMessageRequest, CFriendMessagesSendMessageResponse,
    CFriendsMessagesGetActiveMessageSessionsRequest, CFriendsMessagesGetActiveMessageSessionsResponse,
    CMsgClientAddFriend, CMsgClientAddFriendResponse, CMsgClientChangeStatus, CMsgClientFriendsList,
    CMsgClientPersonaState, CMsgClientPlayerNicknameList, CMsgClientRemoveFriend, CMsgClientRequestFriendData, EMsg,
    c_friend_messages_get_recent_messages_response::FriendMessage,
};
use tokio::sync::mpsc;

use crate::avatars::Avatars;
use crate::chat::{self, Chats, Incoming};
use crate::friends::{AddTarget, ChatView, Friends, FriendsView, REQUESTED_FLAGS, Relationship, Status, parse_add};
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
    /// Conversations of this session.
    chats: Chats,
    /// The chat open in the UI. Kept through reconnects.
    open_chat: Option<u64>,
    /// The window has focus: messages in the open chat are read as they come.
    focused: bool,
    #[cfg(target_os = "linux")]
    notifier: crate::notify::Notifier,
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
            chats: Chats::default(),
            open_chat: None,
            focused: true,
            #[cfg(target_os = "linux")]
            notifier: crate::notify::Notifier::spawn(),
            dirty: true,
        }
    }

    /// Called once logged on: shows the player as their status. A session
    /// that never sends a status stays offline to friends.
    pub fn start(&mut self, conn: &Connection) {
        self.friends = Some(Friends::new(conn.steamid().0));
        self.chats = Chats::new(conn.steamid().0);
        if self.status != Status::Offline {
            self.send_status(conn);
            self.fetch_unread(conn);
            if let Some(friend) = self.open_chat {
                self.fetch_history(friend, conn);
            }
        }
        self.dirty = true;
    }

    /// Called when the connection ends. What friends do is unknown until the next logon.
    pub fn stop(&mut self) {
        self.friends = None;
        self.chats = Chats::default();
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
            if was == Status::Offline && self.friends.is_some() {
                self.fetch_unread(conn);
            }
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
        if self.friends.is_none() {
            return false;
        }
        if matches!(packet.emsg, EMsg::ServiceMethod | EMsg::ServiceMethodSendToClient) {
            return self.on_service(packet, conn);
        }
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

    /// Handles a service notification Steam pushed. Returns false for ones
    /// that aren't about chats.
    fn on_service(&mut self, packet: &Packet, conn: &Connection) -> bool {
        match packet.header.target_job_name() {
            "FriendMessagesClient.IncomingMessage#1" => {
                let note = match packet.decode_body::<CFriendMessagesIncomingMessageNotification>() {
                    Ok(note) => note,
                    Err(err) => {
                        tracing::warn!(%err, "bad chat message");
                        return true;
                    }
                };
                let friend = note.steamid_friend();
                match self.chats.incoming(&note, Instant::now()) {
                    Incoming::Message(text) => {
                        if self.focused && self.open_chat == Some(friend) {
                            self.read(friend, conn);
                        } else if !self.focused {
                            self.notify(friend, &text);
                        }
                    }
                    Incoming::Echo => self.close_notification(friend),
                    Incoming::Typing => {}
                    Incoming::Ignored => return true,
                }
                self.dirty = true;
                true
            }
            "FriendMessagesClient.NotifyAckMessageEcho#1" => {
                match packet.decode_body::<CFriendMessagesAckMessageNotification>() {
                    Ok(ack) => {
                        let friend = ack.steamid_partner();
                        if self.chats.read_elsewhere(friend) {
                            self.close_notification(friend);
                            self.dirty = true;
                        }
                    }
                    Err(err) => tracing::warn!(%err, "bad chat read notice"),
                }
                true
            }
            _ => false,
        }
    }

    /// Opens the chat with `friend` (`None`: back to the list). Opening a
    /// chat loads what Steam keeps of it and reads it.
    pub fn open_chat(&mut self, friend: Option<u64>, conn: Option<&Connection>) {
        self.open_chat = friend;
        self.dirty = true;
        if let (Some(friend), Some(conn), Some(_)) = (friend, conn, &self.friends) {
            self.fetch_history(friend, conn);
            if self.focused {
                self.read(friend, conn);
            }
        }
    }

    /// The window gained or lost focus. Coming back reads the open chat.
    pub fn set_focused(&mut self, focused: bool, conn: Option<&Connection>) {
        self.focused = focused;
        if let (true, Some(friend), Some(conn)) = (focused, self.open_chat, conn) {
            self.read(friend, conn);
        }
    }

    /// Sends a chat message to `friend`.
    pub fn send_message(&mut self, friend: u64, text: &str, conn: Option<&Connection>) {
        let text = text.trim();
        let Some(conn) = conn.filter(|_| self.friends.is_some() && !text.is_empty()) else {
            return;
        };
        let id = self.chats.send(friend, text, unix_now());
        self.read(friend, conn);
        self.dirty = true;
        let request = CFriendMessagesSendMessageRequest {
            steamid: Some(friend),
            chat_entry_type: Some(chat::entry::TEXT),
            message: Some(text.to_owned()),
            contains_bbcode: Some(true),
            // The player's other clients show it too.
            echo_to_sender: Some(true),
            ..Default::default()
        };
        let (conn, done) = (conn.clone(), self.fetched_tx.clone());
        tokio::spawn(async move {
            let reply = conn
                .call_service::<CFriendMessagesSendMessageResponse>("FriendMessages.SendMessage#1", &request)
                .await;
            let confirmed = match reply {
                Ok(reply) => Some((
                    reply.server_timestamp(),
                    reply.ordinal(),
                    reply.modified_message().to_owned(),
                )),
                Err(err) => {
                    tracing::warn!(%err, "could not send a chat message");
                    None
                }
            };
            let _ = done.send(Fetched::Sent { friend, id, confirmed });
        });
    }

    /// Tells `friend` the player is typing, at most every few seconds.
    pub fn typing(&mut self, friend: u64, conn: Option<&Connection>) {
        let Some(conn) = conn.filter(|_| self.friends.is_some()) else {
            return;
        };
        if !self.chats.should_send_typing(friend, Instant::now()) {
            return;
        }
        let request = CFriendMessagesSendMessageRequest {
            steamid: Some(friend),
            chat_entry_type: Some(chat::entry::TYPING),
            ..Default::default()
        };
        let conn = conn.clone();
        tokio::spawn(async move {
            let reply = conn
                .call_service::<CFriendMessagesSendMessageResponse>("FriendMessages.SendMessage#1", &request)
                .await;
            if let Err(err) = reply {
                tracing::debug!(%err, "could not send typing");
            }
        });
    }

    /// Marks the chat with `friend` read, here and on Steam.
    fn read(&mut self, friend: u64, conn: &Connection) {
        self.close_notification(friend);
        let Some(time) = self.chats.read(friend) else { return };
        self.dirty = true;
        let ack = CFriendMessagesAckMessageNotification {
            steamid_partner: Some(friend),
            timestamp: Some(if time == 0 { unix_now() } else { time }),
        };
        if let Err(err) = conn.notify_service("FriendMessages.AckMessage#1", &ack) {
            tracing::warn!(%err, "could not mark a chat read");
        }
    }

    fn fetch_history(&mut self, friend: u64, conn: &Connection) {
        if !self.chats.ask_history(friend) {
            return;
        }
        let request = CFriendMessagesGetRecentMessagesRequest {
            steamid1: Some(conn.steamid().0),
            steamid2: Some(friend),
            count: Some(HISTORY_COUNT),
            most_recent_conversation: Some(false),
            bbcode_format: Some(true),
            ..Default::default()
        };
        let (conn, done) = (conn.clone(), self.fetched_tx.clone());
        tokio::spawn(async move {
            let reply = conn
                .call_service::<CFriendMessagesGetRecentMessagesResponse>(
                    "FriendMessages.GetRecentMessages#1",
                    &request,
                )
                .await;
            let messages = reply
                .map(|r| r.messages)
                .inspect_err(|err| tracing::warn!(%err, "could not load a chat's history"))
                .ok();
            let _ = done.send(Fetched::History(friend, messages));
        });
    }

    /// Asks Steam which chats have unread messages.
    fn fetch_unread(&self, conn: &Connection) {
        let request = CFriendsMessagesGetActiveMessageSessionsRequest {
            only_sessions_with_messages: Some(true),
            ..Default::default()
        };
        let (conn, done) = (conn.clone(), self.fetched_tx.clone());
        tokio::spawn(async move {
            let reply = conn
                .call_service::<CFriendsMessagesGetActiveMessageSessionsResponse>(
                    "FriendMessages.GetActiveMessageSessions#1",
                    &request,
                )
                .await;
            match reply {
                Ok(reply) => {
                    let sessions = reply
                        .message_sessions
                        .iter()
                        .map(|s| (s.accountid_friend(), s.unread_message_count(), s.last_message()))
                        .collect();
                    let _ = done.send(Fetched::Unread(sessions));
                }
                Err(err) => tracing::info!(%err, "could not ask for unread chats"),
            }
        });
    }

    /// Shows a message as a desktop notification, one per friend.
    fn notify(&self, friend: u64, text: &str) {
        #[cfg(target_os = "linux")]
        {
            let name = self
                .friends
                .as_ref()
                .and_then(|f| f.display_name(friend))
                .unwrap_or("A friend");
            let body: String = text.chars().take(NOTIFICATION_CHARS).collect();
            self.notifier.show(friend, name, &body);
        }
        #[cfg(not(target_os = "linux"))]
        let _ = (friend, text);
    }

    fn close_notification(&self, friend: u64) {
        #[cfg(target_os = "linux")]
        self.notifier.close(friend);
        #[cfg(not(target_os = "linux"))]
        let _ = friend;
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

    /// Waits for something fetched in the background to arrive (an avatar,
    /// game names, a looked-up profile, chat history), or for a friend's
    /// "typing…" to run out.
    pub async fn fetched(&mut self, conn: &Connection) {
        let typing_end = self.chats.next_typing_end(Instant::now());
        // Never used when `typing_end` is `None`.
        let typing_end = typing_end.unwrap_or_else(|| Instant::now() + Duration::from_secs(3600));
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
                Fetched::History(friend, messages) => self.chats.history(friend, messages.as_deref()),
                Fetched::Unread(sessions) => {
                    self.chats.unread_from_steam(sessions);
                    // Steam may count the open chat as unread.
                    if let (true, Some(friend)) = (self.focused, self.open_chat) {
                        self.read(friend, conn);
                    }
                }
                Fetched::Sent { friend, id, confirmed } => self.chats.sent(friend, id, confirmed),
            },
            () = tokio::time::sleep_until(typing_end.into()), if self.chats.next_typing_end(Instant::now()).is_some() => {}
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
                let mut rows = friends.rows(relationship, game_name, avatar);
                for row in &mut rows {
                    row.unread = self.chats.unread(row.steamid);
                }
                rows
            }
        };
        let friend_rows = rows(Relationship::Friend);
        let now = Instant::now();
        let chat = self.open_chat.and_then(|id| {
            let friend = friend_rows.iter().find(|f| f.steamid == id)?.clone();
            Some(ChatView {
                friend,
                messages: self.chats.messages(id).cloned().collect(),
                typing: self.chats.is_typing(id, now),
                history: self.chats.history_state(id),
            })
        });
        Arc::new(FriendsView {
            online: true,
            status: self.status,
            me: friends.me(avatar),
            friends: friend_rows,
            requests: rows(Relationship::RequestReceived),
            sent: rows(Relationship::RequestSent),
            notice: self.notice.clone(),
            chat,
        })
    }
}

/// How many messages of a chat's history are asked for when it opens.
const HISTORY_COUNT: u32 = 50;
/// The longest message text a notification shows.
#[cfg(target_os = "linux")]
const NOTIFICATION_CHARS: usize = 300;

fn unix_now() -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as u32)
}

/// What a background task found.
enum Fetched {
    GameNames(Vec<(u32, String)>),
    /// The SteamID behind a custom profile URL, or why there is none.
    Profile(Result<u64, String>),
    /// A chat's history; `None` if Steam didn't give it.
    History(u64, Option<Vec<FriendMessage>>),
    /// Chats with unread messages: (account id, unread, time of the last message).
    Unread(Vec<(u32, u32, u32)>),
    /// Steam's answer to a sent message: its time, ordinal and text, or
    /// `None` if it wasn't sent.
    Sent {
        friend: u64,
        id: u64,
        confirmed: Option<(u32, u32, String)>,
    },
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
