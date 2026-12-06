//! A game's stats and achievements for the signed-in player, from Steam.
//!
//! `ClientGetUserStats` answers with the player's values and the game's
//! schema: binary KeyValues listing each stat by id (its type, API name,
//! default) and, for each achievement block, the achievements that are its
//! bits:
//! ```text
//! "<appid>" { "stats" {
//!     "2" { "type" "INT"  "name" "stat_duties"  "default" 0  "incrementonly" 1 }
//!     "1" { "type" "ACHIEVEMENTS"  "bits" {
//!         "0" { "name" "ACH_WIN"  "display" { "name" { "english" "…" }  "desc" { … }  "hidden" 0 } }
//!     } }
//! } }
//! ```
//! An achievement is unlocked when its bit in the block's value is set.
//! Storing sends the changed values with the `crc_stats` of the last answer,
//! and gets a new one back.

use std::collections::HashMap;

use game_ipc::{Achievement, Stat, StatKind, StatValue, Stats};
use steam_net::{Connection, eresult};
use steam_proto::{
    CMsgClientGetUserStats, CMsgClientGetUserStatsResponse, CMsgClientStoreUserStats2,
    CMsgClientStoreUserStatsResponse, EMsg, c_msg_client_store_user_stats2,
};

use crate::vdf::{self, Vdf};

/// A game's stats as Steam last sent them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GameStats {
    /// Sent back when storing, so Steam knows which values we saw.
    pub crc: u32,
    pub stats: Stats,
}

/// Steam's answer to storing.
#[derive(Debug, Clone, PartialEq)]
pub struct Stored {
    pub eresult: i32,
    /// The new `crc_stats`.
    pub crc: u32,
    pub reverted: Vec<StatValue>,
}

/// The player's stats and achievements in `appid`, achievement texts in `language`.
pub async fn fetch(conn: &Connection, appid: u32, language: &str) -> steam_net::Result<GameStats> {
    let reply: CMsgClientGetUserStatsResponse = conn
        .call(
            EMsg::ClientGetUserStats,
            &CMsgClientGetUserStats {
                game_id: Some(appid.into()),
                crc_stats: Some(0),
                // Never the version Steam has, so the schema always comes.
                schema_local_version: Some(-1),
                steam_id_for_user: Some(conn.steamid().0),
            },
        )
        .await?
        .decode_body()?;
    let crc = reply.crc_stats();
    if reply.eresult() != eresult::OK {
        return Ok(GameStats {
            crc,
            stats: failed(reply.eresult()),
        });
    }
    let values: HashMap<u32, u32> = reply.stats.iter().map(|s| (s.stat_id(), s.stat_value())).collect();
    let unlocks: HashMap<u32, &[u32]> = reply
        .achievement_blocks
        .iter()
        .map(|b| (b.achievement_id(), b.unlock_time.as_slice()))
        .collect();
    let stats = match reply.schema() {
        // A game without stats.
        [] => Stats {
            eresult: eresult::OK,
            ..Stats::default()
        },
        schema => match vdf::parse_binary(schema) {
            Ok((_, schema)) => decode(&schema, &values, &unlocks, language),
            Err(err) => {
                tracing::warn!(appid, %err, "unreadable stats schema");
                failed(FAIL)
            }
        },
    };
    Ok(GameStats { crc, stats })
}

/// Keeps `values` on Steam. `crc` comes from the last [`fetch`] or [`store`].
pub async fn store(conn: &Connection, appid: u32, crc: u32, values: &[StatValue]) -> steam_net::Result<Stored> {
    let me = conn.steamid().0;
    let reply: CMsgClientStoreUserStatsResponse = conn
        .call(
            EMsg::ClientStoreUserStats2,
            &CMsgClientStoreUserStats2 {
                game_id: Some(appid.into()),
                settor_steam_id: Some(me),
                settee_steam_id: Some(me),
                crc_stats: Some(crc),
                explicit_reset: Some(false),
                stats: values
                    .iter()
                    .map(|v| c_msg_client_store_user_stats2::Stats {
                        stat_id: Some(v.id),
                        stat_value: Some(v.value),
                    })
                    .collect(),
            },
        )
        .await?
        .decode_body()?;
    Ok(Stored {
        eresult: reply.eresult(),
        crc: reply.crc_stats(),
        reverted: reply
            .stats_failed_validation
            .iter()
            .map(|s| StatValue {
                id: s.stat_id(),
                value: s.reverted_stat_value(),
            })
            .collect(),
    })
}

/// Puts stored `values` into `stats`, Steam's `reverted` ones over them.
/// Returns the achievements that became unlocked, stamped with `now`.
pub fn apply(stats: &mut Stats, values: &[StatValue], reverted: &[StatValue], now: u32) -> Vec<Achievement> {
    let mut merged: HashMap<u32, u32> = values.iter().map(|v| (v.id, v.value)).collect();
    merged.extend(reverted.iter().map(|v| (v.id, v.value)));
    for stat in &mut stats.stats {
        if let Some(&value) = merged.get(&stat.id) {
            stat.value = value;
        }
    }
    let mut unlocked = Vec::new();
    for a in &mut stats.achievements {
        let Some(&block) = merged.get(&a.block) else { continue };
        let set = block & (1 << a.bit) != 0;
        if set && a.unlock_time == 0 {
            a.unlock_time = now;
            unlocked.push(a.clone());
        } else if !set {
            a.unlock_time = 0;
        }
    }
    unlocked
}

/// `EResult::Fail`.
const FAIL: i32 = 2;

fn failed(eresult: i32) -> Stats {
    Stats {
        eresult,
        ..Stats::default()
    }
}

/// What a schema entry's `type` says it is.
enum Kind {
    Stat(StatKind),
    Achievements,
}

fn kind(entry: &Vdf) -> Option<Kind> {
    let raw = entry.get("type_int").or_else(|| entry.get("type"))?;
    let name = raw.as_str().map(str::to_ascii_uppercase);
    Some(match (name.as_deref(), raw.as_i64()) {
        (Some("INT"), _) | (_, Some(1)) => Kind::Stat(StatKind::Int),
        (Some("FLOAT"), _) | (_, Some(2)) => Kind::Stat(StatKind::Float),
        (Some("AVGRATE"), _) | (_, Some(3)) => Kind::Stat(StatKind::AvgRate),
        (Some("ACHIEVEMENTS" | "GROUPACHIEVEMENTS"), _) | (_, Some(4 | 5)) => Kind::Achievements,
        _ => return None,
    })
}

/// The player's values laid over the schema: every stat and achievement it lists.
pub fn decode(schema: &Vdf, values: &HashMap<u32, u32>, unlocks: &HashMap<u32, &[u32]>, language: &str) -> Stats {
    let mut out = Stats {
        eresult: eresult::OK,
        ..Stats::default()
    };
    for (id, entry) in schema.get("stats").map(Vdf::entries).unwrap_or_default() {
        let Ok(id) = id.parse::<u32>() else { continue };
        match kind(entry) {
            Some(Kind::Stat(kind)) => {
                let Some(name) = entry.get("name").and_then(Vdf::as_str) else {
                    continue;
                };
                let default = entry.get("default").map_or(0, |d| number(d, kind));
                out.stats.push(Stat {
                    id,
                    name: name.to_owned(),
                    kind: kind as i32,
                    value: values.get(&id).copied().unwrap_or(default),
                    default,
                    increment_only: entry.get("incrementonly").and_then(Vdf::as_i64).unwrap_or(0) != 0,
                });
            }
            Some(Kind::Achievements) => {
                let block = values.get(&id).copied().unwrap_or(0);
                let times = unlocks.get(&id).copied().unwrap_or_default();
                for (bit, achievement) in entry.get("bits").map(Vdf::entries).unwrap_or_default() {
                    let bit = achievement
                        .get("bit")
                        .and_then(Vdf::as_i64)
                        .or_else(|| bit.parse().ok())
                        .and_then(|b| u32::try_from(b).ok())
                        .filter(|b| *b < 32);
                    let (Some(bit), Some(name)) = (bit, achievement.get("name").and_then(Vdf::as_str)) else {
                        continue;
                    };
                    let display = achievement.get("display");
                    let time = times.get(bit as usize).copied().unwrap_or(0);
                    // Unlocked with no time known: say so with the earliest time there is.
                    let unlocked = block & (1 << bit) != 0;
                    out.achievements.push(Achievement {
                        name: name.to_owned(),
                        block: id,
                        bit,
                        display_name: text(display.and_then(|d| d.get("name")), language),
                        description: text(display.and_then(|d| d.get("desc")), language),
                        hidden: display.and_then(|d| d.get("hidden")).and_then(Vdf::as_i64).unwrap_or(0) != 0,
                        unlock_time: if time != 0 { time } else { unlocked as u32 },
                    });
                }
            }
            None => {}
        }
    }
    out
}

/// A schema number as a stat value's bits.
fn number(v: &Vdf, kind: StatKind) -> u32 {
    let float = match v {
        Vdf::Int(i) => *i as f64,
        Vdf::Float(f) => f64::from(*f),
        Vdf::Str(s) => s.trim().parse().unwrap_or(0.0),
        Vdf::Map(_) => 0.0,
    };
    match kind {
        StatKind::Int => (float as i32) as u32,
        StatKind::Float | StatKind::AvgRate => (float as f32).to_bits(),
    }
}

/// A display text: either plain, or by language with English to fall back on.
fn text(v: Option<&Vdf>, language: &str) -> String {
    let Some(v) = v else { return String::new() };
    if let Some(s) = v.as_str() {
        return s.to_owned();
    }
    [language, "english"]
        .iter()
        .find_map(|l| v.get(l).and_then(Vdf::as_str))
        .or_else(|| {
            v.entries()
                .iter()
                .find(|(k, _)| k != "token")
                .and_then(|(_, v)| v.as_str())
        })
        .unwrap_or_default()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &str) -> Vdf {
        Vdf::Str(v.into())
    }

    fn map(entries: &[(&str, Vdf)]) -> Vdf {
        Vdf::Map(entries.iter().map(|(k, v)| (k.to_string(), v.clone())).collect())
    }

    /// Shaped like a real schema (911 Operator's, cut down).
    fn schema() -> Vdf {
        let achievement = |name: &str, english: &str, hidden: i64| {
            map(&[
                ("name", s(name)),
                (
                    "display",
                    map(&[
                        ("name", map(&[("english", s(english)), ("token", s("TOKEN"))])),
                        ("desc", map(&[("english", s("Do it")), ("german", s("Mach es"))])),
                        ("hidden", Vdf::Int(hidden)),
                    ]),
                ),
            ])
        };
        map(&[(
            "stats",
            map(&[
                (
                    "1",
                    map(&[
                        (
                            "bits",
                            map(&[
                                ("0", achievement("achiv_heart", "Purple Heart", 1)),
                                ("3", achievement("achiv_field", "Field Medal", 0)),
                            ]),
                        ),
                        ("type", s("ACHIEVEMENTS")),
                    ]),
                ),
                (
                    "2",
                    map(&[
                        ("type", s("INT")),
                        ("name", s("stat_duties")),
                        ("incrementonly", Vdf::Int(1)),
                        ("default", Vdf::Int(0)),
                    ]),
                ),
                (
                    "5",
                    map(&[("type", s("FLOAT")), ("name", s("speed")), ("default", s("1.5"))]),
                ),
                ("6", map(&[("type", s("SOMETHING_NEW")), ("name", s("skipped"))])),
            ]),
        )])
    }

    #[test]
    fn lays_values_over_the_schema() {
        let values = HashMap::from([(1, 0b1001), (2, 7)]);
        let times = [1_700_000_000u32, 0, 0, 0];
        let unlocks = HashMap::from([(1, &times[..])]);
        let stats = decode(&schema(), &values, &unlocks, "german");
        assert_eq!(stats.eresult, eresult::OK);

        assert_eq!(stats.stats.len(), 2);
        let duties = &stats.stats[0];
        assert_eq!((duties.id, duties.name.as_str(), duties.value), (2, "stat_duties", 7));
        assert_eq!(duties.kind, StatKind::Int as i32);
        assert!(duties.increment_only);
        let speed = &stats.stats[1];
        assert_eq!(speed.kind, StatKind::Float as i32);
        assert_eq!(f32::from_bits(speed.value), 1.5, "no value: the default");
        assert_eq!(speed.default, speed.value);

        let [heart, field] = &stats.achievements[..] else {
            panic!("{:?}", stats.achievements)
        };
        assert_eq!((heart.block, heart.bit, heart.unlock_time), (1, 0, 1_700_000_000));
        assert!(heart.hidden);
        assert_eq!(heart.display_name, "Purple Heart", "no German name: English");
        assert_eq!(heart.description, "Mach es");
        // Bit 3 is set, with no time sent.
        assert_eq!(
            (field.name.as_str(), field.bit, field.unlock_time),
            ("achiv_field", 3, 1)
        );
        assert!(!field.hidden);
    }

    #[test]
    fn locked_achievements_and_numbered_types() {
        let schema = map(&[(
            "stats",
            map(&[
                ("3", map(&[("type_int", Vdf::Int(1)), ("name", s("kills"))])),
                (
                    "4",
                    map(&[
                        ("type", Vdf::Int(4)),
                        ("bits", map(&[("31", map(&[("name", s("last"))]))])),
                    ]),
                ),
            ]),
        )]);
        let stats = decode(&schema, &HashMap::new(), &HashMap::new(), "english");
        assert_eq!(stats.stats[0].name, "kills");
        assert_eq!(stats.stats[0].value, 0);
        assert_eq!(stats.achievements[0].bit, 31);
        assert_eq!(stats.achievements[0].unlock_time, 0);
        assert_eq!(stats.achievements[0].display_name, "");
    }

    #[test]
    fn storing_tells_which_achievements_it_unlocked() {
        let times = [1_700_000_000u32];
        let mut stats = decode(
            &schema(),
            &HashMap::from([(1, 1)]),
            &HashMap::from([(1, &times[..])]),
            "english",
        );
        let stored = |id, value| StatValue { id, value };
        // Bit 3 is new, bit 0 was set already; the stat changes too.
        let unlocked = apply(&mut stats, &[stored(1, 0b1001), stored(2, 9)], &[], 5);
        assert_eq!(
            unlocked.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(),
            ["achiv_field"]
        );
        assert_eq!(stats.achievements[1].unlock_time, 5);
        assert_eq!(stats.achievements[0].unlock_time, 1_700_000_000);
        assert_eq!(stats.stats[0].value, 9);
        // Steam refused the stat's value: its own wins. A cleared bit locks again.
        let unlocked = apply(&mut stats, &[stored(1, 0b1000), stored(2, 20)], &[stored(2, 9)], 6);
        assert!(unlocked.is_empty());
        assert_eq!(stats.achievements[0].unlock_time, 0);
        assert_eq!(stats.stats[0].value, 9);
    }

    #[test]
    fn numbers_become_bits_of_the_stat_kind() {
        assert_eq!(number(&Vdf::Int(-3), StatKind::Int), (-3i32) as u32);
        assert_eq!(number(&s("2"), StatKind::Int), 2);
        assert_eq!(number(&Vdf::Int(2), StatKind::Float), 2.0f32.to_bits());
        assert_eq!(number(&Vdf::Float(0.25), StatKind::AvgRate), 0.25f32.to_bits());
    }
}
