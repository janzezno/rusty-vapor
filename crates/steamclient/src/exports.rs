//! The functions `libsteam_api` and Proton look up in `steamclient.so`.

#![allow(non_snake_case)]

use std::ffi::{CStr, c_char, c_void};

use crate::callbacks::{self, CallbackMsg};
use crate::interfaces;

/// `void *CreateInterface(const char *version, int *return_code)`: the
/// `ISteamClient` (or any other interface) of that version.
///
/// # Safety
/// `version` must be null or a C string; `return_code` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn CreateInterface(version: *const c_char, return_code: *mut i32) -> *mut c_void {
    // SAFETY: passed on from the caller.
    let object = unsafe { interfaces::find(version) };
    if !return_code.is_null() {
        // IFACE_OK or IFACE_FAILED.
        // SAFETY: the caller promised a writable int.
        unsafe { *return_code = object.is_null() as i32 };
    }
    object
}

/// Hands out the next callback on `pipe`.
///
/// # Safety
/// `msg` must be null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Steam_BGetCallback(pipe: i32, msg: *mut CallbackMsg) -> bool {
    // SAFETY: passed on from the caller.
    unsafe { callbacks::next(pipe, msg) }
}

#[unsafe(no_mangle)]
pub extern "C" fn Steam_FreeLastCallback(pipe: i32) -> bool {
    callbacks::free_last(pipe)
}

/// Copies the result of the async call `call` into `out` and forgets it.
/// `false`, with the result kept, if there is none yet, it isn't of callback
/// `expected`, or `size` is too small. `failed` is set for a handle never
/// given out.
///
/// # Safety
/// `out` must be null or writable for `size` bytes, `failed` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Steam_GetAPICallResult(
    _pipe: i32,
    call: u64,
    out: *mut c_void,
    size: i32,
    expected: i32,
    failed: *mut bool,
) -> bool {
    // SAFETY: passed on from the caller.
    unsafe { callbacks::take_result(call, out.cast(), size, expected, failed) }
}

/// Newer SDKs ask this for every interface version they use, and refuse to
/// start on a "no". Every version gets an object (one that does nothing if
/// we have no table for it), so the answer is yes.
#[unsafe(no_mangle)]
pub extern "C" fn Steam_IsKnownInterface(version: *const c_char) -> bool {
    !version.is_null()
}

/// # Safety
/// `version` must be null or a C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Steam_NotifyMissingInterface(_user: i32, version: *const c_char) {
    if !version.is_null() {
        // SAFETY: the caller promised a C string.
        let version = unsafe { CStr::from_ptr(version) };
        log!("the game is missing interface {}", version.to_string_lossy());
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn Steam_ReleaseThreadLocalMemory(_thread_exit: bool) {}

// Crash reporting to Valve: not done. Arguments are ignored.
#[unsafe(no_mangle)]
pub extern "C" fn Breakpad_SteamMiniDumpInit() {}
#[unsafe(no_mangle)]
pub extern "C" fn Breakpad_SteamSendMiniDump() {}
#[unsafe(no_mangle)]
pub extern "C" fn Breakpad_SteamSetAppID() {}
#[unsafe(no_mangle)]
pub extern "C" fn Breakpad_SteamSetSteamID() {}
#[unsafe(no_mangle)]
pub extern "C" fn Breakpad_SteamWriteMiniDumpSetComment() {}
#[unsafe(no_mangle)]
pub extern "C" fn Breakpad_SteamWriteMiniDumpUsingExceptionInfoWithBuildId() {}
