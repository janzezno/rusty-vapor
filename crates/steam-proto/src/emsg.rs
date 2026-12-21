//! Message ids (`EMsg`) for the Steam CM protocol.
//!
//! Only the values this client uses are listed. Unknown ids are kept as
//! [`EMsg::Other`] so they can still be logged and passed on.

/// Set on the wire `emsg` value when the message has a protobuf header.
pub const PROTO_MASK: u32 = 0x8000_0000;

macro_rules! emsgs {
    ($($name:ident = $val:literal,)*) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum EMsg {
            $($name,)*
            Other(u32),
        }

        impl EMsg {
            pub const fn from_raw(raw: u32) -> Self {
                match raw & !PROTO_MASK {
                    $($val => EMsg::$name,)*
                    other => EMsg::Other(other),
                }
            }

            pub const fn raw(self) -> u32 {
                match self {
                    $(EMsg::$name => $val,)*
                    EMsg::Other(v) => v,
                }
            }
        }
    };
}

emsgs! {
    Multi = 1,
    ServiceMethod = 146,
    ServiceMethodResponse = 147,
    ServiceMethodCallFromClient = 151,
    ServiceMethodSendToClient = 152,
    ClientHeartBeat = 703,
    ClientLogOff = 706,
    ClientRemoveFriend = 714,
    ClientChangeStatus = 716,
    ClientLogOnResponse = 751,
    ClientLoggedOff = 757,
    ClientPersonaState = 766,
    ClientFriendsList = 767,
    ClientGetUserStats = 818,
    ClientGetUserStatsResponse = 819,
    ClientStoreUserStatsResponse = 821,
    ClientGetAppOwnershipTicket = 857,
    ClientGetAppOwnershipTicketResponse = 858,
    ClientGamesPlayedWithDataBlob = 5410,
    ClientLBSSetScore = 5414,
    ClientLBSSetScoreResponse = 5415,
    ClientLBSFindOrCreateLB = 5416,
    ClientLBSFindOrCreateLBResponse = 5417,
    ClientLBSGetLBEntries = 5418,
    ClientLBSGetLBEntriesResponse = 5419,
    ClientTicketAuthComplete = 5429,
    ClientAuthList = 5432,
    ClientGetDepotDecryptionKey = 5438,
    ClientGetDepotDecryptionKeyResponse = 5439,
    ClientNewLoginKey = 5463,
    ClientStoreUserStats2 = 5466,
    ClientAccountInfo = 768,
    ClientGameConnectTokens = 779,
    ClientLicenseList = 780,
    ClientAddFriend = 791,
    ClientAddFriendResponse = 792,
    ClientRequestFriendData = 815,
    ClientServerUnavailable = 5500,
    ClientLogon = 5514,
    ClientAuthListAck = 5575,
    ClientPlayerNicknameList = 5587,
    ClientPICSChangesSinceRequest = 8901,
    ClientPICSChangesSinceResponse = 8902,
    ClientPICSProductInfoRequest = 8903,
    ClientPICSProductInfoResponse = 8904,
    ClientPICSAccessTokenRequest = 8905,
    ClientPICSAccessTokenResponse = 8906,
    ClientHello = 9805,
    ServiceMethodCallFromClientNonAuthed = 9804,
}

impl From<u32> for EMsg {
    fn from(raw: u32) -> Self {
        EMsg::from_raw(raw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_proto_mask() {
        assert_eq!(EMsg::from_raw(751 | PROTO_MASK), EMsg::ClientLogOnResponse);
        assert_eq!(EMsg::ClientLogon.raw(), 5514);
        assert_eq!(EMsg::from_raw(42), EMsg::Other(42));
    }
}
