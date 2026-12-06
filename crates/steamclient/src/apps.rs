//! `ISteamApps`: what the account owns and what is installed.

use std::ffi::{c_char, c_void};

use crate::interfaces::{Code, Slot, Version, empty_str};
use crate::session::{self, copy_str};

pub const CODE: Code = &[
    ("BIsSubscribed", is_subscribed as Slot),
    ("GetCurrentGameLanguage", language as Slot),
    ("GetAvailableGameLanguages", language as Slot),
    ("BIsSubscribedApp", is_subscribed_app as Slot),
    ("BIsDlcInstalled", is_dlc_installed as Slot),
    ("GetDLCCount", dlc_count as Slot),
    ("BGetDLCDataByIndex", dlc_data_by_index as Slot),
    ("GetCurrentBetaName", current_beta_name as Slot),
    ("GetAppInstallDir", app_install_dir as Slot),
    ("BIsAppInstalled", is_app_installed as Slot),
    ("GetAppOwner", app_owner as Slot),
    ("GetLaunchQueryParam", empty_str as Slot),
    ("GetAppBuildId", app_build_id as Slot),
    ("GetLaunchCommandLine", launch_command_line as Slot),
];

extern "C" fn is_subscribed(_: *mut c_void) -> bool {
    let session = session::get();
    session.owns(session.appid)
}

/// The game's language. rusty-vapor installs one language, so it is also
/// the only one available.
extern "C" fn language(_: *mut c_void) -> *const c_char {
    session::get().language.as_ptr()
}

extern "C" fn is_subscribed_app(_: *mut c_void, appid: u32) -> bool {
    session::get().owns(appid)
}

/// DLC is installed with the game, so owned DLC counts as installed.
extern "C" fn is_dlc_installed(_: *mut c_void, appid: u32) -> bool {
    session::get().dlc.iter().any(|(id, _)| *id == appid)
}

extern "C" fn dlc_count(_: *mut c_void) -> i32 {
    session::get().dlc.len() as i32
}

/// `bool BGetDLCDataByIndex(int, AppId_t *, bool *available, char *name, int size)`.
unsafe extern "C" fn dlc_data_by_index(
    _: *mut c_void,
    index: i32,
    appid: *mut u32,
    available: *mut bool,
    name: *mut c_char,
    size: i32,
) -> bool {
    let Some((id, dlc_name)) = usize::try_from(index).ok().and_then(|i| session::get().dlc.get(i)) else {
        return false;
    };
    // SAFETY: the game passes valid (or null) out-pointers and a buffer of `size` bytes.
    unsafe {
        if !appid.is_null() {
            *appid = *id;
        }
        if !available.is_null() {
            *available = true;
        }
        copy_str(dlc_name, name, size.into());
    }
    true
}

/// `bool GetCurrentBetaName(char *, int)`: rusty-vapor installs the default branch.
unsafe extern "C" fn current_beta_name(_: *mut c_void, name: *mut c_char, size: i32) -> bool {
    // SAFETY: the game gives a buffer of `size` bytes.
    unsafe { copy_str(c"", name, size.into()) };
    false
}

/// `uint32 GetAppInstallDir(AppId_t, char *folder, uint32 size)`: the length copied.
unsafe extern "C" fn app_install_dir(_: *mut c_void, appid: u32, folder: *mut c_char, size: u32) -> u32 {
    let dir = session::get().installed(appid).map_or(c"", |app| app.dir.as_c_str());
    // SAFETY: the game gives a buffer of `size` bytes.
    unsafe { copy_str(dir, folder, size.into()) }.unwrap_or(0) as u32
}

extern "C" fn is_app_installed(_: *mut c_void, appid: u32) -> bool {
    session::get().installed(appid).is_some()
}

/// `CSteamID GetAppOwner()`: the account itself (no family sharing).
extern "C" fn app_owner(_: *mut c_void) -> u64 {
    session::get().steamid()
}

extern "C" fn app_build_id(_: *mut c_void) -> i32 {
    let session = session::get();
    session.installed(session.appid).map_or(0, |app| app.buildid as i32)
}

/// `int GetLaunchCommandLine(char *, int)`: games aren't started from links yet.
unsafe extern "C" fn launch_command_line(_: *mut c_void, buf: *mut c_char, size: i32) -> i32 {
    // SAFETY: the game gives a buffer of `size` bytes.
    unsafe { copy_str(c"", buf, size.into()) };
    0
}

pub const VERSIONS: &[Version] = &[
    Version::new(
        "STEAMAPPS_INTERFACE_VERSION004",
        &[
            "BIsSubscribed",
            "BIsLowViolence",
            "BIsCybercafe",
            "BIsVACBanned",
            "GetCurrentGameLanguage",
            "GetAvailableGameLanguages",
            "BIsSubscribedApp",
            "BIsDlcInstalled",
            "GetEarliestPurchaseUnixTime",
            "BIsSubscribedFromFreeWeekend",
            "GetDLCCount",
            "BGetDLCDataByIndex",
            "InstallDLC",
            "UninstallDLC",
        ],
        CODE,
    ),
    Version::new(
        "STEAMAPPS_INTERFACE_VERSION005",
        &[
            "BIsSubscribed",
            "BIsLowViolence",
            "BIsCybercafe",
            "BIsVACBanned",
            "GetCurrentGameLanguage",
            "GetAvailableGameLanguages",
            "BIsSubscribedApp",
            "BIsDlcInstalled",
            "GetEarliestPurchaseUnixTime",
            "BIsSubscribedFromFreeWeekend",
            "GetDLCCount",
            "BGetDLCDataByIndex",
            "InstallDLC",
            "UninstallDLC",
            "RequestAppProofOfPurchaseKey",
            "GetCurrentBetaName",
            "MarkContentCorrupt",
            "GetInstalledDepots",
            "GetAppInstallDir",
            "BIsAppInstalled",
        ],
        CODE,
    ),
    Version::new(
        "STEAMAPPS_INTERFACE_VERSION006",
        &[
            "BIsSubscribed",
            "BIsLowViolence",
            "BIsCybercafe",
            "BIsVACBanned",
            "GetCurrentGameLanguage",
            "GetAvailableGameLanguages",
            "BIsSubscribedApp",
            "BIsDlcInstalled",
            "GetEarliestPurchaseUnixTime",
            "BIsSubscribedFromFreeWeekend",
            "GetDLCCount",
            "BGetDLCDataByIndex",
            "InstallDLC",
            "UninstallDLC",
            "RequestAppProofOfPurchaseKey",
            "GetCurrentBetaName",
            "MarkContentCorrupt",
            "GetInstalledDepots",
            "GetAppInstallDir",
            "BIsAppInstalled",
            "GetAppOwner",
            "GetLaunchQueryParam",
        ],
        CODE,
    ),
    Version::new(
        "STEAMAPPS_INTERFACE_VERSION007",
        &[
            "BIsSubscribed",
            "BIsLowViolence",
            "BIsCybercafe",
            "BIsVACBanned",
            "GetCurrentGameLanguage",
            "GetAvailableGameLanguages",
            "BIsSubscribedApp",
            "BIsDlcInstalled",
            "GetEarliestPurchaseUnixTime",
            "BIsSubscribedFromFreeWeekend",
            "GetDLCCount",
            "BGetDLCDataByIndex",
            "InstallDLC",
            "UninstallDLC",
            "RequestAppProofOfPurchaseKey",
            "GetCurrentBetaName",
            "MarkContentCorrupt",
            "GetInstalledDepots",
            "GetAppInstallDir",
            "BIsAppInstalled",
            "GetAppOwner",
            "GetLaunchQueryParam",
            "GetDlcDownloadProgress",
            "GetAppBuildId",
        ],
        CODE,
    ),
    Version::new(
        "STEAMAPPS_INTERFACE_VERSION008",
        &[
            "BIsSubscribed",
            "BIsLowViolence",
            "BIsCybercafe",
            "BIsVACBanned",
            "GetCurrentGameLanguage",
            "GetAvailableGameLanguages",
            "BIsSubscribedApp",
            "BIsDlcInstalled",
            "GetEarliestPurchaseUnixTime",
            "BIsSubscribedFromFreeWeekend",
            "GetDLCCount",
            "BGetDLCDataByIndex",
            "InstallDLC",
            "UninstallDLC",
            "RequestAppProofOfPurchaseKey",
            "GetCurrentBetaName",
            "MarkContentCorrupt",
            "GetInstalledDepots",
            "GetAppInstallDir",
            "BIsAppInstalled",
            "GetAppOwner",
            "GetLaunchQueryParam",
            "GetDlcDownloadProgress",
            "GetAppBuildId",
            "RequestAllProofOfPurchaseKeys",
            "GetFileDetails",
            "GetLaunchCommandLine",
            "BIsSubscribedFromFamilySharing",
            "BIsTimedTrial",
            "SetDlcContext",
            "GetNumBetas",
            "GetBetaInfo",
            "SetActiveBeta",
        ],
        CODE,
    ),
    Version::new(
        "STEAMAPPS_INTERFACE_VERSION009",
        &[
            "BIsSubscribed",
            "BIsLowViolence",
            "BIsCybercafe",
            "BIsVACBanned",
            "GetCurrentGameLanguage",
            "GetAvailableGameLanguages",
            "BIsSubscribedApp",
            "BIsDlcInstalled",
            "GetEarliestPurchaseUnixTime",
            "BIsSubscribedFromFreeWeekend",
            "GetDLCCount",
            "BGetDLCDataByIndex",
            "InstallDLC",
            "UninstallDLC",
            "RequestAppProofOfPurchaseKey",
            "GetCurrentBetaName",
            "MarkContentCorrupt",
            "GetInstalledDepots",
            "GetAppInstallDir",
            "BIsAppInstalled",
            "GetAppOwner",
            "GetLaunchQueryParam",
            "GetDlcDownloadProgress",
            "GetAppBuildId",
            "RequestAllProofOfPurchaseKeys",
            "GetFileDetails",
            "GetLaunchCommandLine",
            "BIsSubscribedFromFamilySharing",
            "BIsTimedTrial",
            "SetDlcContext",
            "GetNumBetas",
            "GetBetaInfo",
            "SetActiveBeta",
            "SetGamePerformanceSetting",
            "SetGameRenderResolution",
        ],
        CODE,
    ),
];
