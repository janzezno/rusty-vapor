//! Friends: the list, what each friend is doing, and the player's own status.
//!
//! Steam sends the friends list after logon, then only what changes. What a
//! friend is doing comes in persona states, which may carry only some fields,
//! so they are merged into what is already known.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use steam_net::SteamId;
use steam_net::steamid::ACCOUNT_TYPE_INDIVIDUAL;
use steam_proto::{
    CMsgClientFriendsList, CMsgClientPersonaState, CMsgClientPlayerNicknameList, c_msg_client_persona_state,
};

use crate::chat::{ChatMessage, History};

/// `EClientPersonaStateFlag` bits: which fields a persona state carries.
pub(crate) mod flag {
    pub const STATUS: u32 = 1;
    pub const PLAYER_NAME: u32 = 2;
    pub const PRESENCE: u32 = 16;
    pub const LAST_SEEN: u32 = 64;
    pub const GAME_EXTRA_INFO: u32 = 256;
}

/// What rusty-vapor asks Steam for about each friend.
pub const REQUESTED_FLAGS: u32 =
    flag::STATUS | flag::PLAYER_NAME | flag::PRESENCE | flag::LAST_SEEN | flag::GAME_EXTRA_INFO;

/// Where someone on the friends list stands with the player
/// (`EFriendRelationship`: 2, 3 and 4; other values aren't shown).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Relationship {
    /// They sent the player a friend request.
    RequestReceived,
    Friend,
    /// The player sent them a friend request.
    RequestSent,
}

impl Relationship {
    fn from_raw(raw: u32) -> Option<Self> {
        match raw {
            2 => Some(Relationship::RequestReceived),
            3 => Some(Relationship::Friend),
            4 => Some(Relationship::RequestSent),
            _ => None,
        }
    }

    fn raw(self) -> u32 {
        match self {
            Relationship::RequestReceived => 2,
            Relationship::Friend => 3,
            Relationship::RequestSent => 4,
        }
    }
}

/// `EPersonaState` values.
mod persona {
    pub const OFFLINE: u32 = 0;
    pub const ONLINE: u32 = 1;
    pub const BUSY: u32 = 2;
    pub const AWAY: u32 = 3;
    pub const SNOOZE: u32 = 4;
    pub const INVISIBLE: u32 = 7;
}

/// The status the player picks, as shown to friends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Status {
    #[default]
    Online,
    Away,
    /// Online, but shown to friends as offline.
    Invisible,
    /// Signed out of friends: no state is shown, and nobody can message.
    Offline,
}

impl Status {
    pub const ALL: [Status; 4] = [Status::Online, Status::Away, Status::Invisible, Status::Offline];

    pub(crate) fn persona_state(self) -> u32 {
        match self {
            Status::Online => persona::ONLINE,
            Status::Away => persona::AWAY,
            Status::Invisible => persona::INVISIBLE,
            Status::Offline => persona::OFFLINE,
        }
    }

    fn word(self) -> &'static str {
        match self {
            Status::Online => "online",
            Status::Away => "away",
            Status::Invisible => "invisible",
            Status::Offline => "offline",
        }
    }

    fn from_word(word: &str) -> Option<Self> {
        Status::ALL.into_iter().find(|s| s.word() == word.trim())
    }

    /// The status picked last time, from `path`. Online if there is none.
    pub(crate) fn load(path: Option<&Path>) -> Self {
        path.and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|text| Status::from_word(&text))
            .unwrap_or_default()
    }

    pub(crate) fn save(self, path: Option<&Path>) {
        let Some(path) = path else { return };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Err(err) = std::fs::write(path, self.word()) {
            tracing::warn!(%err, "could not save the friends status");
        }
    }

    /// Where the status is kept: `<data dir>/rusty-vapor/status`.
    pub(crate) fn path() -> Option<PathBuf> {
        Some(crate::dirs::app_data_dir()?.join("status"))
    }
}

impl std::fmt::Display for Status {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Status::Online => "Online",
            Status::Away => "Away",
            Status::Invisible => "Invisible",
            Status::Offline => "Offline",
        })
    }
}

/// A Steam avatar, named by the SHA-1 of its image.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AvatarHash(pub [u8; 20]);

impl AvatarHash {
    /// `None` for a missing or all-zero hash (no avatar set).
    fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let hash: [u8; 20] = bytes.try_into().ok()?;
        (hash != [0; 20]).then_some(AvatarHash(hash))
    }

    pub fn hex(&self) -> String {
        self.0.iter().map(|b| format!("{b:02x}")).collect()
    }
}

/// What Steam has told us about one person.
#[derive(Debug, Clone, Default, PartialEq)]
struct Persona {
    name: String,
    state: u32,
    /// The Steam app being played, or 0.
    appid: u32,
    /// The name of a non-Steam game being played, from Steam.
    game_name: String,
    avatar: Option<AvatarHash>,
    /// Unix time of the last sign-out, or 0.
    last_logoff: u32,
}

impl Persona {
    /// Takes the fields `update` carries. Returns whether anything changed.
    fn merge(&mut self, update: &c_msg_client_persona_state::Friend) -> bool {
        let before = self.clone();
        if let Some(name) = &update.player_name {
            self.name.clone_from(name);
        }
        if let Some(state) = update.persona_state {
            self.state = state;
        }
        if let Some(hash) = &update.avatar_hash {
            self.avatar = AvatarHash::from_bytes(hash);
        }
        if let Some(time) = update.last_logoff {
            self.last_logoff = time;
        }
        // Updates leave the game out when it hasn't changed; an ended game is sent as 0.
        let appid = update.game_played_app_id.or(update.gameid.map(app_of_game));
        if let Some(appid) = appid {
            self.appid = appid;
            if appid == 0 && update.game_name.is_none() {
                self.game_name.clear();
            }
        }
        if let Some(name) = &update.game_name {
            self.game_name.clone_from(name);
        }
        if self.state == persona::OFFLINE {
            self.appid = 0;
            self.game_name.clear();
        }
        *self != before
    }

    fn playing(&self) -> bool {
        self.appid != 0 || !self.game_name.is_empty()
    }
}

/// The Steam app of a `CGameID`: its low 24 bits, when its type (bits 24–31)
/// is an app. Mods and non-Steam shortcuts have none.
fn app_of_game(gameid: u64) -> u32 {
    if (gameid >> 24) & 0xFF == 0 {
        (gameid & 0xFF_FFFF) as u32
    } else {
        0
    }
}

#[derive(Debug, Clone, Default)]
struct Person {
    relationship: u32,
    /// `None` until Steam sends a persona state.
    persona: Option<Persona>,
}

/// The friends list and what is known about each friend.
#[derive(Debug, Default)]
pub struct Friends {
    me: u64,
    my_persona: Option<Persona>,
    people: HashMap<u64, Person>,
    nicknames: HashMap<u64, String>,
}

impl Friends {
    pub fn new(me: u64) -> Self {
        Friends {
            me,
            ..Friends::default()
        }
    }

    /// Applies a full or partial friends list. Returns the friends to ask
    /// persona data for.
    pub fn apply_list(&mut self, list: &CMsgClientFriendsList) -> Vec<u64> {
        if !list.bincremental() {
            // Everyone not in a full list is gone. What is known about the rest is kept.
            let listed: std::collections::HashSet<u64> = list.friends.iter().map(|f| f.ulfriendid()).collect();
            self.people.retain(|id, _| listed.contains(id));
        }
        for entry in &list.friends {
            let id = entry.ulfriendid();
            if SteamId(id).account_type() != ACCOUNT_TYPE_INDIVIDUAL {
                continue; // groups
            }
            match entry.efriendrelationship() {
                0 => {
                    self.people.remove(&id);
                }
                relationship => self.people.entry(id).or_default().relationship = relationship,
            }
        }
        let mut unknown: Vec<u64> = self
            .people
            .iter()
            .filter(|(_, p)| p.persona.is_none())
            .map(|(&id, _)| id)
            .collect();
        unknown.sort_unstable();
        unknown
    }

    /// Merges a persona state. Returns whether anything shown changed.
    pub fn apply_persona(&mut self, message: &CMsgClientPersonaState) -> bool {
        let flags = message.status_flags();
        let mut changed = false;
        for update in &message.friends {
            let id = update.friendid();
            let persona = if id == self.me {
                self.my_persona.get_or_insert_default()
            } else if let Some(person) = self.people.get_mut(&id) {
                person.persona.get_or_insert_default()
            } else {
                continue; // not someone on the list
            };
            tracing::debug!(
                friend = id,
                flags,
                state = ?update.persona_state,
                appid = ?update.game_played_app_id,
                gameid = ?update.gameid,
                game_name = ?update.game_name,
                "persona update"
            );
            changed |= persona.merge(update);
        }
        changed
    }

    /// Applies the player's nicknames for friends.
    pub fn apply_nicknames(&mut self, list: &CMsgClientPlayerNicknameList) -> bool {
        let before = self.nicknames.clone();
        if !list.incremental() && !list.removal() {
            self.nicknames.clear();
        }
        for entry in &list.nicknames {
            let nickname = entry.nickname().trim();
            if list.removal() || nickname.is_empty() {
                self.nicknames.remove(&entry.steamid());
            } else {
                self.nicknames.insert(entry.steamid(), nickname.to_owned());
            }
        }
        self.nicknames != before
    }

    /// Steam apps friends are playing, to look up their names.
    pub fn apps_played(&self) -> impl Iterator<Item = u32> + '_ {
        self.personas().map(|p| p.appid).filter(|&id| id != 0)
    }

    /// Every avatar that is shown.
    pub fn avatars(&self) -> impl Iterator<Item = AvatarHash> + '_ {
        self.personas().filter_map(|p| p.avatar)
    }

    /// Personas that are shown: friends, requests and the player.
    fn personas(&self) -> impl Iterator<Item = &Persona> {
        self.people
            .values()
            .filter(|p| Relationship::from_raw(p.relationship).is_some())
            .filter_map(|p| p.persona.as_ref())
            .chain(self.my_persona.as_ref())
    }

    pub fn me_id(&self) -> u64 {
        self.me
    }

    /// Where `steamid` stands with the player, if on the list.
    pub fn relationship(&self, steamid: u64) -> Option<Relationship> {
        Relationship::from_raw(self.people.get(&steamid)?.relationship)
    }

    /// The name Steam gave for someone on the list, if known.
    pub fn name(&self, steamid: u64) -> Option<&str> {
        let persona = self.people.get(&steamid)?.persona.as_ref()?;
        Some(persona.name.as_str()).filter(|n| !n.is_empty())
    }

    /// What the player calls `steamid`: their nickname for them, or their name.
    pub fn display_name(&self, steamid: u64) -> Option<&str> {
        self.nicknames
            .get(&steamid)
            .map(String::as_str)
            .or_else(|| self.name(steamid))
    }

    /// The people with `relationship` as the UI shows them: in game first,
    /// then online, away and offline, each by name.
    pub fn rows(
        &self,
        relationship: Relationship,
        game_name: impl Fn(u32) -> Option<String>,
        avatar: impl Fn(AvatarHash) -> Option<PathBuf>,
    ) -> Vec<FriendRow> {
        let mut rows: Vec<FriendRow> = self
            .people
            .iter()
            .filter(|(_, p)| p.relationship == relationship.raw())
            .map(|(&id, p)| {
                let persona = p.persona.clone().unwrap_or_default();
                let nickname = self.nicknames.get(&id).cloned();
                let name = match (&nickname, persona.name.is_empty()) {
                    (Some(nick), _) => nick.clone(),
                    (None, false) => persona.name.clone(),
                    (None, true) => format!("Friend code {}", SteamId(id).account_id()),
                };
                let presence = Presence::of(&persona);
                FriendRow {
                    steamid: id,
                    name,
                    persona_name: nickname.and(Some(persona.name.clone())).filter(|n| !n.is_empty()),
                    presence,
                    playing: (presence == Presence::InGame).then(|| {
                        if !persona.game_name.is_empty() {
                            persona.game_name.clone()
                        } else {
                            game_name(persona.appid).unwrap_or_else(|| "a game".into())
                        }
                    }),
                    playing_appid: (presence == Presence::InGame && persona.appid != 0).then_some(persona.appid),
                    avatar: persona.avatar.and_then(&avatar),
                    last_seen: (persona.last_logoff != 0).then_some(persona.last_logoff),
                    unread: 0,
                }
            })
            .collect();
        rows.sort_by_cached_key(|r| (r.presence, r.name.to_lowercase()));
        rows
    }

    /// The player's own name and avatar, once Steam has sent them.
    pub fn me(&self, avatar: impl Fn(AvatarHash) -> Option<PathBuf>) -> Option<(String, Option<PathBuf>)> {
        let me = self.my_persona.as_ref()?;
        Some((me.name.clone(), me.avatar.and_then(avatar)))
    }
}

/// How a friend shows in the list, in list order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Presence {
    InGame,
    Online,
    Away,
    Busy,
    Offline,
}

impl Presence {
    fn of(persona: &Persona) -> Self {
        match persona.state {
            persona::OFFLINE | persona::INVISIBLE => Presence::Offline,
            _ if persona.playing() => Presence::InGame,
            persona::AWAY | persona::SNOOZE => Presence::Away,
            persona::BUSY => Presence::Busy,
            _ => Presence::Online, // online, looking to trade or play
        }
    }
}

/// One friend, as the UI shows them.
#[derive(Debug, Clone, PartialEq)]
pub struct FriendRow {
    pub steamid: u64,
    /// The nickname the player gave them, or else their name.
    pub name: String,
    /// Their own name, when `name` is a nickname.
    pub persona_name: Option<String>,
    pub presence: Presence,
    /// What they play, when in game.
    pub playing: Option<String>,
    /// The Steam app they play, when it is one.
    pub playing_appid: Option<u32>,
    /// The avatar file, once downloaded.
    pub avatar: Option<PathBuf>,
    /// Unix time they were last online.
    pub last_seen: Option<u32>,
    /// Chat messages from them the player hasn't read.
    pub unread: u32,
}

/// Everything the friends panel shows.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FriendsView {
    /// Signed in to Steam; when false, nothing else is filled in.
    pub online: bool,
    pub status: Status,
    /// The player's own name and avatar.
    pub me: Option<(String, Option<PathBuf>)>,
    /// Empty while the status is Offline: Steam doesn't say what friends do then.
    pub friends: Vec<FriendRow>,
    /// Friend requests the player got, and those they sent. Empty while Offline.
    pub requests: Vec<FriendRow>,
    pub sent: Vec<FriendRow>,
    /// How the last "add friend" went.
    pub notice: Option<String>,
    /// The chat the player has open, if any.
    pub chat: Option<ChatView>,
}

/// An open chat, as the UI shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct ChatView {
    pub friend: FriendRow,
    /// Oldest first.
    pub messages: Vec<ChatMessage>,
    pub typing: bool,
    pub history: History,
}

/// Someone to add, as the player typed them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddTarget {
    Id(u64),
    /// A custom profile link (`steamcommunity.com/id/<name>`), looked up online.
    CustomUrl(String),
}

const HOW_TO_ADD: &str = "Enter a friend code, a SteamID or a steamcommunity.com profile link.";

/// Reads a friend code (the number Steam shows as "Your Friend Code"), a
/// SteamID64, or a steamcommunity.com `/profiles/` or `/id/` link.
pub fn parse_add(input: &str) -> Result<AddTarget, &'static str> {
    let text = input.trim();
    let link = text
        .strip_prefix("https://")
        .or_else(|| text.strip_prefix("http://"))
        .unwrap_or(text);
    let link = link.strip_prefix("www.").unwrap_or(link);
    if let Some(path) = link.strip_prefix("steamcommunity.com/") {
        let mut parts = path.split(['/', '?', '#']);
        return match (parts.next(), parts.next()) {
            (Some("profiles"), Some(id)) => id
                .parse()
                .ok()
                .filter(|&id| is_person(id))
                .map(AddTarget::Id)
                .ok_or(HOW_TO_ADD),
            (Some("id"), Some(name)) if is_custom_url(name) => Ok(AddTarget::CustomUrl(name.to_owned())),
            _ => Err(HOW_TO_ADD),
        };
    }
    let number: u64 = match text.parse() {
        Ok(n) if text.bytes().all(|b| b.is_ascii_digit()) => n,
        _ => return Err(HOW_TO_ADD),
    };
    if is_person(number) {
        return Ok(AddTarget::Id(number));
    }
    match u32::try_from(number) {
        Ok(code) if code != 0 => Ok(AddTarget::Id(SteamId::INDIVIDUAL_UNKNOWN.0 | u64::from(code))),
        _ => Err(HOW_TO_ADD),
    }
}

/// A person's SteamID64 in the public universe.
fn is_person(id: u64) -> bool {
    let id = SteamId(id);
    id.0 >> 56 == 1 && id.account_type() == ACCOUNT_TYPE_INDIVIDUAL && id.account_id() != 0
}

/// Custom profile URLs are 2–32 letters, digits, `_` or `-`.
fn is_custom_url(name: &str) -> bool {
    (2..=32).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;
    use steam_proto::c_msg_client_friends_list::Friend as ListEntry;
    use steam_proto::c_msg_client_persona_state::Friend as PersonaUpdate;
    use steam_proto::c_msg_client_player_nickname_list::PlayerNickname;

    const ME: u64 = 76561197960265729;
    const ALICE: u64 = 76561197960265730;
    const BOB: u64 = 76561197960265731;
    const GROUP: u64 = 103582791429521408;

    fn list(incremental: bool, entries: &[(u64, u32)]) -> CMsgClientFriendsList {
        CMsgClientFriendsList {
            bincremental: Some(incremental),
            friends: entries
                .iter()
                .map(|&(id, rel)| ListEntry {
                    ulfriendid: Some(id),
                    efriendrelationship: Some(rel),
                })
                .collect(),
            ..Default::default()
        }
    }

    fn persona(flags: u32, update: PersonaUpdate) -> CMsgClientPersonaState {
        CMsgClientPersonaState {
            status_flags: Some(flags),
            friends: vec![update],
        }
    }

    fn named(id: u64, name: &str, state: u32) -> PersonaUpdate {
        PersonaUpdate {
            friendid: Some(id),
            player_name: Some(name.into()),
            persona_state: Some(state),
            avatar_hash: Some(vec![7; 20]),
            ..Default::default()
        }
    }

    fn rows(friends: &Friends) -> Vec<FriendRow> {
        friends.rows(
            Relationship::Friend,
            |appid| (appid == 440).then(|| "Team Fortress 2".into()),
            |_| None,
        )
    }

    #[test]
    fn list_skips_groups_and_asks_for_new_friends() {
        let mut friends = Friends::new(ME);
        let ask = friends.apply_list(&list(false, &[(ALICE, 3), (BOB, 2), (GROUP, 3)]));
        assert_eq!(ask, vec![ALICE, BOB]);
        // Bob sent a request: he is listed apart.
        assert_eq!(rows(&friends).len(), 1);
        assert_eq!(friends.relationship(BOB), Some(Relationship::RequestReceived));
        let requests = friends.rows(Relationship::RequestReceived, |_| None, |_| None);
        assert_eq!(requests[0].steamid, BOB);
        assert_eq!(friends.relationship(GROUP), None);

        friends.apply_persona(&persona(REQUESTED_FLAGS, named(ALICE, "Alice", 1)));
        // An incremental change: Bob becomes a friend; Alice is already known.
        let ask = friends.apply_list(&list(true, &[(BOB, 3)]));
        assert_eq!(ask, vec![BOB]);
        assert_eq!(rows(&friends).len(), 2);

        // Removed by an incremental list, and by a full list without them.
        friends.apply_list(&list(true, &[(BOB, 0)]));
        assert_eq!(rows(&friends).len(), 1);
        friends.apply_list(&list(false, &[]));
        assert!(rows(&friends).is_empty());
    }

    #[test]
    fn partial_persona_keeps_known_fields() {
        let mut friends = Friends::new(ME);
        friends.apply_list(&list(false, &[(ALICE, 3)]));
        assert!(friends.apply_persona(&persona(REQUESTED_FLAGS, named(ALICE, "Alice", 1))));

        // Only the state changes.
        let away = PersonaUpdate {
            friendid: Some(ALICE),
            persona_state: Some(3),
            ..Default::default()
        };
        assert!(friends.apply_persona(&persona(flag::STATUS, away.clone())));
        let row = &rows(&friends)[0];
        assert_eq!(row.name, "Alice");
        assert_eq!(row.presence, Presence::Away);
        assert_eq!(friends.avatars().count(), 1);

        // The same again changes nothing.
        assert!(!friends.apply_persona(&persona(flag::STATUS, away)));
    }

    #[test]
    fn games_start_and_end() {
        let mut friends = Friends::new(ME);
        friends.apply_list(&list(false, &[(ALICE, 3), (BOB, 3)]));
        friends.apply_persona(&persona(REQUESTED_FLAGS, named(ALICE, "Alice", 1)));
        friends.apply_persona(&persona(REQUESTED_FLAGS, named(BOB, "bob", 1)));

        let playing = PersonaUpdate {
            friendid: Some(BOB),
            game_played_app_id: Some(440),
            ..Default::default()
        };
        friends.apply_persona(&persona(flag::STATUS | flag::GAME_EXTRA_INFO, playing));
        let rows_now = rows(&friends);
        assert_eq!(rows_now[0].name, "bob"); // in game sorts first
        assert_eq!(rows_now[0].playing.as_deref(), Some("Team Fortress 2"));
        assert_eq!(rows_now[0].playing_appid, Some(440));
        assert_eq!(friends.apps_played().collect::<Vec<_>>(), vec![440]);

        // An update without game fields keeps the game.
        let rich_presence = PersonaUpdate {
            friendid: Some(BOB),
            persona_state: Some(1),
            ..Default::default()
        };
        friends.apply_persona(&persona(flag::STATUS | flag::GAME_EXTRA_INFO, rich_presence));
        assert_eq!(rows(&friends)[0].presence, Presence::InGame);

        // An ended game is sent as 0.
        let stopped = PersonaUpdate {
            friendid: Some(BOB),
            game_played_app_id: Some(0),
            gameid: Some(0),
            ..Default::default()
        };
        friends.apply_persona(&persona(flag::GAME_EXTRA_INFO, stopped));
        assert_eq!(rows(&friends)[1].presence, Presence::Online);

        // Some updates name the game only by its game id.
        let by_gameid = PersonaUpdate {
            friendid: Some(BOB),
            gameid: Some(440),
            ..Default::default()
        };
        friends.apply_persona(&persona(flag::GAME_EXTRA_INFO, by_gameid));
        assert_eq!(rows(&friends)[0].playing.as_deref(), Some("Team Fortress 2"));

        // A non-Steam game is named by Steam.
        let other = PersonaUpdate {
            friendid: Some(ALICE),
            game_played_app_id: Some(0),
            game_name: Some("Some Mod".into()),
            ..Default::default()
        };
        friends.apply_persona(&persona(flag::GAME_EXTRA_INFO, other));
        assert_eq!(rows(&friends)[0].playing.as_deref(), Some("Some Mod"));
    }

    #[test]
    fn offline_and_invisible_sort_last() {
        let mut friends = Friends::new(ME);
        friends.apply_list(&list(false, &[(ALICE, 3), (BOB, 3)]));
        let mut alice = named(ALICE, "alice", 0);
        alice.last_logoff = Some(1_700_000_000);
        friends.apply_persona(&persona(REQUESTED_FLAGS, alice));
        friends.apply_persona(&persona(REQUESTED_FLAGS, named(BOB, "Zed", 1)));
        let rows = rows(&friends);
        assert_eq!(rows[0].name, "Zed");
        assert_eq!(rows[1].presence, Presence::Offline);
        assert_eq!(rows[1].last_seen, Some(1_700_000_000));
    }

    #[test]
    fn nicknames_replace_names() {
        let mut friends = Friends::new(ME);
        friends.apply_list(&list(false, &[(ALICE, 3)]));
        friends.apply_persona(&persona(REQUESTED_FLAGS, named(ALICE, "xX_alice_Xx", 1)));
        let nick = |removal, incremental, name: &str| CMsgClientPlayerNicknameList {
            removal: Some(removal),
            incremental: Some(incremental),
            nicknames: vec![PlayerNickname {
                steamid: Some(ALICE),
                nickname: Some(name.into()),
            }],
        };
        assert!(friends.apply_nicknames(&nick(false, false, "Alice")));
        let row = &rows(&friends)[0];
        assert_eq!(row.name, "Alice");
        assert_eq!(row.persona_name.as_deref(), Some("xX_alice_Xx"));

        assert!(friends.apply_nicknames(&nick(true, true, "")));
        assert_eq!(rows(&friends)[0].name, "xX_alice_Xx");
        assert_eq!(rows(&friends)[0].persona_name, None);
    }

    #[test]
    fn own_persona_is_kept_apart() {
        let mut friends = Friends::new(ME);
        friends.apply_list(&list(false, &[(ALICE, 3)]));
        assert!(friends.apply_persona(&persona(REQUESTED_FLAGS, named(ME, "Me", 1))));
        assert_eq!(friends.me(|_| None), Some(("Me".into(), None)));
        assert_eq!(rows(&friends).len(), 1);
        // Strangers are ignored.
        assert!(!friends.apply_persona(&persona(REQUESTED_FLAGS, named(BOB, "Bob", 1))));
    }

    #[test]
    fn requests_become_friends_or_go() {
        let mut friends = Friends::new(ME);
        friends.apply_list(&list(false, &[(ALICE, 2), (BOB, 4)]));
        friends.apply_persona(&persona(REQUESTED_FLAGS, named(ALICE, "Alice", 1)));
        assert_eq!(friends.name(ALICE), Some("Alice"));
        // Requests have avatars too.
        assert_eq!(friends.avatars().count(), 1);
        assert_eq!(friends.rows(Relationship::RequestSent, |_| None, |_| None).len(), 1);

        // Alice's request is accepted, Bob's is turned down.
        friends.apply_list(&list(true, &[(ALICE, 3), (BOB, 0)]));
        assert_eq!(friends.relationship(ALICE), Some(Relationship::Friend));
        assert_eq!(friends.relationship(BOB), None);
        assert_eq!(rows(&friends)[0].name, "Alice");
    }

    #[test]
    fn what_can_be_added() {
        let id = |n| Ok(AddTarget::Id(n));
        // A friend code is the account id.
        assert_eq!(parse_add(" 22202 "), id(76561197960287930));
        assert_eq!(parse_add("76561197960287930"), id(76561197960287930));
        for link in [
            "https://steamcommunity.com/profiles/76561197960287930",
            "steamcommunity.com/profiles/76561197960287930/",
            "http://www.steamcommunity.com/profiles/76561197960287930/?l=czech",
        ] {
            assert_eq!(parse_add(link), id(76561197960287930), "{link}");
        }
        assert_eq!(
            parse_add("https://steamcommunity.com/id/gabelogannewell/"),
            Ok(AddTarget::CustomUrl("gabelogannewell".into()))
        );
        for bad in [
            "",
            "0",
            "-5",
            "abc",
            "99999999999",        // too big for a friend code, not a SteamID
            "103582791429521408", // a group
            "https://steamcommunity.com/groups/x",
            "https://steamcommunity.com/id/../../x",
            "https://steamcommunity.com/profiles/abc",
            "https://example.com/profiles/76561197960287930",
        ] {
            assert!(parse_add(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn game_ids() {
        assert_eq!(app_of_game(730), 730);
        // A non-Steam shortcut: type 2, with a CRC in the high bits.
        assert_eq!(app_of_game((0x8123_4567u64 << 32) | (2 << 24)), 0);
    }

    #[test]
    fn avatar_hashes() {
        assert_eq!(AvatarHash::from_bytes(&[0; 20]), None);
        assert_eq!(AvatarHash::from_bytes(&[1; 3]), None);
        let hash = AvatarHash::from_bytes(&[0xab; 20]).unwrap();
        assert_eq!(hash.hex(), "ab".repeat(20));
    }

    #[test]
    fn status_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/status");
        assert_eq!(Status::load(Some(&path)), Status::Online);
        Status::Invisible.save(Some(&path));
        assert_eq!(Status::load(Some(&path)), Status::Invisible);
        assert_eq!(Status::Invisible.persona_state(), 7);
    }
}
