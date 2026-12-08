//! `ISteamRemoteStorage`: the game's Steam Cloud files, kept on this machine.
//!
//! Files live in `<userdata>/<account id>/<appid>/remote/`, where the official
//! client keeps them too. The shim only reads and writes that folder; syncing
//! it with Steam Cloud is rusty-vapor's job, before the game starts and after
//! it ends. Workshop (UGC) methods are not implemented.

use std::collections::{BTreeMap, HashMap};
use std::ffi::{CStr, CString, c_char, c_void};
use std::fs;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::UNIX_EPOCH;

use crate::interfaces::{Code, Slot, Version};
use crate::{callbacks, session};

/// Steam's largest Cloud file (`k_unMaxCloudFileChunkSize`).
const MAX_FILE: usize = 100 * 1024 * 1024;
/// The longest file name Steam takes (`k_cchFilenameMax`, with its NUL).
const MAX_NAME: usize = 259;
/// The quota games are told about. The app's real one is in its app info,
/// which the shim doesn't have; this is above what apps commonly get.
const QUOTA: u64 = 1 << 30;
/// `k_ERemoteStoragePlatformAll`.
const PLATFORM_ALL: u32 = u32::MAX;
/// `k_UGCFileStreamHandleInvalid`.
const NO_STREAM: u64 = u64::MAX;
/// `RemoteStorageFileWriteAsyncComplete_t`: an `EResult`.
const FILE_WRITE_ASYNC_COMPLETE: i32 = 1331;
/// `RemoteStorageFileReadAsyncComplete_t`: the call, an `EResult`, the offset
/// and the bytes read.
const FILE_READ_ASYNC_COMPLETE: i32 = 1332;
const RESULT_OK: i32 = 1;
const RESULT_FAIL: i32 = 2;

/// Up to `013`, `GetQuota` takes `int32` pointers; from `014` on, `uint64`
/// ones (Steamworks SDK 1.35 and 1.41 headers).
pub const CODE_32: Code = &code(get_quota_32 as Slot);
pub const CODE_64: Code = &code(get_quota_64 as Slot);

const fn code(get_quota: Slot) -> [(&'static str, Slot); 26] {
    [
        ("FileWrite", file_write as Slot),
        ("FileRead", file_read as Slot),
        ("FileWriteAsync", file_write_async as Slot),
        ("FileReadAsync", file_read_async as Slot),
        ("FileReadAsyncComplete", file_read_async_complete as Slot),
        ("FileForget", file_exists as Slot),
        ("FileDelete", file_delete as Slot),
        ("SetSyncPlatforms", set_sync_platforms as Slot),
        ("FileWriteStreamOpen", stream_open as Slot),
        ("FileWriteStreamWriteChunk", stream_write_chunk as Slot),
        ("FileWriteStreamClose", stream_close as Slot),
        ("FileWriteStreamCancel", stream_cancel as Slot),
        ("FileExists", file_exists as Slot),
        ("FilePersisted", file_exists as Slot),
        ("GetFileSize", file_size as Slot),
        ("GetFileTimestamp", file_timestamp as Slot),
        ("GetSyncPlatforms", sync_platforms as Slot),
        ("GetFileCount", file_count as Slot),
        ("GetFileNameAndSize", file_name_and_size as Slot),
        ("GetQuota", get_quota),
        ("IsCloudEnabledForAccount", yes as Slot),
        ("IsCloudEnabledForApp", cloud_enabled_for_app as Slot),
        ("SetCloudEnabledForApp", set_cloud_enabled_for_app as Slot),
        ("GetLocalFileChangeCount", zero_count as Slot),
        ("BeginFileWriteBatch", yes as Slot),
        ("EndFileWriteBatch", yes as Slot),
    ]
}

struct State {
    /// The files `GetFileNameAndSize` counts through, as of the last
    /// `GetFileCount`.
    listing: Vec<(&'static CStr, i32)>,
    /// Every name handed out, kept for good so that the game's pointers stay
    /// valid however the listing changes. A game has few files.
    names: HashMap<String, &'static CStr>,
    /// Open write streams: the file and what was written so far.
    streams: HashMap<u64, (PathBuf, Vec<u8>)>,
    last_stream: u64,
    /// Data read by `FileReadAsync`, until `FileReadAsyncComplete` takes it.
    /// Keyed by call, so the oldest read comes first; see [`keep_read`].
    reads: BTreeMap<u64, Vec<u8>>,
    /// `SetCloudEnabledForApp`. Only remembered for this run.
    app_enabled: bool,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn state() -> MutexGuard<'static, Option<State>> {
    // Nothing here is left half-changed by a panic.
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut state = state();
    f(state.get_or_insert_with(|| State {
        listing: Vec::new(),
        names: HashMap::new(),
        streams: HashMap::new(),
        last_stream: 0,
        reads: BTreeMap::new(),
        app_enabled: true,
    }))
}

/// The folder files go in. Fails where there is no account or userdata
/// folder, which only happens when rusty-vapor isn't there.
fn folder() -> io::Result<PathBuf> {
    session::get()
        .remote_folder()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no account to keep files for"))
}

/// `name` as a path inside the remote folder. Games write `/` or `\` between
/// folders (Windows games under Proton use `\`); `..` and empty names are
/// refused, and a leading separator is dropped.
fn relative(name: &str) -> Option<PathBuf> {
    if name.len() > MAX_NAME {
        return None;
    }
    let mut out = PathBuf::new();
    for part in name.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => return None,
            part => out.push(part),
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

/// The file the game named, in the remote folder.
///
/// # Safety
/// `name` must be null or a C string.
unsafe fn path(name: *const c_char) -> Option<PathBuf> {
    if name.is_null() {
        return None;
    }
    // SAFETY: the caller promised a C string.
    let name = unsafe { CStr::from_ptr(name) }.to_str().ok()?;
    let Some(rel) = relative(name) else {
        log!("refused the Cloud file name {name:?}");
        return None;
    };
    let root = folder().ok()?;
    if through_link(&root, &rel) {
        log!("refused the Cloud file name {name:?}: it goes through a symlink");
        return None;
    }
    Some(root.join(rel))
}

/// Whether any part of `rel` under `root` is a symlink, which could lead
/// outside the remote folder. Parts that don't exist yet are not links.
/// `root` itself may be one: where it lives is the user's choice.
fn through_link(root: &Path, rel: &Path) -> bool {
    let mut at = root.to_path_buf();
    rel.components().any(|part| {
        at.push(part);
        fs::symlink_metadata(&at).is_ok_and(|m| m.file_type().is_symlink())
    })
}

/// Writes `data` to `path` whole: through a file beside the remote folder
/// that is renamed over it, so a crash leaves the old file or the new one.
fn write(path: &Path, data: &[u8]) -> io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    if data.len() > MAX_FILE {
        return Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            "over Steam's 100 MiB a file",
        ));
    }
    let root = folder()?;
    // Outside `remote/`, so that a sync never sees half a file.
    let partial = root.with_file_name("remote-partial");
    fs::create_dir_all(&partial)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = partial.join(format!(
        "{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let written = (|| {
        let mut file = fs::File::create(&tmp)?;
        io::Write::write_all(&mut file, data)?;
        file.sync_all()?;
        fs::rename(&tmp, path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
}

/// Reads up to `len` bytes of `path` from `offset`, and never more than
/// [`MAX_FILE`], even from a larger file put in the folder by hand.
fn read(path: &Path, offset: u64, len: usize) -> io::Result<Vec<u8>> {
    let len = len.min(MAX_FILE);
    let mut file = fs::File::open(path)?;
    // Games pass the size of their buffer, often far above the file's.
    let left = file.metadata()?.len().saturating_sub(offset);
    file.seek(SeekFrom::Start(offset))?;
    let mut data = Vec::with_capacity(len.min(left as usize));
    file.take(len as u64).read_to_end(&mut data)?;
    Ok(data)
}

/// The data the game passed, or `None` for a null pointer with a size.
///
/// # Safety
/// `data` must be null or readable for `size` bytes.
unsafe fn bytes<'a>(data: *const u8, size: usize) -> Option<&'a [u8]> {
    match (data.is_null(), size) {
        (_, 0) => Some(&[]),
        (true, _) => None,
        // SAFETY: the caller promised `size` readable bytes.
        (false, size) => Some(unsafe { std::slice::from_raw_parts(data, size) }),
    }
}

fn log_failure(what: &str, path: &Path, err: &io::Error) {
    log!("couldn't {what} the Cloud file {}: {err}", path.display());
}

/// `bool FileWrite(const char *name, const void *data, int32 size)`.
unsafe extern "C" fn file_write(_: *mut c_void, name: *const c_char, data: *const u8, size: i32) -> bool {
    // SAFETY: the game gives a C string and `size` readable bytes.
    let (Some(path), Some(data)) = (unsafe { path(name) }, unsafe { bytes(data, size.max(0) as usize) }) else {
        return false;
    };
    match write(&path, data) {
        Ok(()) => true,
        Err(err) => {
            log_failure("write", &path, &err);
            false
        }
    }
}

/// `int32 FileRead(const char *name, void *buf, int32 size)`: the bytes read,
/// from the start of the file. 0 for a file that isn't there.
unsafe extern "C" fn file_read(_: *mut c_void, name: *const c_char, buf: *mut u8, size: i32) -> i32 {
    // SAFETY: the game gives a C string.
    let Some(path) = (unsafe { path(name) }) else {
        return 0;
    };
    if buf.is_null() || size <= 0 {
        return 0;
    }
    match read(&path, 0, size as usize) {
        Ok(data) => {
            // SAFETY: the game gives `size` writable bytes; at most that many were read.
            unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), buf, data.len()) };
            data.len() as i32
        }
        Err(err) => {
            if err.kind() != io::ErrorKind::NotFound {
                log_failure("read", &path, &err);
            }
            0
        }
    }
}

/// `SteamAPICall_t FileWriteAsync(const char *name, const void *data, uint32 size)`:
/// writes now, and reports it as a finished call. 0 for a bad name or size.
unsafe extern "C" fn file_write_async(_: *mut c_void, name: *const c_char, data: *const u8, size: u32) -> u64 {
    // SAFETY: the game gives a C string and `size` readable bytes.
    let (Some(path), Some(data)) = (unsafe { path(name) }, unsafe { bytes(data, size as usize) }) else {
        return 0;
    };
    if data.len() > MAX_FILE {
        return 0;
    }
    let result = match write(&path, data) {
        Ok(()) => RESULT_OK,
        Err(err) => {
            log_failure("write", &path, &err);
            RESULT_FAIL
        }
    };
    let call = callbacks::new_call();
    callbacks::complete(call, FILE_WRITE_ASYNC_COMPLETE, &result.to_le_bytes());
    call
}

/// `SteamAPICall_t FileReadAsync(const char *name, uint32 offset, uint32 size)`:
/// reads now, and keeps the data for [`file_read_async_complete`].
unsafe extern "C" fn file_read_async(_: *mut c_void, name: *const c_char, offset: u32, size: u32) -> u64 {
    // SAFETY: the game gives a C string.
    let Some(path) = (unsafe { path(name) }) else {
        return 0;
    };
    let call = callbacks::new_call();
    let (result, read_len) = match read(&path, offset.into(), size as usize) {
        Ok(data) => {
            let len = data.len() as u32;
            with(|s| keep_read(&mut s.reads, call, data));
            (RESULT_OK, len)
        }
        Err(err) => {
            log_failure("read", &path, &err);
            (RESULT_FAIL, 0)
        }
    };
    // Packed to 4 bytes: the call, the result, the offset, the bytes read.
    let mut done = [0u8; 20];
    done[0..8].copy_from_slice(&call.to_le_bytes());
    done[8..12].copy_from_slice(&result.to_le_bytes());
    done[12..16].copy_from_slice(&offset.to_le_bytes());
    done[16..20].copy_from_slice(&read_len.to_le_bytes());
    callbacks::complete(call, FILE_READ_ASYNC_COMPLETE, &done);
    call
}

/// The most bytes kept for reads the game hasn't collected yet. A game that
/// never calls `FileReadAsyncComplete` would otherwise hold every file it
/// read; one file of the largest size always fits.
const MAX_PENDING_READS: usize = MAX_FILE;
/// The most uncollected reads kept, whatever their size: empty ones, such as
/// reads past the end of a file, would otherwise pile up.
const MAX_PENDING_READ_CALLS: usize = 256;

/// Keeps `data` for `call`, dropping the oldest uncollected reads beyond
/// [`MAX_PENDING_READS`] bytes or [`MAX_PENDING_READ_CALLS`] reads.
fn keep_read(reads: &mut BTreeMap<u64, Vec<u8>>, call: u64, data: Vec<u8>) {
    while reads.len() >= MAX_PENDING_READ_CALLS {
        reads.pop_first();
    }
    let mut total: usize = data.len() + reads.values().map(Vec::len).sum::<usize>();
    while total > MAX_PENDING_READS {
        let Some((_, old)) = reads.pop_first() else {
            break;
        };
        total -= old.len();
    }
    reads.insert(call, data);
}

/// `bool FileReadAsyncComplete(SteamAPICall_t, void *buf, uint32 size)`:
/// copies what the call read, once. `size` must hold all of it.
unsafe extern "C" fn file_read_async_complete(_: *mut c_void, call: u64, buf: *mut u8, size: u32) -> bool {
    with(|s| {
        let Some(data) = s.reads.get(&call) else {
            return false;
        };
        if buf.is_null() || (size as usize) < data.len() {
            return false;
        }
        // SAFETY: the game gives `size` writable bytes, checked to be enough.
        unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), buf, data.len()) };
        s.reads.remove(&call);
        true
    })
}

/// `bool FileExists(const char *name)`. Also `FilePersisted`, as every file
/// here is meant for the cloud, and `FileForget`, which can't take a file
/// out of the cloud before there is a sync.
unsafe extern "C" fn file_exists(_: *mut c_void, name: *const c_char) -> bool {
    // SAFETY: the game gives a C string.
    unsafe { path(name) }.is_some_and(|p| p.is_file())
}

/// `bool FileDelete(const char *name)`.
unsafe extern "C" fn file_delete(_: *mut c_void, name: *const c_char) -> bool {
    // SAFETY: the game gives a C string.
    let Some(path) = (unsafe { path(name) }) else {
        return false;
    };
    match fs::remove_file(&path) {
        Ok(()) => true,
        Err(err) => {
            if err.kind() != io::ErrorKind::NotFound {
                log_failure("delete", &path, &err);
            }
            false
        }
    }
}

/// `bool SetSyncPlatforms(const char *name, ERemoteStoragePlatform)`: every
/// file syncs everywhere for now, so this only says whether it exists.
unsafe extern "C" fn set_sync_platforms(_: *mut c_void, name: *const c_char, _platforms: u32) -> bool {
    // SAFETY: passed on from the game.
    unsafe { file_exists(std::ptr::null_mut(), name) }
}

/// `ERemoteStoragePlatform GetSyncPlatforms(const char *name)`.
unsafe extern "C" fn sync_platforms(_: *mut c_void, name: *const c_char) -> u32 {
    // SAFETY: passed on from the game.
    if unsafe { file_exists(std::ptr::null_mut(), name) } {
        PLATFORM_ALL
    } else {
        0
    }
}

/// `UGCFileWriteStreamHandle_t FileWriteStreamOpen(const char *name)`. The
/// file is written whole on close.
unsafe extern "C" fn stream_open(_: *mut c_void, name: *const c_char) -> u64 {
    // SAFETY: the game gives a C string.
    let Some(path) = (unsafe { path(name) }) else {
        return NO_STREAM;
    };
    with(|s| {
        s.last_stream += 1;
        s.streams.insert(s.last_stream, (path, Vec::new()));
        s.last_stream
    })
}

/// `bool FileWriteStreamWriteChunk(UGCFileWriteStreamHandle_t, const void *data, int32 size)`.
unsafe extern "C" fn stream_write_chunk(_: *mut c_void, stream: u64, data: *const u8, size: i32) -> bool {
    // SAFETY: the game gives `size` readable bytes.
    let Some(data) = (unsafe { bytes(data, size.max(0) as usize) }) else {
        return false;
    };
    with(|s| match s.streams.get_mut(&stream) {
        Some((_, written)) if written.len() + data.len() <= MAX_FILE => {
            written.extend_from_slice(data);
            true
        }
        _ => false,
    })
}

/// `bool FileWriteStreamClose(UGCFileWriteStreamHandle_t)`: writes the file.
extern "C" fn stream_close(_: *mut c_void, stream: u64) -> bool {
    let Some((path, data)) = with(|s| s.streams.remove(&stream)) else {
        return false;
    };
    match write(&path, &data) {
        Ok(()) => true,
        Err(err) => {
            log_failure("write", &path, &err);
            false
        }
    }
}

/// `bool FileWriteStreamCancel(UGCFileWriteStreamHandle_t)`.
extern "C" fn stream_cancel(_: *mut c_void, stream: u64) -> bool {
    with(|s| s.streams.remove(&stream)).is_some()
}

/// `int32 GetFileSize(const char *name)`: 0 for a file that isn't there.
unsafe extern "C" fn file_size(_: *mut c_void, name: *const c_char) -> i32 {
    // SAFETY: the game gives a C string.
    unsafe { path(name) }
        .and_then(|p| fs::metadata(p).ok())
        .filter(|m| m.is_file())
        .map_or(0, |m| m.len().min(i32::MAX as u64) as i32)
}

/// `int64 GetFileTimestamp(const char *name)`: Unix time of the last write.
unsafe extern "C" fn file_timestamp(_: *mut c_void, name: *const c_char) -> i64 {
    // SAFETY: the game gives a C string.
    unsafe { path(name) }
        .and_then(|p| fs::metadata(p).ok()?.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs() as i64)
}

/// Every file under `dir`, as names with `/` between folders, sorted. Names
/// that aren't UTF-8 are left out, and symlinks aren't followed.
fn list(dir: &Path) -> Vec<(String, u64)> {
    fn walk(dir: &Path, prefix: &str, out: &mut Vec<(String, u64)>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            // A name that isn't UTF-8 couldn't be opened again through
            // `path`, which takes the game's name as UTF-8.
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            let name = format!("{prefix}{name}");
            if kind.is_dir() {
                walk(&entry.path(), &format!("{name}/"), out);
            } else if kind.is_file() {
                out.push((name, entry.metadata().map_or(0, |m| m.len())));
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, "", &mut out);
    out.sort_unstable();
    out
}

/// `int32 GetFileCount()`: also takes the listing that
/// `GetFileNameAndSize` counts through.
extern "C" fn file_count(_: *mut c_void) -> i32 {
    let files = folder().map(|dir| list(&dir)).unwrap_or_default();
    with(|s| {
        s.listing = files
            .into_iter()
            .map(|(name, size)| {
                let name = *s.names.entry(name).or_insert_with_key(|name| {
                    let mut name = name.clone();
                    name.retain(|c| c != '\0');
                    Box::leak(CString::new(name).unwrap_or_default().into_boxed_c_str())
                });
                (name, size.min(i32::MAX as u64) as i32)
            })
            .collect();
        s.listing.len() as i32
    })
}

/// `const char *GetFileNameAndSize(int index, int32 *size)`: `""` and 0 for an
/// index past the listing.
unsafe extern "C" fn file_name_and_size(_: *mut c_void, index: i32, size: *mut i32) -> *const c_char {
    let (name, len) = with(|s| usize::try_from(index).ok().and_then(|i| s.listing.get(i).copied())).unwrap_or((c"", 0));
    if !size.is_null() {
        // SAFETY: the game gives a writable int32.
        unsafe { size.write_unaligned(len) };
    }
    name.as_ptr()
}

/// The quota and what's left of it, in bytes.
fn quota() -> (u64, u64) {
    let used: u64 = folder()
        .map(|dir| list(&dir).iter().map(|(_, size)| size).sum())
        .unwrap_or(0);
    (QUOTA, QUOTA.saturating_sub(used))
}

/// `bool GetQuota(int32 *total, int32 *available)`, up to version `013`.
unsafe extern "C" fn get_quota_32(_: *mut c_void, total: *mut i32, available: *mut i32) -> bool {
    let (all, left) = quota();
    for (out, value) in [(total, all), (available, left)] {
        if !out.is_null() {
            // SAFETY: the game gives writable int32s.
            unsafe { out.write_unaligned(value.min(i32::MAX as u64) as i32) };
        }
    }
    true
}

/// `bool GetQuota(uint64 *total, uint64 *available)`, from version `014` on.
unsafe extern "C" fn get_quota_64(_: *mut c_void, total: *mut u64, available: *mut u64) -> bool {
    let (all, left) = quota();
    for (out, value) in [(total, all), (available, left)] {
        if !out.is_null() {
            // SAFETY: the game gives writable uint64s.
            unsafe { out.write_unaligned(value) };
        }
    }
    true
}

extern "C" fn yes(_: *mut c_void) -> bool {
    true
}

extern "C" fn cloud_enabled_for_app(_: *mut c_void) -> bool {
    with(|s| s.app_enabled)
}

extern "C" fn set_cloud_enabled_for_app(_: *mut c_void, enabled: bool) {
    with(|s| s.app_enabled = enabled);
}

/// `int32 GetLocalFileChangeCount()`: files only change through the game
/// while it runs, so there is nothing to tell it.
extern "C" fn zero_count(_: *mut c_void) -> i32 {
    0
}

/// Every `ISteamRemoteStorage` version, with its methods in vtable order.
pub const VERSIONS: &[Version] = &[
    Version::new(
        "STEAMREMOTESTORAGE_INTERFACE_VERSION001",
        &[
            "FileWrite",
            "GetFileSize",
            "FileRead",
            "FileExists",
            "FileDelete",
            "GetFileCount",
            "GetFileNameAndSize",
            "GetQuota",
        ],
        CODE_32,
    ),
    Version::new(
        "STEAMREMOTESTORAGE_INTERFACE_VERSION002",
        &[
            "FileWrite",
            "GetFileSize",
            "FileRead",
            "FileExists",
            "GetFileCount",
            "GetFileNameAndSize",
            "GetQuota",
        ],
        CODE_32,
    ),
    Version::new(
        "STEAMREMOTESTORAGE_INTERFACE_VERSION003",
        &[
            "FileWrite",
            "FileRead",
            "FileForget",
            "FileDelete",
            "FileShare",
            "FileExists",
            "FilePersisted",
            "GetFileSize",
            "GetFileTimestamp",
            "GetFileCount",
            "GetFileNameAndSize",
            "GetQuota",
            "IsCloudEnabledForAccount",
            "IsCloudEnabledForApp",
            "SetCloudEnabledForApp",
            "UGCDownload",
            "GetUGCDetails",
            "UGCRead",
            "GetCachedUGCCount",
            "GetCachedUGCHandle",
        ],
        CODE_32,
    ),
    Version::new(
        "STEAMREMOTESTORAGE_INTERFACE_VERSION004",
        &[
            "FileWrite",
            "FileRead",
            "FileForget",
            "FileDelete",
            "FileShare",
            "SetSyncPlatforms",
            "FileExists",
            "FilePersisted",
            "GetFileSize",
            "GetFileTimestamp",
            "GetSyncPlatforms",
            "GetFileCount",
            "GetFileNameAndSize",
            "GetQuota",
            "IsCloudEnabledForAccount",
            "IsCloudEnabledForApp",
            "SetCloudEnabledForApp",
            "UGCDownload",
            "GetUGCDetails",
            "UGCRead",
            "GetCachedUGCCount",
            "GetCachedUGCHandle",
        ],
        CODE_32,
    ),
    Version::new(
        "STEAMREMOTESTORAGE_INTERFACE_VERSION005",
        &[
            "FileWrite",
            "FileRead",
            "FileForget",
            "FileDelete",
            "FileShare",
            "SetSyncPlatforms",
            "FileExists",
            "FilePersisted",
            "GetFileSize",
            "GetFileTimestamp",
            "GetSyncPlatforms",
            "GetFileCount",
            "GetFileNameAndSize",
            "GetQuota",
            "IsCloudEnabledForAccount",
            "IsCloudEnabledForApp",
            "SetCloudEnabledForApp",
            "UGCDownload",
            "GetUGCDetails",
            "UGCRead",
            "GetCachedUGCCount",
            "GetCachedUGCHandle",
            "PublishFile",
            "PublishWorkshopFile",
            // A slot Proton has no thunk for.
            "Unknown24",
            "GetPublishedFileDetails",
            "DeletePublishedFile",
            "EnumerateUserPublishedFiles",
            "SubscribePublishedFile",
            "EnumerateUserSubscribedFiles",
            "UnsubscribePublishedFile",
        ],
        CODE_32,
    ),
    Version::new(
        "STEAMREMOTESTORAGE_INTERFACE_VERSION006",
        &[
            "FileWrite",
            "FileRead",
            "FileForget",
            "FileDelete",
            "FileShare",
            "SetSyncPlatforms",
            "FileExists",
            "FilePersisted",
            "GetFileSize",
            "GetFileTimestamp",
            "GetSyncPlatforms",
            "GetFileCount",
            "GetFileNameAndSize",
            "GetQuota",
            "IsCloudEnabledForAccount",
            "IsCloudEnabledForApp",
            "SetCloudEnabledForApp",
            "UGCDownload",
            "GetUGCDownloadProgress",
            "GetUGCDetails",
            "UGCRead",
            "GetCachedUGCCount",
            "GetCachedUGCHandle",
            "PublishWorkshopFile",
            "CreatePublishedFileUpdateRequest",
            "UpdatePublishedFileFile",
            "UpdatePublishedFilePreviewFile",
            "UpdatePublishedFileTitle",
            "UpdatePublishedFileDescription",
            "UpdatePublishedFileVisibility",
            "UpdatePublishedFileTags",
            "CommitPublishedFileUpdate",
            "GetPublishedFileDetails",
            "DeletePublishedFile",
            "EnumerateUserPublishedFiles",
            "SubscribePublishedFile",
            "EnumerateUserSubscribedFiles",
            "UnsubscribePublishedFile",
            "UpdatePublishedFileSetChangeDescription",
            "GetPublishedItemVoteDetails",
            "UpdateUserPublishedItemVote",
            "GetUserPublishedItemVoteDetails",
            "EnumerateUserSharedWorkshopFiles",
            "PublishVideo",
            "SetUserPublishedFileAction",
            "EnumeratePublishedFilesByUserAction",
            "EnumeratePublishedWorkshopFiles",
        ],
        CODE_32,
    ),
    Version::new(
        "STEAMREMOTESTORAGE_INTERFACE_VERSION007",
        &[
            "FileWrite",
            "FileRead",
            "FileForget",
            "FileDelete",
            "FileShare",
            "SetSyncPlatforms",
            "FileExists",
            "FilePersisted",
            "GetFileSize",
            "GetFileTimestamp",
            "GetSyncPlatforms",
            "GetFileCount",
            "GetFileNameAndSize",
            "GetQuota",
            "IsCloudEnabledForAccount",
            "IsCloudEnabledForApp",
            "SetCloudEnabledForApp",
            "UGCDownload",
            "GetUGCDownloadProgress",
            "GetUGCDetails",
            "UGCRead",
            "GetCachedUGCCount",
            "GetCachedUGCHandle",
            "PublishWorkshopFile",
            "CreatePublishedFileUpdateRequest",
            "UpdatePublishedFileFile",
            "UpdatePublishedFilePreviewFile",
            "UpdatePublishedFileTitle",
            "UpdatePublishedFileDescription",
            "UpdatePublishedFileVisibility",
            "UpdatePublishedFileTags",
            "CommitPublishedFileUpdate",
            "GetPublishedFileDetails",
            "DeletePublishedFile",
            "EnumerateUserPublishedFiles",
            "SubscribePublishedFile",
            "EnumerateUserSubscribedFiles",
            "UnsubscribePublishedFile",
            "UpdatePublishedFileSetChangeDescription",
            "GetPublishedItemVoteDetails",
            "UpdateUserPublishedItemVote",
            "GetUserPublishedItemVoteDetails",
            "EnumerateUserSharedWorkshopFiles",
            "PublishVideo",
            "SetUserPublishedFileAction",
            "EnumeratePublishedFilesByUserAction",
            "EnumeratePublishedWorkshopFiles",
        ],
        CODE_32,
    ),
    Version::new(
        "STEAMREMOTESTORAGE_INTERFACE_VERSION008",
        &[
            "FileWrite",
            "FileRead",
            "FileForget",
            "FileDelete",
            "FileShare",
            "SetSyncPlatforms",
            "FileWriteStreamOpen",
            "FileWriteStreamWriteChunk",
            "FileWriteStreamClose",
            "FileWriteStreamCancel",
            "FileExists",
            "FilePersisted",
            "GetFileSize",
            "GetFileTimestamp",
            "GetSyncPlatforms",
            "GetFileCount",
            "GetFileNameAndSize",
            "GetQuota",
            "IsCloudEnabledForAccount",
            "IsCloudEnabledForApp",
            "SetCloudEnabledForApp",
            "UGCDownload",
            "GetUGCDownloadProgress",
            "GetUGCDetails",
            "UGCRead",
            "GetCachedUGCCount",
            "GetCachedUGCHandle",
            "PublishWorkshopFile",
            "CreatePublishedFileUpdateRequest",
            "UpdatePublishedFileFile",
            "UpdatePublishedFilePreviewFile",
            "UpdatePublishedFileTitle",
            "UpdatePublishedFileDescription",
            "UpdatePublishedFileVisibility",
            "UpdatePublishedFileTags",
            "CommitPublishedFileUpdate",
            "GetPublishedFileDetails",
            "DeletePublishedFile",
            "EnumerateUserPublishedFiles",
            "SubscribePublishedFile",
            "EnumerateUserSubscribedFiles",
            "UnsubscribePublishedFile",
            "UpdatePublishedFileSetChangeDescription",
            "GetPublishedItemVoteDetails",
            "UpdateUserPublishedItemVote",
            "GetUserPublishedItemVoteDetails",
            "EnumerateUserSharedWorkshopFiles",
            "PublishVideo",
            "SetUserPublishedFileAction",
            "EnumeratePublishedFilesByUserAction",
            "EnumeratePublishedWorkshopFiles",
        ],
        CODE_32,
    ),
    Version::new(
        "STEAMREMOTESTORAGE_INTERFACE_VERSION009",
        &[
            "FileWrite",
            "FileRead",
            "FileForget",
            "FileDelete",
            "FileShare",
            "SetSyncPlatforms",
            "FileWriteStreamOpen",
            "FileWriteStreamWriteChunk",
            "FileWriteStreamClose",
            "FileWriteStreamCancel",
            "FileExists",
            "FilePersisted",
            "GetFileSize",
            "GetFileTimestamp",
            "GetSyncPlatforms",
            "GetFileCount",
            "GetFileNameAndSize",
            "GetQuota",
            "IsCloudEnabledForAccount",
            "IsCloudEnabledForApp",
            "SetCloudEnabledForApp",
            "UGCDownload",
            "GetUGCDownloadProgress",
            "GetUGCDetails",
            "UGCRead",
            "GetCachedUGCCount",
            "GetCachedUGCHandle",
            "PublishWorkshopFile",
            "CreatePublishedFileUpdateRequest",
            "UpdatePublishedFileFile",
            "UpdatePublishedFilePreviewFile",
            "UpdatePublishedFileTitle",
            "UpdatePublishedFileDescription",
            "UpdatePublishedFileVisibility",
            "UpdatePublishedFileTags",
            "CommitPublishedFileUpdate",
            "GetPublishedFileDetails",
            "DeletePublishedFile",
            "EnumerateUserPublishedFiles",
            "SubscribePublishedFile",
            "EnumerateUserSubscribedFiles",
            "UnsubscribePublishedFile",
            "UpdatePublishedFileSetChangeDescription",
            "GetPublishedItemVoteDetails",
            "UpdateUserPublishedItemVote",
            "GetUserPublishedItemVoteDetails",
            "EnumerateUserSharedWorkshopFiles",
            "PublishVideo",
            "SetUserPublishedFileAction",
            "EnumeratePublishedFilesByUserAction",
            "EnumeratePublishedWorkshopFiles",
        ],
        CODE_32,
    ),
    Version::new(
        "STEAMREMOTESTORAGE_INTERFACE_VERSION010",
        &[
            "FileWrite",
            "FileRead",
            "FileForget",
            "FileDelete",
            "FileShare",
            "SetSyncPlatforms",
            "FileWriteStreamOpen",
            "FileWriteStreamWriteChunk",
            "FileWriteStreamClose",
            "FileWriteStreamCancel",
            "FileExists",
            "FilePersisted",
            "GetFileSize",
            "GetFileTimestamp",
            "GetSyncPlatforms",
            "GetFileCount",
            "GetFileNameAndSize",
            "GetQuota",
            "IsCloudEnabledForAccount",
            "IsCloudEnabledForApp",
            "SetCloudEnabledForApp",
            "UGCDownload",
            "GetUGCDownloadProgress",
            "GetUGCDetails",
            "UGCRead",
            "GetCachedUGCCount",
            "GetCachedUGCHandle",
            "PublishWorkshopFile",
            "CreatePublishedFileUpdateRequest",
            "UpdatePublishedFileFile",
            "UpdatePublishedFilePreviewFile",
            "UpdatePublishedFileTitle",
            "UpdatePublishedFileDescription",
            "UpdatePublishedFileVisibility",
            "UpdatePublishedFileTags",
            "CommitPublishedFileUpdate",
            "GetPublishedFileDetails",
            "DeletePublishedFile",
            "EnumerateUserPublishedFiles",
            "SubscribePublishedFile",
            "EnumerateUserSubscribedFiles",
            "UnsubscribePublishedFile",
            "UpdatePublishedFileSetChangeDescription",
            "GetPublishedItemVoteDetails",
            "UpdateUserPublishedItemVote",
            "GetUserPublishedItemVoteDetails",
            "EnumerateUserSharedWorkshopFiles",
            "PublishVideo",
            "SetUserPublishedFileAction",
            "EnumeratePublishedFilesByUserAction",
            "EnumeratePublishedWorkshopFiles",
            "UGCDownloadToLocation",
        ],
        CODE_32,
    ),
    Version::new(
        "STEAMREMOTESTORAGE_INTERFACE_VERSION011",
        &[
            "FileWrite",
            "FileRead",
            "FileForget",
            "FileDelete",
            "FileShare",
            "SetSyncPlatforms",
            "FileWriteStreamOpen",
            "FileWriteStreamWriteChunk",
            "FileWriteStreamClose",
            "FileWriteStreamCancel",
            "FileExists",
            "FilePersisted",
            "GetFileSize",
            "GetFileTimestamp",
            "GetSyncPlatforms",
            "GetFileCount",
            "GetFileNameAndSize",
            "GetQuota",
            "IsCloudEnabledForAccount",
            "IsCloudEnabledForApp",
            "SetCloudEnabledForApp",
            "UGCDownload",
            "GetUGCDownloadProgress",
            "GetUGCDetails",
            "UGCRead",
            "GetCachedUGCCount",
            "GetCachedUGCHandle",
            "PublishWorkshopFile",
            "CreatePublishedFileUpdateRequest",
            "UpdatePublishedFileFile",
            "UpdatePublishedFilePreviewFile",
            "UpdatePublishedFileTitle",
            "UpdatePublishedFileDescription",
            "UpdatePublishedFileVisibility",
            "UpdatePublishedFileTags",
            "CommitPublishedFileUpdate",
            "GetPublishedFileDetails",
            "DeletePublishedFile",
            "EnumerateUserPublishedFiles",
            "SubscribePublishedFile",
            "EnumerateUserSubscribedFiles",
            "UnsubscribePublishedFile",
            "UpdatePublishedFileSetChangeDescription",
            "GetPublishedItemVoteDetails",
            "UpdateUserPublishedItemVote",
            "GetUserPublishedItemVoteDetails",
            "EnumerateUserSharedWorkshopFiles",
            "PublishVideo",
            "SetUserPublishedFileAction",
            "EnumeratePublishedFilesByUserAction",
            "EnumeratePublishedWorkshopFiles",
            "UGCDownloadToLocation",
        ],
        CODE_32,
    ),
    Version::new(
        "STEAMREMOTESTORAGE_INTERFACE_VERSION012",
        &[
            "FileWrite",
            "FileRead",
            "FileForget",
            "FileDelete",
            "FileShare",
            "SetSyncPlatforms",
            "FileWriteStreamOpen",
            "FileWriteStreamWriteChunk",
            "FileWriteStreamClose",
            "FileWriteStreamCancel",
            "FileExists",
            "FilePersisted",
            "GetFileSize",
            "GetFileTimestamp",
            "GetSyncPlatforms",
            "GetFileCount",
            "GetFileNameAndSize",
            "GetQuota",
            "IsCloudEnabledForAccount",
            "IsCloudEnabledForApp",
            "SetCloudEnabledForApp",
            "UGCDownload",
            "GetUGCDownloadProgress",
            "GetUGCDetails",
            "UGCRead",
            "GetCachedUGCCount",
            "GetCachedUGCHandle",
            "PublishWorkshopFile",
            "CreatePublishedFileUpdateRequest",
            "UpdatePublishedFileFile",
            "UpdatePublishedFilePreviewFile",
            "UpdatePublishedFileTitle",
            "UpdatePublishedFileDescription",
            "UpdatePublishedFileVisibility",
            "UpdatePublishedFileTags",
            "CommitPublishedFileUpdate",
            "GetPublishedFileDetails",
            "DeletePublishedFile",
            "EnumerateUserPublishedFiles",
            "SubscribePublishedFile",
            "EnumerateUserSubscribedFiles",
            "UnsubscribePublishedFile",
            "UpdatePublishedFileSetChangeDescription",
            "GetPublishedItemVoteDetails",
            "UpdateUserPublishedItemVote",
            "GetUserPublishedItemVoteDetails",
            "EnumerateUserSharedWorkshopFiles",
            "PublishVideo",
            "SetUserPublishedFileAction",
            "EnumeratePublishedFilesByUserAction",
            "EnumeratePublishedWorkshopFiles",
            "UGCDownloadToLocation",
        ],
        CODE_32,
    ),
    Version::new(
        "STEAMREMOTESTORAGE_INTERFACE_VERSION013",
        &[
            "FileWrite",
            "FileRead",
            "FileWriteAsync",
            "FileReadAsync",
            "FileReadAsyncComplete",
            "FileForget",
            "FileDelete",
            "FileShare",
            "SetSyncPlatforms",
            "FileWriteStreamOpen",
            "FileWriteStreamWriteChunk",
            "FileWriteStreamClose",
            "FileWriteStreamCancel",
            "FileExists",
            "FilePersisted",
            "GetFileSize",
            "GetFileTimestamp",
            "GetSyncPlatforms",
            "GetFileCount",
            "GetFileNameAndSize",
            "GetQuota",
            "IsCloudEnabledForAccount",
            "IsCloudEnabledForApp",
            "SetCloudEnabledForApp",
            "UGCDownload",
            "GetUGCDownloadProgress",
            "GetUGCDetails",
            "UGCRead",
            "GetCachedUGCCount",
            "GetCachedUGCHandle",
            "PublishWorkshopFile",
            "CreatePublishedFileUpdateRequest",
            "UpdatePublishedFileFile",
            "UpdatePublishedFilePreviewFile",
            "UpdatePublishedFileTitle",
            "UpdatePublishedFileDescription",
            "UpdatePublishedFileVisibility",
            "UpdatePublishedFileTags",
            "CommitPublishedFileUpdate",
            "GetPublishedFileDetails",
            "DeletePublishedFile",
            "EnumerateUserPublishedFiles",
            "SubscribePublishedFile",
            "EnumerateUserSubscribedFiles",
            "UnsubscribePublishedFile",
            "UpdatePublishedFileSetChangeDescription",
            "GetPublishedItemVoteDetails",
            "UpdateUserPublishedItemVote",
            "GetUserPublishedItemVoteDetails",
            "EnumerateUserSharedWorkshopFiles",
            "PublishVideo",
            "SetUserPublishedFileAction",
            "EnumeratePublishedFilesByUserAction",
            "EnumeratePublishedWorkshopFiles",
            "UGCDownloadToLocation",
        ],
        CODE_32,
    ),
    Version::new(
        "STEAMREMOTESTORAGE_INTERFACE_VERSION014",
        &[
            "FileWrite",
            "FileRead",
            "FileWriteAsync",
            "FileReadAsync",
            "FileReadAsyncComplete",
            "FileForget",
            "FileDelete",
            "FileShare",
            "SetSyncPlatforms",
            "FileWriteStreamOpen",
            "FileWriteStreamWriteChunk",
            "FileWriteStreamClose",
            "FileWriteStreamCancel",
            "FileExists",
            "FilePersisted",
            "GetFileSize",
            "GetFileTimestamp",
            "GetSyncPlatforms",
            "GetFileCount",
            "GetFileNameAndSize",
            "GetQuota",
            "IsCloudEnabledForAccount",
            "IsCloudEnabledForApp",
            "SetCloudEnabledForApp",
            "UGCDownload",
            "GetUGCDownloadProgress",
            "GetUGCDetails",
            "UGCRead",
            "GetCachedUGCCount",
            "GetCachedUGCHandle",
            "PublishWorkshopFile",
            "CreatePublishedFileUpdateRequest",
            "UpdatePublishedFileFile",
            "UpdatePublishedFilePreviewFile",
            "UpdatePublishedFileTitle",
            "UpdatePublishedFileDescription",
            "UpdatePublishedFileVisibility",
            "UpdatePublishedFileTags",
            "CommitPublishedFileUpdate",
            "GetPublishedFileDetails",
            "DeletePublishedFile",
            "EnumerateUserPublishedFiles",
            "SubscribePublishedFile",
            "EnumerateUserSubscribedFiles",
            "UnsubscribePublishedFile",
            "UpdatePublishedFileSetChangeDescription",
            "GetPublishedItemVoteDetails",
            "UpdateUserPublishedItemVote",
            "GetUserPublishedItemVoteDetails",
            "EnumerateUserSharedWorkshopFiles",
            "PublishVideo",
            "SetUserPublishedFileAction",
            "EnumeratePublishedFilesByUserAction",
            "EnumeratePublishedWorkshopFiles",
            "UGCDownloadToLocation",
        ],
        CODE_64,
    ),
    Version::new(
        "STEAMREMOTESTORAGE_INTERFACE_VERSION016",
        &[
            "FileWrite",
            "FileRead",
            "FileWriteAsync",
            "FileReadAsync",
            "FileReadAsyncComplete",
            "FileForget",
            "FileDelete",
            "FileShare",
            "SetSyncPlatforms",
            "FileWriteStreamOpen",
            "FileWriteStreamWriteChunk",
            "FileWriteStreamClose",
            "FileWriteStreamCancel",
            "FileExists",
            "FilePersisted",
            "GetFileSize",
            "GetFileTimestamp",
            "GetSyncPlatforms",
            "GetFileCount",
            "GetFileNameAndSize",
            "GetQuota",
            "IsCloudEnabledForAccount",
            "IsCloudEnabledForApp",
            "SetCloudEnabledForApp",
            "UGCDownload",
            "GetUGCDownloadProgress",
            "GetUGCDetails",
            "UGCRead",
            "GetCachedUGCCount",
            "GetCachedUGCHandle",
            "PublishWorkshopFile",
            "CreatePublishedFileUpdateRequest",
            "UpdatePublishedFileFile",
            "UpdatePublishedFilePreviewFile",
            "UpdatePublishedFileTitle",
            "UpdatePublishedFileDescription",
            "UpdatePublishedFileVisibility",
            "UpdatePublishedFileTags",
            "CommitPublishedFileUpdate",
            "GetPublishedFileDetails",
            "DeletePublishedFile",
            "EnumerateUserPublishedFiles",
            "SubscribePublishedFile",
            "EnumerateUserSubscribedFiles",
            "UnsubscribePublishedFile",
            "UpdatePublishedFileSetChangeDescription",
            "GetPublishedItemVoteDetails",
            "UpdateUserPublishedItemVote",
            "GetUserPublishedItemVoteDetails",
            "EnumerateUserSharedWorkshopFiles",
            "PublishVideo",
            "SetUserPublishedFileAction",
            "EnumeratePublishedFilesByUserAction",
            "EnumeratePublishedWorkshopFiles",
            "UGCDownloadToLocation",
            "GetLocalFileChangeCount",
            "GetLocalFileChange",
            "BeginFileWriteBatch",
            "EndFileWriteBatch",
        ],
        CODE_64,
    ),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_stay_inside_the_folder() {
        assert_eq!(relative("save.dat"), Some(PathBuf::from("save.dat")));
        assert_eq!(relative("saves\\slot 1.sav"), Some(PathBuf::from("saves/slot 1.sav")));
        assert_eq!(relative("/a//b/./c"), Some(PathBuf::from("a/b/c")));
        assert_eq!(relative("../escape"), None);
        assert_eq!(relative("a/../../b"), None);
        assert_eq!(relative(""), None);
        assert_eq!(relative("./"), None);
        assert_eq!(relative(&"x".repeat(MAX_NAME + 1)), None);
    }

    #[test]
    fn listing_walks_folders() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("saves/old")).unwrap();
        fs::write(tmp.path().join("b.cfg"), "12").unwrap();
        fs::write(tmp.path().join("saves/old/1.sav"), "1").unwrap();
        assert_eq!(
            list(tmp.path()),
            [("b.cfg".to_owned(), 2), ("saves/old/1.sav".to_owned(), 1)]
        );
    }

    #[test]
    fn listing_skips_names_that_are_not_utf8() {
        use std::os::unix::ffi::OsStrExt;
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("ok.sav"), "1").unwrap();
        fs::write(tmp.path().join(std::ffi::OsStr::from_bytes(b"bad\xff.sav")), "1").unwrap();
        assert_eq!(list(tmp.path()), [("ok.sav".to_owned(), 1)]);
    }

    #[test]
    fn symlinks_are_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::create_dir(tmp.path().join("saves")).unwrap();
        std::os::unix::fs::symlink(outside.path(), tmp.path().join("link")).unwrap();
        std::os::unix::fs::symlink(outside.path().join("f"), tmp.path().join("saves/f")).unwrap();
        assert!(!through_link(tmp.path(), Path::new("saves/new/1.sav")));
        assert!(through_link(tmp.path(), Path::new("link/authorized_keys")));
        assert!(through_link(tmp.path(), Path::new("saves/f")));
    }

    #[test]
    fn reads_stop_at_the_file_end() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("s.cfg");
        fs::write(&file, "settings").unwrap();
        let data = read(&file, 2, 64 << 20).unwrap();
        assert_eq!(data, b"ttings");
        assert!(data.capacity() < 64);
        assert!(read(&file, 100, 10).unwrap().is_empty());
    }

    #[test]
    fn uncollected_reads_are_bounded() {
        let mut reads = BTreeMap::new();
        keep_read(&mut reads, 1, vec![0; MAX_PENDING_READS / 2]);
        keep_read(&mut reads, 2, vec![0; MAX_PENDING_READS / 2]);
        assert_eq!(reads.keys().copied().collect::<Vec<_>>(), [1, 2]);
        keep_read(&mut reads, 3, vec![0; 1]);
        assert_eq!(reads.keys().copied().collect::<Vec<_>>(), [2, 3]);
        keep_read(&mut reads, 4, vec![0; MAX_PENDING_READS]);
        assert_eq!(reads.keys().copied().collect::<Vec<_>>(), [4]);
    }

    #[test]
    fn empty_uncollected_reads_are_bounded() {
        let mut reads = BTreeMap::new();
        for call in 1..=MAX_PENDING_READ_CALLS as u64 + 10 {
            keep_read(&mut reads, call, Vec::new());
        }
        assert_eq!(reads.len(), MAX_PENDING_READ_CALLS);
        assert_eq!(reads.first_key_value().map(|(k, _)| *k), Some(11));
    }

    #[test]
    fn reads_stop_at_the_largest_cloud_file() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("big.sav");
        fs::File::create(&file).unwrap().set_len(MAX_FILE as u64 + 1).unwrap();
        assert_eq!(read(&file, 0, usize::MAX).unwrap().len(), MAX_FILE);
    }
}
