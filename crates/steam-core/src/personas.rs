//! Other players' names, for games: who is on a leaderboard, who a game asks
//! about with `RequestUserInformation`.
//!
//! Steam sends a player's name in `ClientPersonaState` after a
//! `ClientRequestFriendData` naming them, whether or not they are a friend.
//! That reply is not tied to the request, so [`PersonaNames`] matches it by
//! SteamID: [`PersonaNames::names`] asks for the names it doesn't have and
//! waits a while for them, and the client hands it every persona state
//! through [`PersonaNames::on_packet`].

use std::collections::{BTreeSet, HashMap};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use game_ipc::Persona;
use steam_net::{Connection, Packet};
use steam_proto::{CMsgClientPersonaState, CMsgClientRequestFriendData, EMsg};
use tokio::sync::mpsc;

use crate::friends::flag;

/// Names kept before the cache starts over. A leaderboard page names a few
/// dozen players, so this is many pages.
const MAX_NAMES: usize = 4096;

/// Names Steam has sent since the program started, and who is waiting for more.
#[derive(Default)]
pub struct PersonaNames {
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    names: HashMap<u64, String>,
    /// Callers of [`PersonaNames::names`] waiting for a name, by SteamID.
    /// Each gets `()` when it comes.
    waiting: HashMap<u64, Vec<mpsc::UnboundedSender<()>>>,
}

impl PersonaNames {
    fn lock(&self) -> MutexGuard<'_, State> {
        // Every change is a single insert or remove, so a poisoned lock is fine.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The names of `steamids`, asking Steam for those not known yet and
    /// waiting up to `wait` for them. Players Steam gave no name for in time
    /// are left out; the order is by SteamID.
    pub async fn names(&self, conn: &Connection, steamids: &[u64], wait: Duration) -> Vec<Persona> {
        let wanted: BTreeSet<u64> = steamids.iter().copied().filter(|&id| id != 0).collect();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut missing = 0;
        let mut ask = Vec::new();
        {
            let mut state = self.lock();
            // Waiters that gave up leave a closed sender behind.
            state.waiting.retain(|_, waiters| {
                waiters.retain(|w| !w.is_closed());
                !waiters.is_empty()
            });
            for &id in &wanted {
                if state.names.contains_key(&id) {
                    continue;
                }
                let waiters = state.waiting.entry(id).or_default();
                // Someone else already asked Steam, and is still waiting.
                if waiters.is_empty() {
                    ask.push(id);
                }
                waiters.push(tx.clone());
                missing += 1;
            }
        }
        drop(tx);
        if !ask.is_empty() {
            let request = CMsgClientRequestFriendData {
                persona_state_requested: Some(flag::PLAYER_NAME),
                friends: ask,
            };
            if let Err(err) = conn.send(EMsg::ClientRequestFriendData, &request) {
                tracing::warn!(%err, "could not ask for players' names");
            }
        }
        if missing > 0 {
            let _ = tokio::time::timeout(wait, async {
                for _ in 0..missing {
                    if rx.recv().await.is_none() {
                        return;
                    }
                }
            })
            .await;
        }
        let state = self.lock();
        wanted
            .into_iter()
            .filter_map(|steamid| {
                let name = state.names.get(&steamid)?.clone();
                Some(Persona { steamid, name })
            })
            .collect()
    }

    /// Takes the names in a `ClientPersonaState` while someone waits for
    /// one. Never consumes the packet: the friends list wants it too.
    pub fn on_packet(&self, packet: &Packet) {
        if packet.emsg != EMsg::ClientPersonaState || self.lock().waiting.is_empty() {
            return;
        }
        match packet.decode_body::<CMsgClientPersonaState>() {
            Ok(message) => self.apply(&message),
            Err(err) => tracing::warn!(%err, "bad persona state"),
        }
    }

    fn apply(&self, message: &CMsgClientPersonaState) {
        let mut state = self.lock();
        for update in &message.friends {
            let (id, Some(name)) = (update.friendid(), update.player_name.as_ref()) else {
                continue;
            };
            if state.names.len() >= MAX_NAMES && !state.names.contains_key(&id) {
                state.names.clear();
            }
            state.names.insert(id, name.clone());
            for waiter in state.waiting.remove(&id).unwrap_or_default() {
                let _ = waiter.send(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use steam_proto::c_msg_client_persona_state::Friend;

    use super::*;

    fn named(id: u64, name: &str) -> Friend {
        Friend {
            friendid: Some(id),
            player_name: Some(name.into()),
            ..Friend::default()
        }
    }

    #[test]
    fn names_wake_whoever_waits_for_them() {
        let names = PersonaNames::default();
        let (tx, mut rx) = mpsc::unbounded_channel();
        names.lock().waiting.insert(7, vec![tx.clone(), tx]);
        names.apply(&CMsgClientPersonaState {
            friends: vec![
                named(7, "Seven"),
                named(8, "Eight"),
                Friend {
                    friendid: Some(9),
                    ..Friend::default()
                },
            ],
            ..CMsgClientPersonaState::default()
        });
        assert_eq!((rx.try_recv(), rx.try_recv()), (Ok(()), Ok(())));
        let state = names.lock();
        assert!(state.waiting.is_empty());
        assert_eq!(state.names.get(&7).map(String::as_str), Some("Seven"));
        assert_eq!(state.names.get(&8).map(String::as_str), Some("Eight"));
        assert!(!state.names.contains_key(&9), "no name, nothing kept");
    }

    #[test]
    fn a_full_cache_starts_over() {
        let names = PersonaNames::default();
        names.lock().names = (1..=MAX_NAMES as u64).map(|id| (id, String::new())).collect();
        names.apply(&CMsgClientPersonaState {
            friends: vec![named(1, "again")],
            ..CMsgClientPersonaState::default()
        });
        assert_eq!(names.lock().names.len(), MAX_NAMES, "a known name is replaced");
        names.apply(&CMsgClientPersonaState {
            friends: vec![named(0xffff, "new")],
            ..CMsgClientPersonaState::default()
        });
        assert_eq!(names.lock().names.len(), 1);
    }
}
