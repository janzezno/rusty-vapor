//! `ISteamUtils`: the app id, time, country and language.

use std::ffi::{c_char, c_void};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::interfaces::{Code, Slot, Version};
use crate::session;

pub const CODE: Code = &[
    ("GetSecondsSinceAppActive", seconds_since_app_active as Slot),
    ("GetConnectedUniverse", connected_universe as Slot),
    ("GetServerRealTime", server_real_time as Slot),
    ("GetIPCountry", ip_country as Slot),
    ("GetCurrentBatteryPower", battery_power as Slot),
    ("GetAppID", app_id as Slot),
    ("GetAPICallFailureReason", api_call_failure_reason as Slot),
    ("GetSteamUILanguage", ui_language as Slot),
    ("IsRunningUnderProton", running_under_proton as Slot),
];

extern "C" fn seconds_since_app_active(_: *mut c_void) -> u32 {
    session::get().started.elapsed().as_secs() as u32
}

/// `EUniverse`: `k_EUniversePublic`.
extern "C" fn connected_universe(_: *mut c_void) -> i32 {
    1
}

/// Unix time. This machine's clock stands in for Steam's.
extern "C" fn server_real_time(_: *mut c_void) -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as u32)
}

extern "C" fn ip_country(_: *mut c_void) -> *const c_char {
    session::get().country.as_ptr()
}

/// 255 means "on AC power".
extern "C" fn battery_power(_: *mut c_void) -> u8 {
    255
}

extern "C" fn app_id(_: *mut c_void) -> u32 {
    session::get().appid
}

/// `ESteamAPICallFailure`: `k_ESteamAPICallFailureInvalidHandle`, as no call
/// handles are given out yet.
extern "C" fn api_call_failure_reason(_: *mut c_void, _call: u64) -> i32 {
    2
}

extern "C" fn ui_language(_: *mut c_void) -> *const c_char {
    session::get().language.as_ptr()
}

extern "C" fn running_under_proton(_: *mut c_void) -> bool {
    std::env::var_os("STEAM_COMPAT_DATA_PATH").is_some()
}

pub const VERSIONS: &[Version] = &[
    Version::new(
        "SteamUtils004",
        &[
            "GetSecondsSinceAppActive",
            "GetSecondsSinceComputerActive",
            "GetConnectedUniverse",
            "GetServerRealTime",
            "GetIPCountry",
            "GetImageSize",
            "GetImageRGBA",
            "GetCSERIPPort",
            "GetCurrentBatteryPower",
            "GetAppID",
            "SetOverlayNotificationPosition",
            "IsAPICallCompleted",
            "GetAPICallFailureReason",
            "GetAPICallResult",
            "RunFrame",
            "GetIPCCallCount",
            "SetWarningMessageHook",
            "IsOverlayEnabled",
        ],
        CODE,
    ),
    Version::new(
        "SteamUtils005",
        &[
            "GetSecondsSinceAppActive",
            "GetSecondsSinceComputerActive",
            "GetConnectedUniverse",
            "GetServerRealTime",
            "GetIPCountry",
            "GetImageSize",
            "GetImageRGBA",
            "GetCSERIPPort",
            "GetCurrentBatteryPower",
            "GetAppID",
            "SetOverlayNotificationPosition",
            "IsAPICallCompleted",
            "GetAPICallFailureReason",
            "GetAPICallResult",
            "RunFrame",
            "GetIPCCallCount",
            "SetWarningMessageHook",
            "IsOverlayEnabled",
            "BOverlayNeedsPresent",
            "CheckFileSignature",
            "ShowGamepadTextInput",
            "GetEnteredGamepadTextLength",
            "GetEnteredGamepadTextInput",
        ],
        CODE,
    ),
    Version::new(
        "SteamUtils006",
        &[
            "GetSecondsSinceAppActive",
            "GetSecondsSinceComputerActive",
            "GetConnectedUniverse",
            "GetServerRealTime",
            "GetIPCountry",
            "GetImageSize",
            "GetImageRGBA",
            "GetCSERIPPort",
            "GetCurrentBatteryPower",
            "GetAppID",
            "SetOverlayNotificationPosition",
            "IsAPICallCompleted",
            "GetAPICallFailureReason",
            "GetAPICallResult",
            "RunFrame",
            "GetIPCCallCount",
            "SetWarningMessageHook",
            "IsOverlayEnabled",
            "BOverlayNeedsPresent",
            "CheckFileSignature",
            "ShowGamepadTextInput",
            "GetEnteredGamepadTextLength",
            "GetEnteredGamepadTextInput",
            "GetSteamUILanguage",
            "IsSteamRunningInVR",
        ],
        CODE,
    ),
    Version::new(
        "SteamUtils007",
        &[
            "GetSecondsSinceAppActive",
            "GetSecondsSinceComputerActive",
            "GetConnectedUniverse",
            "GetServerRealTime",
            "GetIPCountry",
            "GetImageSize",
            "GetImageRGBA",
            "GetCSERIPPort",
            "GetCurrentBatteryPower",
            "GetAppID",
            "SetOverlayNotificationPosition",
            "IsAPICallCompleted",
            "GetAPICallFailureReason",
            "GetAPICallResult",
            "RunFrame",
            "GetIPCCallCount",
            "SetWarningMessageHook",
            "IsOverlayEnabled",
            "BOverlayNeedsPresent",
            "CheckFileSignature",
            "ShowGamepadTextInput",
            "GetEnteredGamepadTextLength",
            "GetEnteredGamepadTextInput",
            "GetSteamUILanguage",
            "IsSteamRunningInVR",
            "SetOverlayNotificationInset",
        ],
        CODE,
    ),
    Version::new(
        "SteamUtils008",
        &[
            "GetSecondsSinceAppActive",
            "GetSecondsSinceComputerActive",
            "GetConnectedUniverse",
            "GetServerRealTime",
            "GetIPCountry",
            "GetImageSize",
            "GetImageRGBA",
            "GetCSERIPPort",
            "GetCurrentBatteryPower",
            "GetAppID",
            "SetOverlayNotificationPosition",
            "IsAPICallCompleted",
            "GetAPICallFailureReason",
            "GetAPICallResult",
            "RunFrame",
            "GetIPCCallCount",
            "SetWarningMessageHook",
            "IsOverlayEnabled",
            "BOverlayNeedsPresent",
            "CheckFileSignature",
            "ShowGamepadTextInput",
            "GetEnteredGamepadTextLength",
            "GetEnteredGamepadTextInput",
            "GetSteamUILanguage",
            "IsSteamRunningInVR",
            "SetOverlayNotificationInset",
            "IsSteamInBigPictureMode",
            "StartVRDashboard",
        ],
        CODE,
    ),
    Version::new(
        "SteamUtils009",
        &[
            "GetSecondsSinceAppActive",
            "GetSecondsSinceComputerActive",
            "GetConnectedUniverse",
            "GetServerRealTime",
            "GetIPCountry",
            "GetImageSize",
            "GetImageRGBA",
            "GetCSERIPPort",
            "GetCurrentBatteryPower",
            "GetAppID",
            "SetOverlayNotificationPosition",
            "IsAPICallCompleted",
            "GetAPICallFailureReason",
            "GetAPICallResult",
            "RunFrame",
            "GetIPCCallCount",
            "SetWarningMessageHook",
            "IsOverlayEnabled",
            "BOverlayNeedsPresent",
            "CheckFileSignature",
            "ShowGamepadTextInput",
            "GetEnteredGamepadTextLength",
            "GetEnteredGamepadTextInput",
            "GetSteamUILanguage",
            "IsSteamRunningInVR",
            "SetOverlayNotificationInset",
            "IsSteamInBigPictureMode",
            "StartVRDashboard",
            "IsVRHeadsetStreamingEnabled",
            "SetVRHeadsetStreamingEnabled",
            "IsSteamChinaLauncher",
            "InitFilterText",
            "FilterText",
            "GetIPv6ConnectivityState",
        ],
        CODE,
    ),
    Version::new(
        "SteamUtils010",
        &[
            "GetSecondsSinceAppActive",
            "GetSecondsSinceComputerActive",
            "GetConnectedUniverse",
            "GetServerRealTime",
            "GetIPCountry",
            "GetImageSize",
            "GetImageRGBA",
            "GetCSERIPPort",
            "GetCurrentBatteryPower",
            "GetAppID",
            "SetOverlayNotificationPosition",
            "IsAPICallCompleted",
            "GetAPICallFailureReason",
            "GetAPICallResult",
            "RunFrame",
            "GetIPCCallCount",
            "SetWarningMessageHook",
            "IsOverlayEnabled",
            "BOverlayNeedsPresent",
            "CheckFileSignature",
            "ShowGamepadTextInput",
            "GetEnteredGamepadTextLength",
            "GetEnteredGamepadTextInput",
            "GetSteamUILanguage",
            "IsSteamRunningInVR",
            "SetOverlayNotificationInset",
            "IsSteamInBigPictureMode",
            "StartVRDashboard",
            "IsVRHeadsetStreamingEnabled",
            "SetVRHeadsetStreamingEnabled",
            "IsSteamChinaLauncher",
            "InitFilterText",
            "FilterText",
            "GetIPv6ConnectivityState",
            "IsSteamRunningOnSteamDeck",
            "ShowFloatingGamepadTextInput",
            "SetGameLauncherMode",
            "DismissFloatingGamepadTextInput",
            "DismissGamepadTextInput",
        ],
        CODE,
    ),
    Version::new(
        "SteamUtils011",
        &[
            "GetSecondsSinceAppActive",
            "GetSecondsSinceComputerActive",
            "GetConnectedUniverse",
            "GetServerRealTime",
            "GetIPCountry",
            "GetImageSize",
            "GetImageRGBA",
            "GetCurrentBatteryPower",
            "GetAppID",
            "SetOverlayNotificationPosition",
            "IsAPICallCompleted",
            "GetAPICallFailureReason",
            "GetAPICallResult",
            "RunFrame",
            "GetIPCCallCount",
            "SetWarningMessageHook",
            "IsOverlayEnabled",
            "BOverlayNeedsPresent",
            "CheckFileSignature",
            "ShowGamepadTextInput",
            "GetEnteredGamepadTextLength",
            "GetEnteredGamepadTextInput",
            "GetSteamUILanguage",
            "IsSteamRunningInVR",
            "SetOverlayNotificationInset",
            "IsSteamInBigPictureMode",
            "StartVRDashboard",
            "IsVRHeadsetStreamingEnabled",
            "SetVRHeadsetStreamingEnabled",
            "IsSteamChinaLauncher",
            "InitFilterText",
            "FilterText",
            "GetIPv6ConnectivityState",
            "ShowFloatingGamepadTextInput",
            "SetGameLauncherMode",
            "DismissFloatingGamepadTextInput",
            "DismissGamepadTextInput",
            "IsRunningOnSteamHardware",
            "GetSteamHardwareDefaultConfig",
            "IsRunningUnderProton",
        ],
        CODE,
    ),
];
