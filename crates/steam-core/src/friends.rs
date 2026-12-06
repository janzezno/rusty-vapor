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

/// `EClientPersonaStateFlag` bits: which fields a persona state carries.
mod flag {
    pub const STATUS: u32 = 1;
    pub const PLAYER_NAME: u32 = 2;
    pub const PRESENCE: u32 = 16;
    pub const LAST_SEEN: u32 = 64;
    pub const GAME_EXTRA_INFO: u32 = 256;
}

/// What rusty-vapor asks Steam for about each friend.
pub const REQUESTED_FLAGS: u32 =
    flag::STATUS | flag::PLAYER_NAME | flag::PRESENCE | flag::LAST_SEEN | flag::GAME_EXTRA_INFO;

/// `EFriendRelationship::Friend`.
const FRIEND: u32 = 3;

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

    fn personas(&self) -> impl Iterator<Item = &Persona> {
        self.people
            .values()
            .filter(|p| p.relationship == FRIEND)
            .filter_map(|p| p.persona.as_ref())
            .chain(self.my_persona.as_ref())
    }

    /// The list as the UI shows it: friends only, in game first, then online,
    /// away and offline, each by name.
    pub fn rows(
        &self,
        game_name: impl Fn(u32) -> Option<String>,
        avatar: impl Fn(AvatarHash) -> Option<PathBuf>,
    ) -> Vec<FriendRow> {
        let mut rows: Vec<FriendRow> = self
            .people
            .iter()
            .filter(|(_, p)| p.relationship == FRIEND)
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
                    avatar: persona.avatar.and_then(&avatar),
                    last_seen: (persona.last_logoff != 0).then_some(persona.last_logoff),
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
    /// The avatar file, once downloaded.
    pub avatar: Option<PathBuf>,
    /// Unix time they were last online.
    pub last_seen: Option<u32>,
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
        friends.rows(|appid| (appid == 440).then(|| "Team Fortress 2".into()), |_| None)
    }

    #[test]
    fn list_skips_groups_and_asks_for_new_friends() {
        let mut friends = Friends::new(ME);
        let ask = friends.apply_list(&list(false, &[(ALICE, 3), (BOB, 2), (GROUP, 3)]));
        assert_eq!(ask, vec![ALICE, BOB]);
        // Only friends are listed; Bob's request comes later (PR B).
        assert_eq!(rows(&friends).len(), 1);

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
