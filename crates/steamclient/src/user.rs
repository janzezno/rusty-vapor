//! `ISteamUser`: who is signed in. Auth tickets aren't available yet.

use std::ffi::{CString, c_char, c_void};

use crate::callbacks;
use crate::interfaces::{Code, Slot, Version};
use crate::session::{self, copy_str};

pub const CODE: Code = &[
    ("GetHSteamUser", get_hsteam_user as Slot),
    ("BLoggedOn", logged_on as Slot),
    ("GetSteamID", get_steam_id as Slot),
    ("GetUserDataFolder", get_user_data_folder as Slot),
    ("GetAvailableVoice", voice_unavailable as Slot),
    ("GetVoice", voice_unavailable as Slot),
    ("DecompressVoice", voice_unavailable as Slot),
    ("BeginAuthSession", begin_auth_session as Slot),
    ("UserHasLicenseForApp", user_has_license_for_app as Slot),
];

extern "C" fn get_hsteam_user(_: *mut c_void) -> i32 {
    callbacks::USER
}

extern "C" fn logged_on(_: *mut c_void) -> bool {
    session::get().logged_on()
}

/// `CSteamID GetSteamID()`: the 64-bit id comes back in `rax`.
extern "C" fn get_steam_id(_: *mut c_void) -> u64 {
    session::get().steamid()
}

/// `bool GetUserDataFolder(char *buffer, int size)`. Creates the folder.
unsafe extern "C" fn get_user_data_folder(_: *mut c_void, buf: *mut c_char, size: i32) -> bool {
    let Some(dir) = session::get().user_data_folder() else {
        return false;
    };
    if let Err(err) = std::fs::create_dir_all(&dir) {
        log!("can't create {}: {err}", dir.display());
    }
    let Ok(dir) = CString::new(dir.into_os_string().into_encoded_bytes()) else {
        return false;
    };
    // SAFETY: the game gives a buffer of `size` bytes.
    let copied = unsafe { copy_str(&dir, buf, size.into()) };
    copied == Some(dir.as_bytes().len())
}

/// `EVoiceResult`: `k_EVoiceResultNotInitialized`, so that no buffer is read as filled.
extern "C" fn voice_unavailable(_: *mut c_void) -> i32 {
    1
}

/// `EBeginAuthSessionResult`: `k_EBeginAuthSessionResultInvalidTicket`.
/// Checking other players' tickets needs Steam's servers (not done yet).
extern "C" fn begin_auth_session(_: *mut c_void) -> i32 {
    1
}

/// `EUserHasLicenseForAppResult UserHasLicenseForApp(CSteamID, AppId_t)`.
extern "C" fn user_has_license_for_app(_: *mut c_void, steamid: u64, appid: u32) -> i32 {
    const HAS_LICENSE: i32 = 0;
    const DOES_NOT_HAVE_LICENSE: i32 = 1;
    const NO_AUTH: i32 = 2;
    let session = session::get();
    if steamid == 0 || steamid != session.steamid() {
        NO_AUTH
    } else if session.owns(appid) {
        HAS_LICENSE
    } else {
        DOES_NOT_HAVE_LICENSE
    }
}

pub const VERSIONS: &[Version] = &[
    Version::new(
        "SteamUser012",
        &[
            "GetHSteamUser",
            "BLoggedOn",
            "GetSteamID",
            "InitiateGameConnection",
            "TerminateGameConnection",
            "TrackAppUsageEvent",
            "GetUserDataFolder",
            "StartVoiceRecording",
            "StopVoiceRecording",
            "GetCompressedVoice",
            "DecompressVoice",
            "GetAuthSessionTicket",
            "BeginAuthSession",
            "EndAuthSession",
            "CancelAuthTicket",
            "UserHasLicenseForApp",
        ],
        CODE,
    ),
    Version::new(
        "SteamUser013",
        &[
            "GetHSteamUser",
            "BLoggedOn",
            "GetSteamID",
            "InitiateGameConnection",
            "TerminateGameConnection",
            "TrackAppUsageEvent",
            "GetUserDataFolder",
            "StartVoiceRecording",
            "StopVoiceRecording",
            "GetAvailableVoice",
            "GetVoice",
            "DecompressVoice",
            "GetAuthSessionTicket",
            "BeginAuthSession",
            "EndAuthSession",
            "CancelAuthTicket",
            "UserHasLicenseForApp",
        ],
        CODE,
    ),
    Version::new(
        "SteamUser014",
        &[
            "GetHSteamUser",
            "BLoggedOn",
            "GetSteamID",
            "InitiateGameConnection",
            "TerminateGameConnection",
            "TrackAppUsageEvent",
            "GetUserDataFolder",
            "StartVoiceRecording",
            "StopVoiceRecording",
            "GetAvailableVoice",
            "GetVoice",
            "DecompressVoice",
            "GetAuthSessionTicket",
            "BeginAuthSession",
            "EndAuthSession",
            "CancelAuthTicket",
            "UserHasLicenseForApp",
            "BIsBehindNAT",
            "AdvertiseGame",
            "RequestEncryptedAppTicket",
            "GetEncryptedAppTicket",
        ],
        CODE,
    ),
    Version::new(
        "SteamUser015",
        &[
            "GetHSteamUser",
            "BLoggedOn",
            "GetSteamID",
            "InitiateGameConnection",
            "TerminateGameConnection",
            "TrackAppUsageEvent",
            "GetUserDataFolder",
            "StartVoiceRecording",
            "StopVoiceRecording",
            "GetAvailableVoice",
            "GetVoice",
            "DecompressVoice",
            "GetVoiceOptimalSampleRate",
            "GetAuthSessionTicket",
            "BeginAuthSession",
            "EndAuthSession",
            "CancelAuthTicket",
            "UserHasLicenseForApp",
            "BIsBehindNAT",
            "AdvertiseGame",
            "RequestEncryptedAppTicket",
            "GetEncryptedAppTicket",
        ],
        CODE,
    ),
    Version::new(
        "SteamUser016",
        &[
            "GetHSteamUser",
            "BLoggedOn",
            "GetSteamID",
            "InitiateGameConnection",
            "TerminateGameConnection",
            "TrackAppUsageEvent",
            "GetUserDataFolder",
            "StartVoiceRecording",
            "StopVoiceRecording",
            "GetAvailableVoice",
            "GetVoice",
            "DecompressVoice",
            "GetVoiceOptimalSampleRate",
            "GetAuthSessionTicket",
            "BeginAuthSession",
            "EndAuthSession",
            "CancelAuthTicket",
            "UserHasLicenseForApp",
            "BIsBehindNAT",
            "AdvertiseGame",
            "RequestEncryptedAppTicket",
            "GetEncryptedAppTicket",
        ],
        CODE,
    ),
    Version::new(
        "SteamUser017",
        &[
            "GetHSteamUser",
            "BLoggedOn",
            "GetSteamID",
            "InitiateGameConnection",
            "TerminateGameConnection",
            "TrackAppUsageEvent",
            "GetUserDataFolder",
            "StartVoiceRecording",
            "StopVoiceRecording",
            "GetAvailableVoice",
            "GetVoice",
            "DecompressVoice",
            "GetVoiceOptimalSampleRate",
            "GetAuthSessionTicket",
            "BeginAuthSession",
            "EndAuthSession",
            "CancelAuthTicket",
            "UserHasLicenseForApp",
            "BIsBehindNAT",
            "AdvertiseGame",
            "RequestEncryptedAppTicket",
            "GetEncryptedAppTicket",
            "GetGameBadgeLevel",
            "GetPlayerSteamLevel",
        ],
        CODE,
    ),
    Version::new(
        "SteamUser018",
        &[
            "GetHSteamUser",
            "BLoggedOn",
            "GetSteamID",
            "InitiateGameConnection",
            "TerminateGameConnection",
            "TrackAppUsageEvent",
            "GetUserDataFolder",
            "StartVoiceRecording",
            "StopVoiceRecording",
            "GetAvailableVoice",
            "GetVoice",
            "DecompressVoice",
            "GetVoiceOptimalSampleRate",
            "GetAuthSessionTicket",
            "BeginAuthSession",
            "EndAuthSession",
            "CancelAuthTicket",
            "UserHasLicenseForApp",
            "BIsBehindNAT",
            "AdvertiseGame",
            "RequestEncryptedAppTicket",
            "GetEncryptedAppTicket",
            "GetGameBadgeLevel",
            "GetPlayerSteamLevel",
            "RequestStoreAuthURL",
        ],
        CODE,
    ),
    Version::new(
        "SteamUser019",
        &[
            "GetHSteamUser",
            "BLoggedOn",
            "GetSteamID",
            "InitiateGameConnection",
            "TerminateGameConnection",
            "TrackAppUsageEvent",
            "GetUserDataFolder",
            "StartVoiceRecording",
            "StopVoiceRecording",
            "GetAvailableVoice",
            "GetVoice",
            "DecompressVoice",
            "GetVoiceOptimalSampleRate",
            "GetAuthSessionTicket",
            "BeginAuthSession",
            "EndAuthSession",
            "CancelAuthTicket",
            "UserHasLicenseForApp",
            "BIsBehindNAT",
            "AdvertiseGame",
            "RequestEncryptedAppTicket",
            "GetEncryptedAppTicket",
            "GetGameBadgeLevel",
            "GetPlayerSteamLevel",
            "RequestStoreAuthURL",
            "BIsPhoneVerified",
            "BIsTwoFactorEnabled",
            "BIsPhoneIdentifying",
            "BIsPhoneRequiringVerification",
        ],
        CODE,
    ),
    Version::new(
        "SteamUser020",
        &[
            "GetHSteamUser",
            "BLoggedOn",
            "GetSteamID",
            "InitiateGameConnection",
            "TerminateGameConnection",
            "TrackAppUsageEvent",
            "GetUserDataFolder",
            "StartVoiceRecording",
            "StopVoiceRecording",
            "GetAvailableVoice",
            "GetVoice",
            "DecompressVoice",
            "GetVoiceOptimalSampleRate",
            "GetAuthSessionTicket",
            "BeginAuthSession",
            "EndAuthSession",
            "CancelAuthTicket",
            "UserHasLicenseForApp",
            "BIsBehindNAT",
            "AdvertiseGame",
            "RequestEncryptedAppTicket",
            "GetEncryptedAppTicket",
            "GetGameBadgeLevel",
            "GetPlayerSteamLevel",
            "RequestStoreAuthURL",
            "BIsPhoneVerified",
            "BIsTwoFactorEnabled",
            "BIsPhoneIdentifying",
            "BIsPhoneRequiringVerification",
            "GetMarketEligibility",
            "GetDurationControl",
        ],
        CODE,
    ),
    Version::new(
        "SteamUser021",
        &[
            "GetHSteamUser",
            "BLoggedOn",
            "GetSteamID",
            "InitiateGameConnection_DEPRECATED",
            "TerminateGameConnection_DEPRECATED",
            "TrackAppUsageEvent",
            "GetUserDataFolder",
            "StartVoiceRecording",
            "StopVoiceRecording",
            "GetAvailableVoice",
            "GetVoice",
            "DecompressVoice",
            "GetVoiceOptimalSampleRate",
            "GetAuthSessionTicket",
            "BeginAuthSession",
            "EndAuthSession",
            "CancelAuthTicket",
            "UserHasLicenseForApp",
            "BIsBehindNAT",
            "AdvertiseGame",
            "RequestEncryptedAppTicket",
            "GetEncryptedAppTicket",
            "GetGameBadgeLevel",
            "GetPlayerSteamLevel",
            "RequestStoreAuthURL",
            "BIsPhoneVerified",
            "BIsTwoFactorEnabled",
            "BIsPhoneIdentifying",
            "BIsPhoneRequiringVerification",
            "GetMarketEligibility",
            "GetDurationControl",
            "BSetDurationControlOnlineState",
        ],
        CODE,
    ),
    Version::new(
        "SteamUser022",
        &[
            "GetHSteamUser",
            "BLoggedOn",
            "GetSteamID",
            "InitiateGameConnection_DEPRECATED",
            "TerminateGameConnection_DEPRECATED",
            "TrackAppUsageEvent",
            "GetUserDataFolder",
            "StartVoiceRecording",
            "StopVoiceRecording",
            "GetAvailableVoice",
            "GetVoice",
            "DecompressVoice",
            "GetVoiceOptimalSampleRate",
            "GetAuthSessionTicket",
            "BeginAuthSession",
            "EndAuthSession",
            "CancelAuthTicket",
            "UserHasLicenseForApp",
            "BIsBehindNAT",
            "AdvertiseGame",
            "RequestEncryptedAppTicket",
            "GetEncryptedAppTicket",
            "GetGameBadgeLevel",
            "GetPlayerSteamLevel",
            "RequestStoreAuthURL",
            "BIsPhoneVerified",
            "BIsTwoFactorEnabled",
            "BIsPhoneIdentifying",
            "BIsPhoneRequiringVerification",
            "GetMarketEligibility",
            "GetDurationControl",
            "BSetDurationControlOnlineState",
        ],
        CODE,
    ),
    Version::new(
        "SteamUser023",
        &[
            "GetHSteamUser",
            "BLoggedOn",
            "GetSteamID",
            "InitiateGameConnection_DEPRECATED",
            "TerminateGameConnection_DEPRECATED",
            "TrackAppUsageEvent",
            "GetUserDataFolder",
            "StartVoiceRecording",
            "StopVoiceRecording",
            "GetAvailableVoice",
            "GetVoice",
            "DecompressVoice",
            "GetVoiceOptimalSampleRate",
            "GetAuthSessionTicket",
            "GetAuthTicketForWebApi",
            "BeginAuthSession",
            "EndAuthSession",
            "CancelAuthTicket",
            "UserHasLicenseForApp",
            "BIsBehindNAT",
            "AdvertiseGame",
            "RequestEncryptedAppTicket",
            "GetEncryptedAppTicket",
            "GetGameBadgeLevel",
            "GetPlayerSteamLevel",
            "RequestStoreAuthURL",
            "BIsPhoneVerified",
            "BIsTwoFactorEnabled",
            "BIsPhoneIdentifying",
            "BIsPhoneRequiringVerification",
            "GetMarketEligibility",
            "GetDurationControl",
            "BSetDurationControlOnlineState",
        ],
        CODE,
    ),
];
