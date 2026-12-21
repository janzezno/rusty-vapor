//! A game's leaderboards on Steam: finding or creating one, sending the
//! player's score, and reading entries.
//!
//! Each request names the game in its header (`routing_appid`) as well as in
//! its body; without that, Steam doesn't answer. A score's details travel as
//! little-endian `i32`s packed into bytes.

use game_ipc::{
    DownloadEntries, FindLeaderboard, LeaderboardEntries, LeaderboardEntry, LeaderboardFound, ScoreUploaded,
    UploadScore,
};
use steam_net::{Connection, eresult};
use steam_proto::{
    CMsgClientLbsFindOrCreateLb, CMsgClientLbsFindOrCreateLbResponse, CMsgClientLbsGetLbEntries,
    CMsgClientLbsGetLbEntriesResponse, CMsgClientLbsSetScore, CMsgClientLbsSetScoreResponse, EMsg,
};

/// The most details a score keeps (Steamworks' `k_cLeaderboardDetailsMax`).
pub const MAX_DETAILS: usize = 64;
/// Steamworks' `k_UGCHandleInvalid`: no Workshop file attached.
const NO_UGC: u64 = u64::MAX;
/// `EResult::FileNotFound`.
const FILE_NOT_FOUND: i32 = 9;

/// Finds the leaderboard `req` names in `appid`, creating it if asked to.
/// The answer carries `req.call`.
pub async fn find(conn: &Connection, appid: u32, req: &FindLeaderboard) -> steam_net::Result<LeaderboardFound> {
    let reply: CMsgClientLbsFindOrCreateLbResponse = conn
        .call_for_app(
            EMsg::ClientLBSFindOrCreateLB,
            appid,
            &CMsgClientLbsFindOrCreateLb {
                app_id: Some(appid),
                leaderboard_sort_method: Some(req.sort_method),
                leaderboard_display_type: Some(req.display_type),
                create_if_not_found: Some(req.create),
                leaderboard_name: Some(req.name.clone()),
            },
        )
        .await?
        .decode_body()?;
    Ok(found(req.call, &reply))
}

fn found(call: u64, reply: &CMsgClientLbsFindOrCreateLbResponse) -> LeaderboardFound {
    let mut eresult = reply.eresult();
    // Steam has answered OK with no leaderboard for a name it doesn't know.
    if eresult == eresult::OK && reply.leaderboard_id() == 0 {
        eresult = FILE_NOT_FOUND;
    }
    if eresult != eresult::OK {
        return LeaderboardFound {
            call,
            eresult,
            ..LeaderboardFound::default()
        };
    }
    LeaderboardFound {
        call,
        eresult,
        id: reply.leaderboard_id(),
        name: reply.leaderboard_name().to_owned(),
        entry_count: reply.leaderboard_entry_count(),
        sort_method: reply.leaderboard_sort_method(),
        display_type: reply.leaderboard_display_type(),
    }
}

/// Sends the player's score in `appid` as `req` says. The answer carries `req.call`.
pub async fn upload(conn: &Connection, appid: u32, req: &UploadScore) -> steam_net::Result<ScoreUploaded> {
    let reply: CMsgClientLbsSetScoreResponse = conn
        .call_for_app(
            EMsg::ClientLBSSetScore,
            appid,
            &CMsgClientLbsSetScore {
                app_id: Some(appid),
                leaderboard_id: Some(req.leaderboard),
                score: Some(req.score),
                details: Some(pack(&req.details)),
                upload_score_method: Some(req.method),
            },
        )
        .await?
        .decode_body()?;
    Ok(ScoreUploaded {
        call: req.call,
        eresult: reply.eresult(),
        score_changed: reply.score_changed(),
        rank_previous: reply.global_rank_previous(),
        rank_new: reply.global_rank_new(),
        entry_count: reply.leaderboard_entry_count(),
    })
}

/// Reads the entries `req` asks for in `appid`. The answer carries `req.call`.
pub async fn entries(conn: &Connection, appid: u32, req: &DownloadEntries) -> steam_net::Result<LeaderboardEntries> {
    let reply: CMsgClientLbsGetLbEntriesResponse = conn
        .call_for_app(
            EMsg::ClientLBSGetLBEntries,
            appid,
            &CMsgClientLbsGetLbEntries {
                app_id: Some(appid as i32),
                leaderboard_id: Some(req.leaderboard),
                range_start: Some(req.start),
                range_end: Some(req.end),
                leaderboard_data_request: Some(req.request),
                steamids: req.steamids.clone(),
            },
        )
        .await?
        .decode_body()?;
    Ok(listed(req.call, &reply))
}

fn listed(call: u64, reply: &CMsgClientLbsGetLbEntriesResponse) -> LeaderboardEntries {
    let ok = reply.eresult() == eresult::OK;
    LeaderboardEntries {
        call,
        eresult: reply.eresult(),
        entries: if ok {
            reply
                .entries
                .iter()
                .map(|e| LeaderboardEntry {
                    steamid: e.steam_id_user(),
                    rank: e.global_rank(),
                    score: e.score(),
                    details: unpack(e.details()),
                    ugc: e.ugc_id.unwrap_or(NO_UGC),
                })
                .collect()
        } else {
            Vec::new()
        },
        entry_count: reply.leaderboard_entry_count(),
    }
}

/// Details as Steam stores them, the first [`MAX_DETAILS`] only.
fn pack(details: &[i32]) -> Vec<u8> {
    details.iter().take(MAX_DETAILS).flat_map(|d| d.to_le_bytes()).collect()
}

/// The details in `bytes`; a trailing partial number is dropped.
fn unpack(bytes: &[u8]) -> Vec<i32> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .take(MAX_DETAILS)
        .map(|c| i32::from_le_bytes(*c))
        .collect()
}

#[cfg(test)]
mod tests {
    use steam_proto::c_msg_client_lbs_get_lb_entries_response::Entry;

    use super::*;

    #[test]
    fn details_round_trip_and_are_capped() {
        let details = [1, -2, i32::MAX, i32::MIN];
        assert_eq!(
            pack(&details),
            [1, 0, 0, 0, 254, 255, 255, 255, 255, 255, 255, 127, 0, 0, 0, 128]
        );
        assert_eq!(unpack(&pack(&details)), details);
        assert_eq!(pack(&[7; 100]).len(), MAX_DETAILS * 4);
        assert_eq!(unpack(&[1, 0, 0, 0, 9]), [1]);
    }

    #[test]
    fn a_missing_leaderboard_is_not_found() {
        let reply = CMsgClientLbsFindOrCreateLbResponse {
            eresult: Some(eresult::OK),
            leaderboard_id: Some(0),
            ..Default::default()
        };
        let got = found(5, &reply);
        assert_eq!((got.call, got.eresult, got.id), (5, FILE_NOT_FOUND, 0));

        let reply = CMsgClientLbsFindOrCreateLbResponse {
            eresult: Some(eresult::OK),
            leaderboard_id: Some(42),
            leaderboard_entry_count: Some(3),
            leaderboard_sort_method: Some(2),
            leaderboard_display_type: Some(1),
            leaderboard_name: Some("Feet Traveled".into()),
        };
        assert_eq!(
            found(6, &reply),
            LeaderboardFound {
                call: 6,
                eresult: eresult::OK,
                id: 42,
                name: "Feet Traveled".into(),
                entry_count: 3,
                sort_method: 2,
                display_type: 1,
            }
        );
    }

    #[test]
    fn entries_keep_their_details_and_ugc() {
        let reply = CMsgClientLbsGetLbEntriesResponse {
            eresult: Some(eresult::OK),
            leaderboard_entry_count: Some(1000),
            entries: vec![
                Entry {
                    steam_id_user: Some(76561197960287930),
                    global_rank: Some(1),
                    score: Some(99),
                    details: Some(pack(&[4, 5])),
                    ugc_id: Some(12),
                },
                Entry {
                    steam_id_user: Some(76561197960287931),
                    global_rank: Some(2),
                    score: Some(98),
                    details: None,
                    ugc_id: None,
                },
            ],
        };
        let got = listed(9, &reply);
        assert_eq!((got.call, got.entry_count), (9, 1000));
        assert_eq!(got.entries[0].details, [4, 5]);
        assert_eq!(got.entries[0].ugc, 12);
        assert_eq!(got.entries[1].rank, 2);
        assert!(got.entries[1].details.is_empty());
        assert_eq!(got.entries[1].ugc, NO_UGC);

        let failed = CMsgClientLbsGetLbEntriesResponse {
            eresult: Some(2),
            ..reply
        };
        assert!(listed(9, &failed).entries.is_empty());
    }
}
