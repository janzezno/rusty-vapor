//! Steam Cloud: keeps a game's `remote/` files in step with the account's cloud.
//!
//! Games write their Cloud files through the shim's `ISteamRemoteStorage`
//! into `<userdata>/<account id>/<appid>/remote/`, and Auto-Cloud files
//! (names starting with a `%root%`) wherever their app info's rules say: see
//! [`crate::auto_cloud`]. [`sync`] compares those files with the cloud's file
//! list and moves what changed, in either direction. Call it before a game
//! starts and after it exits, never while it runs: a file the game writes
//! during a sync may be read half-written.
//!
//! What was last the same on both sides is kept in `cloud.vdf` next to
//! `remote/`: the cloud's change number and each file's SHA-1. A file that
//! changed on one side only is copied to the other. A file that changed on
//! both is a [`Conflict`]: nothing happens to the app's files until the player
//! picks a [`Side`].
//!
//! Not handled here: encrypted files, which stop the sync with
//! [`Error::Encrypted`].
//!
//! The protocol is the `Cloud` unified service, as the current Steam client
//! uses it. File bodies go over HTTP to the hosts Steam names, with headers it
//! gives; those can carry signed credentials, so URLs and headers are never
//! logged or put in errors.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use sha1::{Digest, Sha1};
use steam_net::Connection;
use steam_net::cm::{HttpClient, HttpError};
use steam_proto::{
    CCloudAppExitSyncDoneNotification, CCloudAppLaunchIntentRequest, CCloudAppLaunchIntentResponse,
    CCloudBeginAppUploadBatchRequest, CCloudBeginAppUploadBatchResponse, CCloudClientBeginFileUploadRequest,
    CCloudClientBeginFileUploadResponse, CCloudClientCommitFileUploadRequest, CCloudClientCommitFileUploadResponse,
    CCloudClientConflictResolutionNotification, CCloudClientDeleteFileRequest, CCloudClientDeleteFileResponse,
    CCloudClientFileDownloadRequest, CCloudClientFileDownloadResponse, CCloudCompleteAppUploadBatchRequest,
    CCloudCompleteAppUploadBatchResponse, CCloudGetAppFileChangelistRequest, CCloudGetAppFileChangelistResponse,
    ClientCloudFileUploadBlockDetails, ECloudPendingRemoteOperation, ECloudStoragePersistState,
};

use crate::auto_cloud::{self, Folder};
use crate::vdf::{self, Vdf};

/// The sync record's file name, next to `remote/`.
pub const STATE_FILE: &str = "cloud.vdf";
/// Steam's largest Cloud file (`k_unMaxCloudFileChunkSize`).
const MAX_FILE: u64 = 100 * 1024 * 1024;
/// A zipped body can be a little larger than what it holds.
const MAX_BODY: u64 = MAX_FILE + 1024 * 1024;
const HTTP_TIMEOUT: Duration = Duration::from_secs(120);
/// `k_ERemoteStoragePlatformAll`.
const PLATFORM_ALL: u32 = u32::MAX;
/// `k_EHTTPMethodPOST`. Steam's storage hosts otherwise take PUT.
const HTTP_POST: i32 = 3;
const RESULT_OK: u32 = 1;
const RESULT_FAIL: u32 = 2;

/// Why a Cloud operation failed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A call to Steam failed, or the connection is gone.
    #[error(transparent)]
    Net(#[from] steam_net::Error),
    /// A file body could not be sent or fetched. The text has no URL in it:
    /// see the module docs.
    #[error("Steam Cloud transfer failed: {0}")]
    Http(String),
    /// A storage host answered with this non-success status.
    #[error("Steam Cloud storage answered HTTP {0}")]
    HttpStatus(u16),
    /// Steam keeps the file encrypted, or wants it uploaded encrypted.
    #[error("this game's Steam Cloud files are encrypted, which rusty-vapor can't sync yet")]
    Encrypted,
    /// Steam or a storage host sent something that makes no sense.
    #[error("bad data from Steam Cloud: {0}")]
    BadData(&'static str),
    /// Steam refused to commit the uploaded file with this cloud name.
    #[error("Steam Cloud did not take the file {0}")]
    NotCommitted(String),
    /// The file with this name is over Steam's 100 MiB a file, on either side.
    #[error("the Cloud file {0} is over Steam's 100 MiB a file")]
    TooLarge(String),
    /// Reading or writing the app's folder failed.
    #[error(transparent)]
    Io(#[from] io::Error),
    /// A disk task panicked or the runtime shut down under it; the panic,
    /// if any, was already reported by the panic hook.
    #[error("a Steam Cloud disk task stopped before it finished")]
    Stopped,
}

/// The platform a game runs as, which decides the cloud files meant for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    /// A Windows build, also under Proton.
    Windows,
    /// A native Linux build.
    Linux,
}

impl Platform {
    /// Its `ERemoteStoragePlatform` bit.
    fn bit(self) -> u32 {
        match self {
            Platform::Windows => 1,
            Platform::Linux => 1 << 3,
        }
    }
}

/// One Cloud file as one side has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct File {
    /// The name the game uses, with `/` between folders.
    pub name: String,
    /// SHA-1 of the content, uncompressed.
    pub sha: [u8; 20],
    /// Bytes, uncompressed.
    pub size: u64,
    /// Unix seconds: the cloud's timestamp, or the local file's modification time.
    pub time: u64,
    /// The `ERemoteStoragePlatform` bits the cloud syncs the file to. A local
    /// file has the bits of the cloud entry it matches, else all.
    pub platforms: u32,
}

/// What was last the same on both sides: the content of [`STATE_FILE`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncState {
    /// The cloud's change number the record is complete up to. 0 means never synced.
    pub change_number: u64,
    /// The files the last complete sync covered. A different scope requires a
    /// full changelist because earlier changes to excluded files were skipped.
    pub scope: String,
    /// Unix seconds when the sync that saved the record began, before it
    /// looked at any file. A file whose modification time is this second or
    /// later may have been rewritten after it was read without its time
    /// changing, so [`scan`] reads it again. 0 trusts no entry.
    pub started: u64,
    /// By [`key`]. `time` is the local file's modification time when it was
    /// recorded, so an unchanged file need not be hashed again.
    pub files: BTreeMap<String, File>,
}

impl SyncState {
    /// Reads `path`; empty if it is missing or unreadable, which makes the
    /// next sync treat every difference as a conflict rather than lose a file.
    pub fn load_from(path: &Path) -> Self {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) => {
                if err.kind() != io::ErrorKind::NotFound {
                    tracing::warn!(path = %path.display(), %err, "could not read the Steam Cloud sync record");
                }
                return Self::default();
            }
        };
        let Ok((_, root)) = vdf::parse_text(&text) else {
            tracing::warn!(path = %path.display(), "unreadable Steam Cloud sync record");
            return Self::default();
        };
        let number = |node: &Vdf, key: &str| u64::try_from(node.get(key)?.as_i64()?).ok();
        let files = root
            .get("files")
            .map(Vdf::entries)
            .unwrap_or_default()
            .iter()
            .filter_map(|(_, node)| {
                let name = node.get("name")?.as_str()?.to_owned();
                let file = File {
                    sha: from_hex(node.get("sha")?.as_str()?)?,
                    size: number(node, "size")?,
                    time: number(node, "time")?,
                    platforms: number(node, "platforms")
                        .and_then(|p| u32::try_from(p).ok())
                        .unwrap_or(PLATFORM_ALL),
                    name,
                };
                Some((key(&file.name)?, file))
            })
            .collect();
        SyncState {
            change_number: number(&root, "change_number").unwrap_or(0),
            scope: root.get("scope").and_then(Vdf::as_str).unwrap_or_default().to_owned(),
            started: number(&root, "started").unwrap_or(0),
            files,
        }
    }

    /// Writes `path`, replacing the old file in one step.
    ///
    /// # Errors
    /// When the folder can't be made or the file can't be written.
    pub fn save_to(&self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let files = self
            .files
            .values()
            .enumerate()
            .map(|(i, f)| {
                let entry = vec![
                    ("name".to_owned(), Vdf::Str(f.name.clone())),
                    ("sha".to_owned(), Vdf::Str(to_hex(&f.sha))),
                    ("size".to_owned(), Vdf::Str(f.size.to_string())),
                    ("time".to_owned(), Vdf::Str(f.time.to_string())),
                    ("platforms".to_owned(), Vdf::Str(f.platforms.to_string())),
                ];
                (i.to_string(), Vdf::Map(entry))
            })
            .collect();
        let root = Vdf::Map(vec![
            ("change_number".to_owned(), Vdf::Str(self.change_number.to_string())),
            ("scope".to_owned(), Vdf::Str(self.scope.clone())),
            ("started".to_owned(), Vdf::Str(self.started.to_string())),
            ("files".to_owned(), Vdf::Map(files)),
        ]);
        let tmp = path.with_extension("tmp");
        fs::write(&tmp, vdf::to_text("CloudSync", &root))?;
        fs::rename(&tmp, path)
    }
}

/// How the cloud lists a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Listed {
    /// The cloud has this file.
    Present,
    /// The file was deleted from the cloud.
    Deleted,
    /// Not for this sync: an Auto-Cloud file no rule here covers, an API file
    /// of a game that doesn't save through the API here, another platform's,
    /// forgotten, or with a name that can't be a path. Neither side's copy is touched
    /// and its record entry is kept as is.
    Ignored,
}

/// The cloud's answer to "what changed since the record".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Changelist {
    /// The cloud's change number now: what the record moves to once synced.
    pub change_number: u64,
    /// Only files changed since the record's change number are listed;
    /// otherwise every file is, and one not listed is gone from the cloud.
    pub delta: bool,
    /// Each listed file as the cloud has it, and how it is listed.
    pub files: Vec<(File, Listed)>,
}

impl Changelist {
    /// Marks recorded files outside this sync as ignored even when Steam's
    /// delta omits them. An explicit current-platform change still wins.
    fn ignore_outside(&mut self, record: &SyncState, platform: Platform, api_files: bool, folders: &[Folder]) {
        self.files.extend(
            record
                .files
                .values()
                .filter(|file| !handles(&file.name, file.platforms, platform, api_files, folders))
                .cloned()
                .map(|file| (file, Listed::Ignored)),
        );
    }

    /// Reads Steam's reply for a game running as `platform`. Files saved
    /// through the API count only with `api_files`; Auto-Cloud files only
    /// when one of `folders` covers them.
    pub fn from_response(
        reply: &CCloudGetAppFileChangelistResponse,
        platform: Platform,
        api_files: bool,
        folders: &[Folder],
    ) -> Self {
        let files = reply
            .files
            .iter()
            .map(|f| {
                let prefix = f
                    .path_prefix_index
                    .and_then(|i| reply.path_prefixes.get(i as usize))
                    .map_or("", String::as_str);
                let name = format!("{prefix}{}", f.file_name());
                let platforms = f.platforms_to_sync.filter(|&p| p != 0).unwrap_or(PLATFORM_ALL);
                let listed = if !handles(&name, platforms, platform, api_files, folders) || key(&name).is_none() {
                    Listed::Ignored
                } else {
                    match f.persist_state() {
                        ECloudStoragePersistState::KECloudStoragePersistStatePersisted => Listed::Present,
                        ECloudStoragePersistState::KECloudStoragePersistStateDeleted => Listed::Deleted,
                        // A file the game stopped syncing: it stays wherever it is.
                        ECloudStoragePersistState::KECloudStoragePersistStateForgotten => Listed::Ignored,
                    }
                };
                let file = File {
                    sha: f.sha_file().try_into().unwrap_or_default(),
                    size: u64::from(f.raw_file_size()),
                    time: f.time_stamp(),
                    platforms,
                    name,
                };
                (file, listed)
            })
            .collect();
        Changelist {
            change_number: reply.current_change_number(),
            delta: reply.is_only_delta(),
            files,
        }
    }
}

/// Whether a sync on `platform` of API files (with `api_files`) and of the
/// Auto-Cloud files in `folders` takes in the cloud file `name`.
fn handles(name: &str, platforms: u32, platform: Platform, api_files: bool, folders: &[Folder]) -> bool {
    if platforms & platform.bit() == 0 {
        return false;
    }
    if auto_cloud::is_auto_cloud(name) {
        auto_cloud::locate(folders, name).is_some()
    } else {
        api_files
    }
}

/// A stable marker for the local files this sync can reach. It changes when
/// a later sync needs the full cloud list to include formerly skipped files.
fn scope(platform: Platform, api_files: bool, folders: &[Folder]) -> String {
    let mut hash = Sha1::new();
    hash.update(platform.bit().to_le_bytes());
    hash.update([u8::from(api_files)]);
    hash.update((folders.len() as u64).to_le_bytes());
    for folder in folders {
        let dir = folder.dir.to_string_lossy();
        for field in [folder.cloud_prefix.as_str(), folder.pattern.as_str(), dir.as_ref()] {
            hash.update((field.len() as u64).to_le_bytes());
            hash.update(field.as_bytes());
        }
        hash.update([u8::from(folder.recursive)]);
    }
    to_hex(&hash.finalize())
}

/// A file to copy from one side to the other.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transfer {
    /// Its name in `remote/`.
    pub local_name: String,
    /// Its name in the cloud. Names match without regard to case, as Steam
    /// treats them; each side keeps the spelling it has.
    pub cloud_name: String,
    /// The side it is copied from.
    pub file: File,
}

/// A file that changed on both sides since the last sync. `None` on a side
/// means the file was deleted there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    /// The copy in `remote/`.
    pub local: Option<File>,
    /// The copy in the cloud.
    pub cloud: Option<File>,
}

/// Which copy a conflict keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    /// The copy in `remote/`: it is uploaded, or its absence deletes the cloud's.
    Local,
    /// The cloud's copy: it is downloaded, or its absence deletes the local one.
    Cloud,
}

/// What a sync has to do.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    /// Cloud files to bring into `remote/`.
    pub download: Vec<Transfer>,
    /// Names in `remote/`.
    pub delete_local: Vec<String>,
    /// Local files to send to the cloud.
    pub upload: Vec<Transfer>,
    /// Names in the cloud.
    pub delete_cloud: Vec<String>,
    /// Files changed on both sides, which wait for [`Plan::resolve`].
    pub conflicts: Vec<Conflict>,
    /// Files that are the same on both sides, as they are locally: recorded as synced.
    pub same: Vec<File>,
    /// Record entries, by [`key`], for files now gone from both sides.
    pub forget: Vec<String>,
}

impl Plan {
    /// Whether nothing needs copying or deleting, and no conflict waits.
    /// The record may still change through [`Plan::same`] and [`Plan::forget`].
    pub fn is_empty(&self) -> bool {
        self.download.is_empty()
            && self.delete_local.is_empty()
            && self.upload.is_empty()
            && self.delete_cloud.is_empty()
            && self.conflicts.is_empty()
    }

    /// Settles every conflict in favour of `side`: the kept copy is copied
    /// over the other, and a kept absence deletes the other side's file.
    /// [`Plan::conflicts`] is empty afterwards.
    pub fn resolve(&mut self, side: Side) {
        for Conflict { local, cloud } in std::mem::take(&mut self.conflicts) {
            let (local_name, cloud_name) = names(local.as_ref(), cloud.as_ref(), None);
            match (side, local, cloud) {
                (Side::Local, Some(file), _) => self.upload.push(Transfer {
                    local_name,
                    cloud_name,
                    file,
                }),
                (Side::Local, None, _) => self.delete_cloud.push(cloud_name),
                (Side::Cloud, _, Some(file)) => self.download.push(Transfer {
                    local_name,
                    cloud_name,
                    file,
                }),
                (Side::Cloud, _, None) => self.delete_local.push(local_name),
            }
        }
    }

    /// Before a game starts, an Auto-Cloud file missing here is brought back
    /// from the cloud instead of being deleted there. `record` is the one
    /// the plan was made from.
    ///
    /// Those files live in folders rusty-vapor doesn't own: a Wine prefix
    /// that was deleted, or a reinstall, empties them between plays. A save
    /// the game deletes is gone by the time it exits, and the sync after the
    /// exit deletes it from the cloud.
    pub fn restore_auto_cloud(&mut self, record: &SyncState) {
        let restored: Vec<Transfer> = self
            .delete_cloud
            .extract_if(.., |name| auto_cloud::is_auto_cloud(name))
            .filter_map(|name| {
                // Planned as a cloud delete only when the cloud still has the
                // recorded copy, so that copy is what is downloaded.
                let file = record.files.get(&key(&name)?)?.clone();
                Some(Transfer {
                    local_name: name.clone(),
                    cloud_name: name,
                    file,
                })
            })
            .collect();
        self.download.extend(restored);
        let missing: Vec<Conflict> = self
            .conflicts
            .extract_if(.., |c| {
                c.local.is_none() && c.cloud.as_ref().is_some_and(|f| auto_cloud::is_auto_cloud(&f.name))
            })
            .collect();
        for Conflict { cloud, .. } in missing {
            let file = cloud.expect("kept only with a cloud copy");
            self.download.push(Transfer {
                local_name: file.name.clone(),
                cloud_name: file.name.clone(),
                file,
            });
        }
    }
}

/// The name a file is matched by on both sides: lowercase, `/` between
/// folders, empty and `.` parts dropped. `None` for a name that can't be a
/// path in `remote/`: empty once those are dropped, or with a `..` part.
pub fn key(name: &str) -> Option<String> {
    let rel = relative(name)?;
    let parts: Vec<_> = rel
        .iter()
        .map(|p| p.to_str().map(str::to_lowercase))
        .collect::<Option<_>>()?;
    Some(parts.join("/"))
}

/// `name` as a path inside `remote/`, by the shim's rules: `/` or `\`
/// between folders, `..` refused, empty parts dropped.
fn relative(name: &str) -> Option<PathBuf> {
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

/// Works out what a sync has to do, from the record, the files in `remote/`
/// (by [`key`]) and the cloud's changes.
///
/// Each file is compared on three sides: local, cloud and record. One that
/// changed on one side only is copied or deleted on the other; one that
/// changed on both is a [`Conflict`]. A key the cloud lists only as
/// [`Listed::Ignored`] is left out whole, local copy and record included.
pub fn plan(record: &SyncState, local: &BTreeMap<String, File>, changes: &Changelist) -> Plan {
    let mut cloud: BTreeMap<String, Option<File>> = if changes.delta {
        record.files.iter().map(|(k, f)| (k.clone(), Some(f.clone()))).collect()
    } else {
        BTreeMap::new()
    };
    let (mut listed_keys, mut ignored) = (BTreeSet::new(), BTreeSet::new());
    for (file, listed) in &changes.files {
        let Some(k) = key(&file.name) else { continue };
        match listed {
            Listed::Present => cloud.insert(k.clone(), Some(file.clone())),
            Listed::Deleted => cloud.insert(k.clone(), None),
            Listed::Ignored => {
                ignored.insert(k);
                continue;
            }
        };
        listed_keys.insert(k);
    }
    // An ignored cloud file may belong to another platform: uploading a local
    // file of the same name would replace it for every platform.
    ignored.retain(|k| !listed_keys.contains(k));

    let keys: BTreeSet<&String> = local.keys().chain(cloud.keys()).chain(record.files.keys()).collect();
    let mut plan = Plan::default();
    for k in keys.into_iter().filter(|k| !ignored.contains(*k)) {
        let c = cloud.get(k).and_then(Option::as_ref);
        let b = record.files.get(k);
        // An upload sets the platforms the cloud syncs the file to, so it
        // keeps the ones the cloud has, not all of them.
        let platforms = c.or(b).map_or(PLATFORM_ALL, |f| f.platforms);
        let l = local.get(k).map(|f| File { platforms, ..f.clone() });
        let l = l.as_ref();
        let (local_name, cloud_name) = names(l, c, b);
        if same(l, c) {
            match l {
                Some(file) => plan.same.push(file.clone()),
                // Gone from both sides: a stale entry would make a new file
                // of this name look changed on both.
                None if b.is_some() => plan.forget.push(k.clone()),
                None => {}
            }
        } else if same(l, b) {
            match c {
                Some(file) => plan.download.push(Transfer {
                    local_name,
                    cloud_name,
                    file: file.clone(),
                }),
                None => plan.delete_local.push(local_name),
            }
        } else if same(c, b) {
            match l {
                Some(file) => plan.upload.push(Transfer {
                    local_name,
                    cloud_name,
                    file: file.clone(),
                }),
                None => plan.delete_cloud.push(cloud_name),
            }
        } else {
            plan.conflicts.push(Conflict {
                local: l.cloned(),
                cloud: c.cloned(),
            });
        }
    }
    plan
}

fn same(a: Option<&File>, b: Option<&File>) -> bool {
    a.map(|f| f.sha) == b.map(|f| f.sha)
}

/// The names a file goes by on each side: each side's own if it has one.
fn names(local: Option<&File>, cloud: Option<&File>, record: Option<&File>) -> (String, String) {
    let pick = |first: Option<&File>, second: Option<&File>| {
        first.or(second).or(record).map(|f| f.name.clone()).unwrap_or_default()
    };
    (pick(local, cloud), pick(cloud, local))
}

/// The files in `remote/`, by [`key`]. A file whose size and modification
/// time match the record, with that time before [`SyncState::started`],
/// keeps the record's SHA-1 instead of being read. Symlinks and names that
/// aren't UTF-8 are skipped: the shim makes neither.
///
/// # Errors
/// When a file can't be read; a missing folder is no files.
pub fn scan(remote: &Path, record: &SyncState) -> io::Result<BTreeMap<String, File>> {
    fn walk(dir: &Path, prefix: &str, record: &SyncState, out: &mut BTreeMap<String, File>) -> io::Result<()> {
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(err),
        };
        for entry in entries {
            let entry = entry?;
            let kind = entry.file_type()?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            let name = format!("{prefix}{name}");
            if kind.is_dir() {
                walk(&entry.path(), &format!("{name}/"), record, out)?;
                continue;
            }
            if !kind.is_file() {
                continue;
            }
            let Some(k) = key(&name) else { continue };
            let file = local_file(record, &k, name, &entry.path())?;
            out.insert(k, file);
        }
        Ok(())
    }
    let mut out = BTreeMap::new();
    walk(remote, "", record, &mut out)?;
    Ok(out)
}

/// The Auto-Cloud files in `folders`, by [`key`], read as [`scan`] reads
/// `remote/`. Each file is found once, under the first folder that covers it.
///
/// # Errors
/// When a folder or file can't be read; a missing folder is no files.
pub fn scan_auto_cloud(folders: &[Folder], record: &SyncState) -> io::Result<BTreeMap<String, File>> {
    let mut out = BTreeMap::new();
    for folder in folders {
        for (name, path) in auto_cloud::list(folder)? {
            let Some(k) = key(&name) else { continue };
            if let std::collections::btree_map::Entry::Vacant(slot) = out.entry(k) {
                let file = local_file(record, slot.key(), name, &path)?;
                slot.insert(file);
            }
        }
    }
    Ok(out)
}

/// The file at `path`, named `name` with key `k`: the record's SHA-1 if
/// its size and time say it is unchanged, else read.
fn local_file(record: &SyncState, k: &str, name: String, path: &Path) -> io::Result<File> {
    let meta = fs::metadata(path)?;
    let time = mtime(&meta);
    // Times are whole seconds: a same-size rewrite in the second the
    // file was last read would look unchanged, so those are read again.
    Ok(match record.files.get(k) {
        Some(known) if known.size == meta.len() && known.time == time && time < record.started => {
            File { name, ..known.clone() }
        }
        _ => {
            let (sha, size) = hash_file(path)?;
            File {
                name,
                sha,
                size,
                time,
                platforms: PLATFORM_ALL,
            }
        }
    })
}

fn mtime(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs())
}

fn hash_file(path: &Path) -> io::Result<([u8; 20], u64)> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha1::new();
    let mut buf = vec![0; 64 * 1024];
    let mut size = 0;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        size += n as u64;
    }
    Ok((hasher.finalize().into(), size))
}

fn sha1(data: &[u8]) -> [u8; 20] {
    Sha1::digest(data).into()
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn from_hex(text: &str) -> Option<[u8; 20]> {
    if text.len() != 40 {
        return None;
    }
    let mut out = [0; 20];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(text.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

/// What a sync needs to talk to Steam about one app.
pub struct Ctx<'a> {
    /// The logged-on connection the `Cloud` service calls go over.
    pub conn: &'a Connection,
    /// For file bodies to and from the storage hosts.
    pub http: &'a HttpClient,
    /// The app whose files are synced.
    pub appid: u32,
    /// `<userdata>/<account id>/<appid>`: holds `remote/` and [`STATE_FILE`].
    pub app_dir: &'a Path,
    /// The platform the game runs as here.
    pub platform: Platform,
    /// Whether the game saves through the shim's `ISteamRemoteStorage` here,
    /// so `remote/` is synced. Without, the cloud's API files are left alone.
    pub api_files: bool,
    /// Where the game's Auto-Cloud files are here; empty for none.
    pub auto_cloud: &'a [Folder],
    /// Whether the game starts after this sync, rather than having exited:
    /// see [`Plan::restore_auto_cloud`].
    pub launching: bool,
    /// This install's [`client_id`].
    pub client_id: u64,
    /// The name other machines see for this one.
    pub machine_name: &'a str,
    /// This client's Steam cell id, sent with each upload.
    pub cell_id: u32,
}

/// What a sync did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    /// Files brought into `remote/`.
    pub downloaded: usize,
    /// Files sent to the cloud.
    pub uploaded: usize,
    /// Files deleted from `remote/`.
    pub deleted_local: usize,
    /// Files deleted from the cloud.
    pub deleted_cloud: usize,
}

/// How a sync ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Both sides match now; this is what moved.
    Synced(Report),
    /// Nothing was changed: the player has to pick a side, then sync again
    /// with it.
    Conflicts(Vec<Conflict>),
}

/// Syncs the app's `remote/` folder with the cloud, both ways. With
/// `choice`, conflicts are settled in its favour, and Steam is told so once
/// the sync has gone through; without, any conflict stops the sync before
/// anything changes.
///
/// The record is saved even when a step fails, so what was done counts.
///
/// # Errors
/// From Steam, the storage hosts or the disk. An encrypted file stops the
/// sync with [`Error::Encrypted`] before that file is touched. A disk task
/// that panics or is cancelled gives [`Error::Stopped`].
pub async fn sync(ctx: &Ctx<'_>, choice: Option<Side>) -> Result<Outcome, Error> {
    let state_path = ctx.app_dir.join(STATE_FILE);
    let remote = ctx.app_dir.join("remote");
    let (mut record, local) = {
        let (state_path, remote) = (state_path.clone(), remote.clone());
        let (api_files, folders) = (ctx.api_files, ctx.auto_cloud.to_vec());
        blocking(move || {
            let mut record = SyncState::load_from(&state_path);
            // Taken before the scan, so a file rewritten after being read has
            // a time no earlier than this.
            let started = std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            let mut local = if api_files {
                scan(&remote, &record)?
            } else {
                BTreeMap::new()
            };
            local.extend(scan_auto_cloud(&folders, &record)?);
            record.started = started;
            Ok::<_, io::Error>((record, local))
        })
        .await??
    };
    let target_scope = scope(ctx.platform, ctx.api_files, ctx.auto_cloud);
    let since = if record.scope == target_scope {
        record.change_number
    } else {
        0
    };
    let mut changes = changelist(ctx, since).await?;
    changes.ignore_outside(&record, ctx.platform, ctx.api_files, ctx.auto_cloud);
    let mut plan = plan(&record, &local, &changes);
    if ctx.launching {
        plan.restore_auto_cloud(&record);
    }
    let mut resolved = None;
    if !plan.conflicts.is_empty() {
        let Some(side) = choice else {
            tracing::info!(appid = ctx.appid, count = plan.conflicts.len(), "Steam Cloud conflict");
            return Ok(Outcome::Conflicts(plan.conflicts));
        };
        plan.resolve(side);
        resolved = Some(side);
    }
    tracing::info!(
        appid = ctx.appid,
        change = changes.change_number,
        delta = changes.delta,
        download = plan.download.len(),
        upload = plan.upload.len(),
        delete_local = plan.delete_local.len(),
        delete_cloud = plan.delete_cloud.len(),
        "Steam Cloud sync"
    );

    for file in std::mem::take(&mut plan.same) {
        record
            .files
            .insert(key(&file.name).expect("scanned names have keys"), file);
    }
    for k in std::mem::take(&mut plan.forget) {
        record.files.remove(&k);
    }
    let mut report = Report::default();
    let disk = Disk {
        app_dir: ctx.app_dir.to_path_buf(),
        remote,
        folders: ctx.auto_cloud,
    };
    let result = apply(ctx, &plan, &disk, &mut record, &mut report).await;
    // A file not brought down would be missed by the next delta list, so the
    // record only moves on when every download and local delete went through.
    if result.is_ok() {
        record.change_number = changes.change_number;
        record.scope = target_scope;
    }
    let saved = {
        let record = record.clone();
        blocking(move || record.save_to(&state_path)).await
    };
    result?;
    saved??;
    // Only now: Steam should not hear of a choice that was never carried out.
    if let Some(side) = resolved {
        ctx.conn.notify_service(
            "Cloud.ClientConflictResolution#1",
            &CCloudClientConflictResolutionNotification {
                appid: Some(ctx.appid),
                chose_local_files: Some(side == Side::Local),
            },
        )?;
    }
    Ok(Outcome::Synced(report))
}

/// Runs disk work off the async threads. A panic or cancellation becomes
/// [`Error::Stopped`] rather than taking the caller down.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T, Error> {
    tokio::task::spawn_blocking(work).await.map_err(|_| Error::Stopped)
}

/// Carries out `plan`, updating `record` and `report` as each download or
/// local delete is done, and for the uploads and cloud deletes once their
/// batch is complete.
async fn apply(
    ctx: &Ctx<'_>,
    plan: &Plan,
    disk: &Disk<'_>,
    record: &mut SyncState,
    report: &mut Report,
) -> Result<(), Error> {
    for copy in &plan.download {
        let written = download(ctx, copy, disk).await?;
        record
            .files
            .insert(key(&written.name).expect("names in a plan have keys"), written);
        report.downloaded += 1;
    }
    for name in &plan.delete_local {
        let spot = disk.spot(name)?;
        blocking(move || spot.delete()).await??;
        record.files.remove(&key(name).expect("names in a plan have keys"));
        report.deleted_local += 1;
    }
    if !plan.upload.is_empty() || !plan.delete_cloud.is_empty() {
        upload(ctx, plan, disk, record, report).await?;
    }
    Ok(())
}

/// Asks Steam what changed since `since`.
async fn changelist(ctx: &Ctx<'_>, since: u64) -> Result<Changelist, Error> {
    let reply: CCloudGetAppFileChangelistResponse = ctx
        .conn
        .call_service(
            "Cloud.GetAppFileChangelist#1",
            &CCloudGetAppFileChangelistRequest {
                appid: Some(ctx.appid),
                synced_change_number: Some(since),
            },
        )
        .await?;
    Ok(Changelist::from_response(
        &reply,
        ctx.platform,
        ctx.api_files,
        ctx.auto_cloud,
    ))
}

/// Brings `copy` down to its place on disk and returns it as it now is there.
async fn download(ctx: &Ctx<'_>, copy: &Transfer, disk: &Disk<'_>) -> Result<File, Error> {
    // Looked up first: a name with no place here is not worth fetching.
    let spot = disk.spot(&copy.local_name)?;
    let reply: CCloudClientFileDownloadResponse = ctx
        .conn
        .call_service(
            "Cloud.ClientFileDownload#1",
            &CCloudClientFileDownloadRequest {
                appid: Some(ctx.appid),
                filename: Some(copy.cloud_name.clone()),
                ..Default::default()
            },
        )
        .await?;
    if reply.encrypted() {
        return Err(Error::Encrypted);
    }
    if u64::from(reply.raw_file_size()) > MAX_FILE {
        return Err(Error::TooLarge(copy.cloud_name.clone()));
    }
    let url =
        url(reply.url_host(), reply.url_path(), reply.use_https()).ok_or(Error::BadData("no download address"))?;
    let mut request = ctx.http.get(url).timeout(HTTP_TIMEOUT);
    for header in &reply.request_headers {
        request = request.header(header.name(), header.value());
    }
    let mut response = request.send().await.map_err(http_error)?;
    if !response.status().is_success() {
        return Err(Error::HttpStatus(response.status().as_u16()));
    }
    let too_large = || Error::TooLarge(copy.cloud_name.clone());
    let announced = response.content_length().unwrap_or(0);
    if announced > MAX_BODY {
        return Err(too_large());
    }
    // Content-Length may be missing or wrong, so the cap holds as the body
    // arrives, not only against the header.
    let mut body = Vec::with_capacity(announced as usize);
    while let Some(chunk) = response.chunk().await.map_err(http_error)? {
        if (body.len() + chunk.len()) as u64 > MAX_BODY {
            return Err(too_large());
        }
        body.extend_from_slice(&chunk);
    }
    let data = unpack(&body, reply.file_size(), reply.raw_file_size())?;
    if sha1(&data) != copy.file.sha {
        return Err(Error::BadData("a downloaded file does not match its checksum"));
    }
    let (name, time) = (copy.local_name.clone(), copy.file.time);
    let written = blocking(move || spot.write(&name, &data, time)).await??;
    Ok(File {
        platforms: copy.file.platforms,
        ..written
    })
}

/// A download's body as the file: unzipped when Steam sent it zipped, which
/// its two sizes tell.
fn unpack(body: &[u8], file_size: u32, raw_size: u32) -> Result<Vec<u8>, Error> {
    let data = if file_size != raw_size || (body.len() != raw_size as usize && steam_content::zip::is_zip(body)) {
        steam_content::zip::first_entry(body).map_err(|_| Error::BadData("a downloaded file does not unzip"))?
    } else {
        body.to_vec()
    };
    if data.len() != raw_size as usize {
        return Err(Error::BadData("a downloaded file has the wrong size"));
    }
    Ok(data)
}

/// The HTTP client's error, without the URL, which can carry credentials.
fn http_error(err: HttpError) -> Error {
    Error::Http(err.without_url().to_string())
}

fn url(host: &str, path: &str, https: bool) -> Option<String> {
    if host.is_empty() || host.contains(['/', '?', '#', '@']) {
        return None;
    }
    let scheme = if https { "https" } else { "http" };
    let slash = if path.starts_with('/') { "" } else { "/" };
    Some(format!("{scheme}://{host}{slash}{path}"))
}

/// Where a sync's files are on disk.
struct Disk<'a> {
    /// `<userdata>/<account id>/<appid>`.
    app_dir: PathBuf,
    /// `remote/` in `app_dir`.
    remote: PathBuf,
    /// The game's Auto-Cloud folders here.
    folders: &'a [Folder],
}

impl Disk<'_> {
    /// Where the file `name` belongs. Works nothing out on disk yet.
    fn spot(&self, name: &str) -> io::Result<Spot> {
        if !auto_cloud::is_auto_cloud(name) {
            return Ok(Spot::Remote {
                app_dir: self.app_dir.clone(),
                remote: self.remote.clone(),
                name: name.to_owned(),
            });
        }
        // Plans only hold Auto-Cloud names that a folder covers.
        let (folder, rel) = auto_cloud::locate(self.folders, name).ok_or_else(|| unsafe_name(name))?;
        Ok(Spot::Folder {
            dir: folder.dir.clone(),
            rel,
            name: name.to_owned(),
        })
    }
}

/// One file's place on disk.
enum Spot {
    /// `name` in `remote/`.
    Remote {
        app_dir: PathBuf,
        remote: PathBuf,
        name: String,
    },
    /// `rel` under an Auto-Cloud folder `dir`; `name` is its cloud name.
    Folder { dir: PathBuf, rel: PathBuf, name: String },
}

impl Spot {
    /// The file's path, if no part of it below its folder is a symlink.
    fn path(&self) -> io::Result<PathBuf> {
        match self {
            Spot::Remote { remote, name, .. } => local_path(remote, name),
            Spot::Folder { dir, rel, name } => inside(dir, rel, name),
        }
    }

    /// Puts `data` in place whole as the file `name`, dated `time`; see [`write_file`].
    fn write(&self, name: &str, data: &[u8], time: u64) -> io::Result<File> {
        match self {
            Spot::Remote { app_dir, remote, .. } => write_file(app_dir, remote, name, data, time),
            Spot::Folder { .. } => {
                let path = self.path()?;
                let parent = path.parent().ok_or_else(|| unsafe_name(name))?;
                fs::create_dir_all(parent)?;
                // Beside the file, as the folder may be on another disk than
                // rusty-vapor's data; `auto_cloud::list` never picks it up.
                let tmp = parent.join(format!("{}{}", auto_cloud::PARTIAL_PREFIX, unique()));
                let time = put_whole(&tmp, &path, name, data, time)?;
                Ok(File {
                    name: name.to_owned(),
                    sha: sha1(data),
                    size: data.len() as u64,
                    time,
                    platforms: PLATFORM_ALL,
                })
            }
        }
    }

    /// Deletes the file; a missing one is no error. Folders left empty go too
    /// in `remote/`, but not in an Auto-Cloud folder, which the game owns.
    fn delete(&self) -> io::Result<()> {
        match self {
            Spot::Remote { remote, name, .. } => delete_local(remote, name),
            Spot::Folder { .. } => match fs::remove_file(self.path()?) {
                Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
                _ => Ok(()),
            },
        }
    }
}

fn unsafe_name(name: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, format!("unsafe Cloud file name {name:?}"))
}

/// The file `name` in `remote/`, if the name is safe and no part of the path
/// is a symlink (which could lead out of the folder).
fn local_path(remote: &Path, name: &str) -> io::Result<PathBuf> {
    let rel = relative(name).ok_or_else(|| unsafe_name(name))?;
    inside(remote, &rel, name)
}

/// `base` joined with `rel`, if no part added is a symlink, which could lead
/// out of `base`. `name` is for the error.
fn inside(base: &Path, rel: &Path, name: &str) -> io::Result<PathBuf> {
    let mut at = base.to_path_buf();
    for part in rel.components() {
        if !matches!(part, std::path::Component::Normal(_)) {
            return Err(unsafe_name(name));
        }
        at.push(part);
        if fs::symlink_metadata(&at).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(unsafe_name(name));
        }
    }
    Ok(at)
}

/// A name for a temporary file no other write in this run uses, so a file
/// left by a crash is never written through.
fn unique() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!(
        "{}-download-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// Puts `data` in place whole, through `remote-partial/` beside `remote/` as
/// the shim does, and dates it `time`. Returns the file as recorded, for
/// all platforms.
fn write_file(app_dir: &Path, remote: &Path, name: &str, data: &[u8], time: u64) -> io::Result<File> {
    let path = local_path(remote, name)?;
    let partial = app_dir.join("remote-partial");
    fs::create_dir_all(&partial)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let time = put_whole(&partial.join(unique()), &path, name, data, time)?;
    Ok(File {
        name: name.to_owned(),
        sha: sha1(data),
        size: data.len() as u64,
        time,
        platforms: PLATFORM_ALL,
    })
}

/// Writes `data` to `tmp`, dates it `time` and renames it onto `path`, so
/// `path` is never half-written. Returns its time as the disk keeps it.
/// `name` is for the error when `path` is a folder.
fn put_whole(tmp: &Path, path: &Path, name: &str, data: &[u8], time: u64) -> io::Result<u64> {
    // A rename onto a folder fails with an error that names neither file.
    if fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()) {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("the Cloud file {name:?} has the name of a folder"),
        ));
    }
    let written = (|| -> io::Result<u64> {
        let mut file = fs::File::create(tmp)?;
        io::Write::write_all(&mut file, data)?;
        file.set_modified(UNIX_EPOCH + Duration::from_secs(time))?;
        file.sync_all()?;
        fs::rename(tmp, path)?;
        Ok(mtime(&fs::metadata(path)?))
    })();
    if written.is_err() {
        let _ = fs::remove_file(tmp);
    }
    written
}

/// Deletes `name` from `remote/`, then each folder above it that is left
/// empty, up to but not including `remote/`. A missing file is no error.
fn delete_local(remote: &Path, name: &str) -> io::Result<()> {
    let path = local_path(remote, name)?;
    match fs::remove_file(&path) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
        _ => {}
    }
    // The game sees folders through the shim's listing, so an empty one would
    // look like something the cloud still has. `remove_dir` stops at the
    // first folder that still holds anything.
    let mut dir = path.parent();
    while let Some(d) = dir.filter(|d| *d != remote && d.starts_with(remote)) {
        if fs::remove_dir(d).is_err() {
            break;
        }
        dir = d.parent();
    }
    Ok(())
}

/// Sends the plan's uploads and cloud deletes as one batch.
async fn upload(
    ctx: &Ctx<'_>,
    plan: &Plan,
    disk: &Disk<'_>,
    record: &mut SyncState,
    report: &mut Report,
) -> Result<(), Error> {
    let batch: CCloudBeginAppUploadBatchResponse = ctx
        .conn
        .call_service(
            "Cloud.BeginAppUploadBatch#1",
            &CCloudBeginAppUploadBatchRequest {
                appid: Some(ctx.appid),
                machine_name: Some(ctx.machine_name.to_owned()),
                files_to_upload: plan.upload.iter().map(|c| c.cloud_name.clone()).collect(),
                files_to_delete: plan.delete_cloud.clone(),
                client_id: Some(ctx.client_id),
                app_build_id: None,
            },
        )
        .await?;
    let batch_id = batch.batch_id();
    let result = upload_files(ctx, plan, disk, batch_id).await;
    let finished: Result<CCloudCompleteAppUploadBatchResponse, _> = ctx
        .conn
        .call_service(
            "Cloud.CompleteAppUploadBatchBlocking#1",
            &CCloudCompleteAppUploadBatchRequest {
                appid: Some(ctx.appid),
                batch_id: Some(batch_id),
                batch_eresult: Some(if result.is_ok() { RESULT_OK } else { RESULT_FAIL }),
            },
        )
        .await;
    let done = result?;
    finished?;
    // Only now: a delta list leaves out files whose change never landed, so
    // recording one early would make the next sync think it went through.
    for (k, file) in done {
        match file {
            Some(file) => {
                record.files.insert(k, file);
                report.uploaded += 1;
            }
            None => {
                record.files.remove(&k);
                report.deleted_cloud += 1;
            }
        }
    }
    Ok(())
}

/// Sends the batch's files and deletes. Returns each key with what the cloud
/// now has for it, `None` for a deleted file, to record once the batch is
/// complete.
async fn upload_files(
    ctx: &Ctx<'_>,
    plan: &Plan,
    disk: &Disk<'_>,
    batch_id: u64,
) -> Result<Vec<(String, Option<File>)>, Error> {
    let mut done = Vec::with_capacity(plan.upload.len() + plan.delete_cloud.len());
    for copy in &plan.upload {
        let spot = disk.spot(&copy.local_name)?;
        let (data, time) = blocking(move || {
            let path = spot.path()?;
            let data = fs::read(&path)?;
            Ok::<_, io::Error>((data, mtime(&fs::metadata(&path)?)))
        })
        .await??;
        if data.len() as u64 > MAX_FILE {
            return Err(Error::TooLarge(copy.local_name.clone()));
        }
        // Read again rather than trusting the scan: what is sent is what is recorded.
        let file = File {
            name: copy.local_name.clone(),
            sha: sha1(&data),
            size: data.len() as u64,
            time,
            platforms: copy.file.platforms,
        };
        upload_file(ctx, &copy.cloud_name, &file, &data, batch_id).await?;
        done.push((key(&file.name).expect("names in a plan have keys"), Some(file)));
    }
    for name in &plan.delete_cloud {
        let _: CCloudClientDeleteFileResponse = ctx
            .conn
            .call_service(
                "Cloud.ClientDeleteFile#1",
                &CCloudClientDeleteFileRequest {
                    appid: Some(ctx.appid),
                    filename: Some(name.clone()),
                    is_explicit_delete: Some(true),
                    upload_batch_id: Some(batch_id),
                },
            )
            .await?;
        done.push((key(name).expect("names in a plan have keys"), None));
    }
    Ok(done)
}

async fn upload_file(ctx: &Ctx<'_>, cloud_name: &str, file: &File, data: &[u8], batch_id: u64) -> Result<(), Error> {
    let size = u32::try_from(data.len()).map_err(|_| Error::TooLarge(cloud_name.to_owned()))?;
    let begin: CCloudClientBeginFileUploadResponse = ctx
        .conn
        .call_service(
            "Cloud.ClientBeginFileUpload#1",
            &CCloudClientBeginFileUploadRequest {
                appid: Some(ctx.appid),
                file_size: Some(size),
                raw_file_size: Some(size),
                file_sha: Some(file.sha.to_vec()),
                time_stamp: Some(file.time),
                filename: Some(cloud_name.to_owned()),
                platforms_to_sync: Some(file.platforms),
                cell_id: Some(ctx.cell_id),
                can_encrypt: Some(false),
                upload_batch_id: Some(batch_id),
                ..Default::default()
            },
        )
        .await?;
    let sent = if begin.encrypt_file() {
        Err(Error::Encrypted)
    } else {
        send_blocks(ctx.http, data, &begin.block_requests).await
    };
    if let Err(err) = &sent {
        tracing::warn!(appid = ctx.appid, %err, "a Steam Cloud upload failed");
    }
    let commit: CCloudClientCommitFileUploadResponse = ctx
        .conn
        .call_service(
            "Cloud.ClientCommitFileUpload#1",
            &CCloudClientCommitFileUploadRequest {
                transfer_succeeded: Some(sent.is_ok()),
                appid: Some(ctx.appid),
                file_sha: Some(file.sha.to_vec()),
                filename: Some(cloud_name.to_owned()),
            },
        )
        .await?;
    sent?;
    if !commit.file_committed() {
        return Err(Error::NotCommitted(cloud_name.to_owned()));
    }
    Ok(())
}

/// Sends each part of `data` where Steam asked for it.
async fn send_blocks(
    http: &HttpClient,
    data: &[u8],
    blocks: &[ClientCloudFileUploadBlockDetails],
) -> Result<(), Error> {
    for block in blocks {
        let body = block_body(data, block)?;
        let url =
            url(block.url_host(), block.url_path(), block.use_https()).ok_or(Error::BadData("no upload address"))?;
        let mut request = if block.http_method() == HTTP_POST {
            http.post(url)
        } else {
            http.put(url)
        };
        for header in &block.request_headers {
            request = request.header(header.name(), header.value());
        }
        let response = request
            .timeout(HTTP_TIMEOUT)
            .body(body)
            .send()
            .await
            .map_err(http_error)?;
        if !response.status().is_success() {
            return Err(Error::HttpStatus(response.status().as_u16()));
        }
    }
    Ok(())
}

/// What one upload request carries: the body Steam gave, or the part of
/// `data` it names.
fn block_body(data: &[u8], block: &ClientCloudFileUploadBlockDetails) -> Result<Vec<u8>, Error> {
    if let Some(body) = block.explicit_body_data.as_ref().filter(|b| !b.is_empty()) {
        return Ok(body.clone());
    }
    let start = usize::try_from(block.block_offset()).ok();
    let end = start.and_then(|s| s.checked_add(block.block_length() as usize));
    match (start, end) {
        (Some(start), Some(end)) if end <= data.len() => Ok(data[start..end].to_vec()),
        _ => Err(Error::BadData("an upload part lies outside the file")),
    }
}

/// Another machine's unfinished business with an app's cloud files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingOperation {
    /// What the machine is doing.
    pub kind: PendingKind,
    /// The name the machine gave Steam, to show the player.
    pub machine_name: String,
    /// When Steam last heard of it, in Unix seconds.
    pub updated: u32,
}

/// What another machine is doing with an app's cloud files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingKind {
    /// The game is running there.
    Playing,
    /// It is uploading, or will once it can: its files may be newer.
    Uploading,
    /// The game is suspended there.
    Suspended,
}

/// Tells Steam the game is about to start here, and returns what other
/// machines are still doing with its files. Call it before [`sync`]; if the
/// list isn't empty, the player should hear about it before the game starts.
///
/// Steam refuses this from rusty-vapor with EResult 108 (`InvalidSignature`),
/// whether `client_id` is our own, the logon's `client_instance_id`, or sent
/// after a logon with a `machine_id`: it seems kept for Valve's client.
/// Checked live on 2026-12-08; nothing calls it.
///
/// # Errors
/// From Steam.
pub async fn launch_intent(ctx: &Ctx<'_>) -> Result<Vec<PendingOperation>, Error> {
    let reply: CCloudAppLaunchIntentResponse = ctx
        .conn
        .call_service(
            "Cloud.SignalAppLaunchIntent#1",
            &CCloudAppLaunchIntentRequest {
                appid: Some(ctx.appid),
                client_id: Some(ctx.client_id),
                machine_name: Some(ctx.machine_name.to_owned()),
                ignore_pending_operations: Some(false),
                os_type: Some(steam_auth::OS_TYPE),
                ..Default::default()
            },
        )
        .await?;
    Ok(reply
        .pending_remote_operations
        .iter()
        .filter_map(|op| {
            let kind = match op.operation() {
                ECloudPendingRemoteOperation::KECloudPendingRemoteOperationNone => return None,
                ECloudPendingRemoteOperation::KECloudPendingRemoteOperationAppSessionActive => PendingKind::Playing,
                ECloudPendingRemoteOperation::KECloudPendingRemoteOperationUploadInProgress
                | ECloudPendingRemoteOperation::KECloudPendingRemoteOperationUploadPending => PendingKind::Uploading,
                ECloudPendingRemoteOperation::KECloudPendingRemoteOperationAppSessionSuspended => {
                    PendingKind::Suspended
                }
            };
            Some(PendingOperation {
                kind,
                machine_name: op.machine_name().to_owned(),
                updated: op.time_last_updated(),
            })
        })
        .collect())
}

/// Tells Steam the game has ended here and its files were synced: whether
/// any needed uploading, and whether that went through.
///
/// # Errors
/// When the connection is gone.
pub fn exit_sync_done(ctx: &Ctx<'_>, uploads_required: bool, uploads_completed: bool) -> Result<(), Error> {
    ctx.conn.notify_service(
        "Cloud.SignalAppExitSyncDone#1",
        &CCloudAppExitSyncDoneNotification {
            appid: Some(ctx.appid),
            client_id: Some(ctx.client_id),
            uploads_completed: Some(uploads_completed),
            uploads_required: Some(uploads_required),
        },
    )?;
    Ok(())
}

/// This install's id for the cloud, kept in `path`: Steam tells it apart
/// from the account's other machines by it. Made on first use.
///
/// # Errors
/// When a new id can't be written.
pub fn client_id(path: &Path) -> io::Result<u64> {
    if let Some(id) = fs::read_to_string(path)
        .ok()
        .and_then(|t| t.trim().parse().ok())
        .filter(|&id| id != 0)
    {
        return Ok(id);
    }
    let mut bytes = [0; 8];
    getrandom::fill(&mut bytes).expect("the OS has random numbers");
    let id = u64::from_le_bytes(bytes).max(1);
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, id.to_string())?;
    fs::rename(&tmp, path)?;
    Ok(id)
}

#[cfg(test)]
mod tests {
    use steam_proto::CCloudAppFileInfo;
    use steam_proto::client_cloud_file_upload_block_details::HttpHeaders;

    use super::*;

    fn file(name: &str, content: &str) -> File {
        File {
            name: name.into(),
            sha: sha1(content.as_bytes()),
            size: content.len() as u64,
            time: 100,
            platforms: PLATFORM_ALL,
        }
    }

    fn by_key(files: &[File]) -> BTreeMap<String, File> {
        files.iter().map(|f| (key(&f.name).unwrap(), f.clone())).collect()
    }

    fn record(files: &[File]) -> SyncState {
        SyncState {
            change_number: 5,
            scope: String::new(),
            started: 200,
            files: by_key(files),
        }
    }

    fn full(files: &[(File, Listed)]) -> Changelist {
        Changelist {
            change_number: 9,
            delta: false,
            files: files.to_vec(),
        }
    }

    fn transfer(local: &str, cloud: &str, file: &File) -> Transfer {
        Transfer {
            local_name: local.into(),
            cloud_name: cloud.into(),
            file: file.clone(),
        }
    }

    #[test]
    fn keys_ignore_case_and_separators() {
        assert_eq!(key("Saves\\Slot1.SAV").as_deref(), Some("saves/slot1.sav"));
        assert_eq!(key("/saves//slot1.sav").as_deref(), Some("saves/slot1.sav"));
        assert_eq!(key("../escape"), None);
        assert_eq!(key("a/../b"), None);
        assert_eq!(key(""), None);
        assert_eq!(key("/"), None);
    }

    #[test]
    fn record_round_trip() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("440").join(STATE_FILE);
        assert_eq!(SyncState::load_from(&path), SyncState::default());
        let linux_only = File {
            platforms: Platform::Linux.bit(),
            ..file("dir\\b.sav", "b")
        };
        let mut state = record(&[file("a \"quoted\" name.sav", "a"), linux_only]);
        state.scope = "scope from the last sync".to_owned();
        state.save_to(&path).unwrap();
        assert!(!path.with_extension("tmp").exists());
        assert_eq!(SyncState::load_from(&path), state);
    }

    #[test]
    fn bad_record_entries_are_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(STATE_FILE);
        let good = "0".repeat(40);
        fs::write(
            &path,
            format!(
                "\"CloudSync\"\n{{\n\"change_number\" \"7\"\n\"files\"\n{{\n\
                 \"0\" {{ \"name\" \"ok\" \"sha\" \"{good}\" \"size\" \"1\" \"time\" \"2\" }}\n\
                 \"1\" {{ \"name\" \"short sha\" \"sha\" \"00\" \"size\" \"1\" \"time\" \"2\" }}\n\
                 \"2\" {{ \"name\" \"../out\" \"sha\" \"{good}\" \"size\" \"1\" \"time\" \"2\" }}\n\
                 \"3\" {{ \"name\" \"no size\" \"sha\" \"{good}\" \"time\" \"2\" }}\n\
                 }}\n}}\n"
            ),
        )
        .unwrap();
        let state = SyncState::load_from(&path);
        assert_eq!(state.change_number, 7);
        assert_eq!(state.files.keys().collect::<Vec<_>>(), ["ok"]);
        fs::write(&path, "garbage {").unwrap();
        assert_eq!(SyncState::load_from(&path), SyncState::default());
    }

    #[test]
    fn changelist_from_steam() {
        let info = |name: &str, prefix: Option<u32>, platforms: Option<u32>, state: ECloudStoragePersistState| {
            let mut f = CCloudAppFileInfo {
                file_name: Some(name.into()),
                sha_file: Some(sha1(name.as_bytes()).to_vec()),
                time_stamp: Some(1_700_000_000),
                raw_file_size: Some(12),
                platforms_to_sync: platforms,
                path_prefix_index: prefix,
                ..Default::default()
            };
            f.set_persist_state(state);
            f
        };
        use ECloudStoragePersistState::*;
        let reply = CCloudGetAppFileChangelistResponse {
            current_change_number: Some(42),
            is_only_delta: Some(true),
            path_prefixes: vec!["saves/".into(), "%WinMyDocuments%My Game/".into()],
            files: vec![
                info("plain.sav", None, None, KECloudStoragePersistStatePersisted),
                info(
                    "slot.sav",
                    Some(0),
                    Some(PLATFORM_ALL),
                    KECloudStoragePersistStatePersisted,
                ),
                info("auto.sav", Some(1), None, KECloudStoragePersistStatePersisted),
                info("windows.sav", None, Some(1), KECloudStoragePersistStatePersisted),
                info("unset.sav", None, Some(0), KECloudStoragePersistStatePersisted),
                info("gone.sav", None, None, KECloudStoragePersistStateDeleted),
                info("forgot.sav", None, None, KECloudStoragePersistStateForgotten),
                info("../evil", None, None, KECloudStoragePersistStatePersisted),
            ],
            ..Default::default()
        };
        let list = Changelist::from_response(&reply, Platform::Linux, true, &[]);
        assert_eq!((list.change_number, list.delta), (42, true));
        let seen: Vec<_> = list.files.iter().map(|(f, l)| (f.name.as_str(), *l)).collect();
        assert_eq!(
            seen,
            [
                ("plain.sav", Listed::Present),
                ("saves/slot.sav", Listed::Present),
                ("%WinMyDocuments%My Game/auto.sav", Listed::Ignored),
                ("windows.sav", Listed::Ignored),
                ("unset.sav", Listed::Present),
                ("gone.sav", Listed::Deleted),
                ("forgot.sav", Listed::Ignored),
                ("../evil", Listed::Ignored),
            ]
        );
        let platforms: Vec<_> = list.files.iter().map(|(f, _)| f.platforms).collect();
        assert_eq!(
            platforms[..5],
            [PLATFORM_ALL, PLATFORM_ALL, PLATFORM_ALL, 1, PLATFORM_ALL]
        );
        assert_eq!(list.files[0].0.sha, sha1(b"plain.sav"));
        assert_eq!((list.files[0].0.size, list.files[0].0.time), (12, 1_700_000_000));
        let windows = Changelist::from_response(&reply, Platform::Windows, true, &[]);
        assert_eq!(windows.files[3].1, Listed::Present);

        // A rule that covers the Auto-Cloud file takes it in; a game that
        // doesn't save through the API leaves the other files alone.
        let tmp = tempfile::tempdir().unwrap();
        let auto = Changelist::from_response(&reply, Platform::Windows, false, &my_game(tmp.path()));
        let listed: Vec<_> = auto.files.iter().map(|(_, l)| *l).collect();
        assert_eq!(listed[2], Listed::Present);
        assert!(listed.iter().enumerate().all(|(i, l)| i == 2 || *l == Listed::Ignored));
    }

    /// Auto-Cloud folders for `%WinMyDocuments%My Game/`, with the Wine
    /// prefix in `pfx`.
    fn my_game(pfx: &Path) -> Vec<Folder> {
        let (_, info) = vdf::parse_text(
            r#""appinfo" { "ufs" { "savefiles" { "0" { "root" "WinMyDocuments" "path" "My Game" "pattern" "*" "recursive" "1" } } } }"#,
        )
        .unwrap();
        auto_cloud::parse(&info).folders(&auto_cloud::Places {
            platform: Platform::Windows,
            install_dir: pfx.join("game"),
            home: None,
            xdg_data: None,
            xdg_config: None,
            windows: Some(auto_cloud::WindowsUser::in_prefix(pfx)),
            steamid: 0,
        })
    }

    #[test]
    fn missing_auto_cloud_files_come_back_before_play() {
        let auto = file("%WinMyDocuments%My Game/auto.sav", "kept");
        let api = file("api.sav", "kept");
        let base = record(&[auto.clone(), api.clone()]);
        let cloud = full(&[(auto.clone(), Listed::Present), (api.clone(), Listed::Present)]);
        let mut p = plan(&base, &BTreeMap::new(), &cloud);
        assert_eq!(p.delete_cloud.len(), 2);
        p.restore_auto_cloud(&base);
        assert_eq!(p.delete_cloud, ["api.sav"]);
        assert_eq!(p.download, [transfer(&auto.name, &auto.name, &auto)]);

        // Changed in the cloud meanwhile: no conflict, the cloud's copy comes down.
        let newer = file("%WinMyDocuments%My Game/auto.sav", "newer");
        let mut p = plan(&base, &BTreeMap::new(), &full(&[(newer.clone(), Listed::Present)]));
        assert_eq!(p.conflicts.len(), 1);
        p.restore_auto_cloud(&base);
        assert!(p.conflicts.is_empty());
        assert_eq!(p.download, [transfer(&newer.name, &newer.name, &newer)]);
    }

    #[test]
    fn files_outside_the_sync_are_not_planned() {
        let tmp = tempfile::tempdir().unwrap();
        let folders = my_game(&tmp.path().join("pfx"));
        let auto = file("%WinMyDocuments%My Game/auto.sav", "kept");
        let api = file("api.sav", "kept");
        let elsewhere = file("%WinAppDataRoaming%Other/x.sav", "kept");
        let base = record(&[auto.clone(), api.clone(), elsewhere.clone()]);
        let nothing_new = Changelist {
            change_number: 9,
            delta: true,
            files: vec![],
        };
        // Synced through the shim before; now only Auto-Cloud files, and
        // `auto.sav` is unchanged here.
        let local = by_key(std::slice::from_ref(&auto));
        let mut changes = nothing_new.clone();
        changes.ignore_outside(&base, Platform::Windows, false, &folders);
        let p = plan(&base, &local, &changes);
        assert!(p.is_empty(), "{p:?}");
        assert!(p.forget.is_empty());

        // With the API files back in the sync, their entry is planned again.
        let mut changes = nothing_new.clone();
        changes.ignore_outside(&base, Platform::Windows, true, &folders);
        let p = plan(&base, &local, &changes);
        assert_eq!(p.delete_cloud, ["api.sav"]);

        // A delta also omits unchanged files from other platforms.
        let windows_only = File {
            platforms: Platform::Windows.bit(),
            ..file("windows.sav", "kept")
        };
        let base = record(std::slice::from_ref(&windows_only));
        let local = by_key(std::slice::from_ref(&windows_only));
        let mut changes = nothing_new;
        changes.ignore_outside(&base, Platform::Linux, true, &[]);
        assert!(plan(&base, &local, &changes).is_empty());
        assert_eq!(base.files.len(), 1, "the out-of-scope record remains available");

        let linux_copy = File {
            platforms: Platform::Linux.bit(),
            ..file("windows.sav", "new")
        };
        let mut changes = Changelist {
            files: vec![(linux_copy.clone(), Listed::Present)],
            ..changes
        };
        changes.ignore_outside(&base, Platform::Linux, true, &[]);
        assert_eq!(plan(&base, &local, &changes).download.len(), 1);
    }

    #[test]
    fn scope_changes_when_the_files_a_sync_can_reach_change() {
        let tmp = tempfile::tempdir().unwrap();
        let folders = my_game(&tmp.path().join("pfx"));
        let original = scope(Platform::Windows, false, &folders);
        assert_eq!(original, scope(Platform::Windows, false, &folders));
        assert_ne!(original, scope(Platform::Windows, true, &folders));
        assert_ne!(original, scope(Platform::Linux, false, &folders));
        let mut changed = folders.clone();
        changed[0].pattern = "*.sav".into();
        assert_ne!(original, scope(Platform::Windows, false, &changed));
        changed[0].pattern = folders[0].pattern.clone();
        changed[0].dir = tmp.path().join("other");
        assert_ne!(original, scope(Platform::Windows, false, &changed));
    }

    #[test]
    fn auto_cloud_files_on_disk() {
        let tmp = tempfile::tempdir().unwrap();
        let folders = my_game(&tmp.path().join("pfx"));
        let disk = Disk {
            app_dir: tmp.path().join("app"),
            remote: tmp.path().join("app/remote"),
            folders: &folders,
        };
        let docs = tmp.path().join("pfx/drive_c/users/steamuser/Documents/My Game");
        // The prefix doesn't exist yet: the folders are made.
        let name = "%WinMyDocuments%My Game/Slot 1/save.sav";
        let written = disk.spot(name).unwrap().write(name, b"data", 1_234).unwrap();
        assert_eq!((written.size, written.time), (4, 1_234));
        assert_eq!(fs::read(docs.join("Slot 1/save.sav")).unwrap(), b"data");
        assert!(!tmp.path().join("app/remote-partial").exists());
        assert_eq!(
            fs::read_dir(docs.join("Slot 1")).unwrap().count(),
            1,
            "no temporary file left"
        );

        let found = scan_auto_cloud(&folders, &SyncState::default()).unwrap();
        assert_eq!(found["%winmydocuments%my game/slot 1/save.sav"].sha, sha1(b"data"));

        disk.spot(name).unwrap().delete().unwrap();
        assert!(!docs.join("Slot 1/save.sav").exists());
        assert!(docs.join("Slot 1").is_dir(), "the game's folders stay");
        disk.spot(name).unwrap().delete().unwrap();

        // Names no folder covers have no place; API names go to remote/.
        assert!(disk.spot("%WinAppDataLocal%Other/x").is_err());
        assert!(matches!(disk.spot("api.sav").unwrap(), Spot::Remote { .. }));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(tmp.path(), docs.join("link")).unwrap();
            let name = "%WinMyDocuments%My Game/link/x";
            assert!(disk.spot(name).unwrap().write(name, b"x", 0).is_err());
            assert!(!tmp.path().join("x").exists());
        }
    }

    #[test]
    fn one_sided_changes_are_copied() {
        let (old, new) = (file("save.sav", "old"), file("save.sav", "new"));
        let base = record(std::slice::from_ref(&old));

        let p = plan(
            &base,
            &by_key(std::slice::from_ref(&old)),
            &full(&[(old.clone(), Listed::Present)]),
        );
        assert!(p.is_empty());
        assert_eq!(p.same, std::slice::from_ref(&old));

        let p = plan(
            &base,
            &by_key(std::slice::from_ref(&new)),
            &full(&[(old.clone(), Listed::Present)]),
        );
        assert_eq!(p.upload, [transfer("save.sav", "save.sav", &new)]);

        let p = plan(
            &base,
            &by_key(std::slice::from_ref(&old)),
            &full(&[(new.clone(), Listed::Present)]),
        );
        assert_eq!(p.download, [transfer("save.sav", "save.sav", &new)]);

        let p = plan(&base, &BTreeMap::new(), &full(&[(old.clone(), Listed::Present)]));
        assert_eq!(p.delete_cloud, ["save.sav"]);

        let p = plan(
            &base,
            &by_key(std::slice::from_ref(&old)),
            &full(&[(old.clone(), Listed::Deleted)]),
        );
        assert_eq!(p.delete_local, ["save.sav"]);
        let p = plan(&base, &by_key(std::slice::from_ref(&old)), &full(&[]));
        assert_eq!(p.delete_local, ["save.sav"], "a full list without the file");

        let fresh = SyncState::default();
        let p = plan(&fresh, &by_key(std::slice::from_ref(&new)), &full(&[]));
        assert_eq!(p.upload, [transfer("save.sav", "save.sav", &new)]);
        let p = plan(&fresh, &BTreeMap::new(), &full(&[(new.clone(), Listed::Present)]));
        assert_eq!(p.download, [transfer("save.sav", "save.sav", &new)]);
    }

    #[test]
    fn two_sided_changes_are_conflicts() {
        let (old, mine, theirs) = (file("s", "old"), file("s", "mine"), file("s", "theirs"));
        let base = record(std::slice::from_ref(&old));
        let both = Conflict {
            local: Some(mine.clone()),
            cloud: Some(theirs.clone()),
        };

        let p = plan(
            &base,
            &by_key(std::slice::from_ref(&mine)),
            &full(&[(theirs.clone(), Listed::Present)]),
        );
        assert_eq!(p.conflicts, std::slice::from_ref(&both));
        assert!(p.upload.is_empty() && p.download.is_empty());

        let p = plan(&base, &BTreeMap::new(), &full(&[(theirs.clone(), Listed::Present)]));
        assert_eq!(
            p.conflicts,
            [Conflict {
                local: None,
                cloud: Some(theirs.clone())
            }]
        );

        // Never synced, different on each side: no way to tell which is newer.
        let p = plan(
            &SyncState::default(),
            &by_key(std::slice::from_ref(&mine)),
            &full(&[(theirs.clone(), Listed::Present)]),
        );
        assert_eq!(p.conflicts, std::slice::from_ref(&both));

        let mut local = p.clone();
        local.resolve(Side::Local);
        assert_eq!(local.upload, [transfer("s", "s", &mine)]);
        assert!(local.conflicts.is_empty());
        let mut cloud = p;
        cloud.resolve(Side::Cloud);
        assert_eq!(cloud.download, [transfer("s", "s", &theirs)]);

        let mut gone = Plan {
            conflicts: vec![Conflict {
                local: None,
                cloud: Some(theirs.clone()),
            }],
            ..Default::default()
        };
        let mut keep_cloud = gone.clone();
        keep_cloud.resolve(Side::Cloud);
        assert_eq!(keep_cloud.download, [transfer("s", "s", &theirs)]);
        gone.resolve(Side::Local);
        assert_eq!(gone.delete_cloud, ["s"]);
    }

    #[test]
    fn unlisted_and_ignored_files_keep_their_record() {
        let old = file("save.sav", "old");
        let base = record(std::slice::from_ref(&old));
        let delta = Changelist {
            change_number: 9,
            delta: true,
            files: vec![],
        };
        assert!(plan(&base, &by_key(std::slice::from_ref(&old)), &delta).is_empty());

        let ignored = full(&[(file("save.sav", "other platform"), Listed::Ignored)]);
        assert!(plan(&base, &by_key(std::slice::from_ref(&old)), &ignored).is_empty());
        // Uploading would replace the other platform's file for everyone.
        let changed = file("save.sav", "new");
        let p = plan(&base, &by_key(std::slice::from_ref(&changed)), &ignored);
        assert_eq!(p, Plan::default());
        let p = plan(&SyncState::default(), &by_key(std::slice::from_ref(&changed)), &ignored);
        assert_eq!(p, Plan::default(), "no record either");

        // A listed file of the same key still syncs.
        let both = full(&[
            (file("Save.sav", "other platform"), Listed::Ignored),
            (old.clone(), Listed::Present),
        ]);
        assert_eq!(
            plan(&base, &by_key(std::slice::from_ref(&changed)), &both).upload,
            [transfer("save.sav", "save.sav", &changed)]
        );
    }

    #[test]
    fn files_gone_from_both_sides_leave_the_record() {
        let old = file("save.sav", "old");
        let base = record(std::slice::from_ref(&old));
        let p = plan(&base, &BTreeMap::new(), &full(&[(old.clone(), Listed::Deleted)]));
        assert!(p.is_empty());
        assert_eq!(p.forget, ["save.sav"]);
        assert_eq!(plan(&base, &BTreeMap::new(), &full(&[])).forget, ["save.sav"]);
        assert!(
            plan(&SyncState::default(), &BTreeMap::new(), &full(&[]))
                .forget
                .is_empty()
        );
    }

    #[test]
    fn each_side_keeps_its_spelling() {
        let old = file("Save.SAV", "old");
        let local = file("save.sav", "old");
        let new = file("Save.SAV", "new");
        let p = plan(
            &record(std::slice::from_ref(&old)),
            &by_key(&[local]),
            &full(&[(new.clone(), Listed::Present)]),
        );
        assert_eq!(p.download, [transfer("save.sav", "Save.SAV", &new)]);
    }

    #[test]
    fn uploads_keep_the_clouds_platforms() {
        let both = Platform::Linux.bit() | Platform::Windows.bit();
        let old = File {
            platforms: both,
            ..file("save.sav", "old")
        };
        let new = file("save.sav", "new");
        let wanted = File {
            platforms: both,
            ..new.clone()
        };
        let base = record(std::slice::from_ref(&old));
        let local = by_key(std::slice::from_ref(&new));

        let listed = plan(&base, &local, &full(&[(old.clone(), Listed::Present)]));
        assert_eq!(listed.upload, [transfer("save.sav", "save.sav", &wanted)]);
        // A delta list leaves the file out: the record's bits are used.
        let delta = Changelist {
            change_number: 9,
            delta: true,
            files: vec![],
        };
        assert_eq!(
            plan(&base, &local, &delta).upload,
            [transfer("save.sav", "save.sav", &wanted)]
        );
        // A file new to the cloud goes to every platform.
        let p = plan(&SyncState::default(), &local, &full(&[]));
        assert_eq!(p.upload[0].file.platforms, PLATFORM_ALL);
    }

    fn set_mtime(path: &Path, secs: u64) {
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(secs))
            .unwrap();
    }

    #[test]
    fn scan_hashes_only_changed_files() {
        let tmp = tempfile::tempdir().unwrap();
        let remote = tmp.path().join("remote");
        assert!(scan(&remote, &SyncState::default()).unwrap().is_empty());
        fs::create_dir_all(remote.join("Dir")).unwrap();
        fs::write(remote.join("Dir/A.sav"), "aaa").unwrap();
        fs::write(remote.join("b.sav"), "bbb").unwrap();
        set_mtime(&remote.join("Dir/A.sav"), 1_000);
        set_mtime(&remote.join("b.sav"), 2_000);
        #[cfg(unix)]
        std::os::unix::fs::symlink(remote.join("b.sav"), remote.join("link.sav")).unwrap();

        let found = scan(&remote, &SyncState::default()).unwrap();
        assert_eq!(found.keys().collect::<Vec<_>>(), ["b.sav", "dir/a.sav"]);
        let a = &found["dir/a.sav"];
        assert_eq!(
            (a.name.as_str(), a.sha, a.size, a.time),
            ("Dir/A.sav", sha1(b"aaa"), 3, 1_000)
        );

        // A record entry with the same size and time is trusted, so the
        // planted SHA-1 comes back; a changed time means reading again.
        let mut known = SyncState {
            started: 3_000,
            ..Default::default()
        };
        let planted = File {
            sha: [7; 20],
            ..a.clone()
        };
        known.files.insert("dir/a.sav".into(), planted);
        known.files.insert(
            "b.sav".into(),
            File {
                sha: [7; 20],
                time: 1,
                ..found["b.sav"].clone()
            },
        );
        let again = scan(&remote, &known).unwrap();
        assert_eq!(again["dir/a.sav"].sha, [7; 20]);
        assert_eq!(again["b.sav"].sha, sha1(b"bbb"));

        // Modified in the second the last sync began: it could have been
        // rewritten after that sync read it, so it is read again.
        known.started = 1_000;
        assert_eq!(scan(&remote, &known).unwrap()["dir/a.sav"].sha, sha1(b"aaa"));
    }

    #[test]
    fn writes_are_whole_and_stay_inside() {
        let tmp = tempfile::tempdir().unwrap();
        let remote = tmp.path().join("remote");
        let written = write_file(tmp.path(), &remote, "Dir\\save.sav", b"data", 1_234).unwrap();
        assert_eq!(fs::read(remote.join("Dir/save.sav")).unwrap(), b"data");
        assert_eq!((written.sha, written.size, written.time), (sha1(b"data"), 4, 1_234));
        assert_eq!(fs::read_dir(tmp.path().join("remote-partial")).unwrap().count(), 0);

        assert!(write_file(tmp.path(), &remote, "../out", b"x", 0).is_err());
        delete_local(&remote, "Dir/save.sav").unwrap();
        assert!(!remote.join("Dir").exists(), "an emptied folder goes too");
        assert!(remote.exists());
        delete_local(&remote, "Dir/save.sav").unwrap();

        write_file(tmp.path(), &remote, "a/b/one", b"1", 0).unwrap();
        write_file(tmp.path(), &remote, "a/two", b"2", 0).unwrap();
        delete_local(&remote, "a/b/one").unwrap();
        assert!(!remote.join("a/b").exists());
        assert!(remote.join("a/two").exists(), "a folder with files stays");

        let err = write_file(tmp.path(), &remote, "a", b"x", 0).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert!(remote.join("a/two").exists());
        assert_eq!(fs::read_dir(tmp.path().join("remote-partial")).unwrap().count(), 0);

        #[cfg(unix)]
        {
            let outside = tmp.path().join("outside");
            fs::create_dir(&outside).unwrap();
            std::os::unix::fs::symlink(&outside, remote.join("link")).unwrap();
            assert!(write_file(tmp.path(), &remote, "link/x", b"x", 0).is_err());
            fs::write(outside.join("keep"), "x").unwrap();
            assert!(delete_local(&remote, "link/keep").is_err());
            assert!(outside.join("keep").exists());
        }
    }

    /// A zip archive holding `data` stored (method 0), as Steam's zips are laid out.
    fn stored_zip(data: &[u8]) -> Vec<u8> {
        let name = b"file";
        let mut z = Vec::new();
        z.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        z.extend_from_slice(&[0; 22]);
        z.extend_from_slice(&(name.len() as u16).to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        z.extend_from_slice(name);
        z.extend_from_slice(data);
        let central = z.len() as u32;
        z.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        z.extend_from_slice(&[0; 6]);
        z.extend_from_slice(&0u16.to_le_bytes()); // method
        z.extend_from_slice(&[0; 8]);
        z.extend_from_slice(&(data.len() as u32).to_le_bytes());
        z.extend_from_slice(&(data.len() as u32).to_le_bytes());
        z.extend_from_slice(&(name.len() as u16).to_le_bytes());
        z.extend_from_slice(&[0; 12]);
        z.extend_from_slice(&0u32.to_le_bytes()); // local header offset
        z.extend_from_slice(name);
        z.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        z.extend_from_slice(&[0; 4]);
        z.extend_from_slice(&1u16.to_le_bytes());
        z.extend_from_slice(&1u16.to_le_bytes());
        z.extend_from_slice(&0u32.to_le_bytes());
        z.extend_from_slice(&central.to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        z
    }

    #[test]
    fn downloads_are_unzipped_when_sizes_differ() {
        assert_eq!(unpack(b"plain", 5, 5).unwrap(), b"plain");
        let zipped = stored_zip(b"inside");
        assert_eq!(unpack(&zipped, zipped.len() as u32, 6).unwrap(), b"inside");
        assert!(matches!(unpack(b"plain", 5, 6), Err(Error::BadData(_))));
        assert!(matches!(unpack(b"not a zip", 9, 3), Err(Error::BadData(_))));
    }

    #[test]
    fn upload_parts() {
        let block = |offset: u64, length: u32, explicit: Option<&[u8]>| ClientCloudFileUploadBlockDetails {
            block_offset: Some(offset),
            block_length: Some(length),
            explicit_body_data: explicit.map(<[u8]>::to_vec),
            request_headers: vec![HttpHeaders::default()],
            ..Default::default()
        };
        let data = b"0123456789";
        assert_eq!(block_body(data, &block(2, 3, None)).unwrap(), b"234");
        assert_eq!(block_body(data, &block(0, 10, None)).unwrap(), data);
        assert_eq!(block_body(data, &block(0, 0, Some(b"xml"))).unwrap(), b"xml");
        assert!(block_body(data, &block(8, 3, None)).is_err());
        assert!(block_body(data, &block(u64::MAX, 3, None)).is_err());
    }

    #[test]
    fn storage_urls() {
        assert_eq!(url("host", "/p?x=1", true).as_deref(), Some("https://host/p?x=1"));
        assert_eq!(url("host:8080", "p", false).as_deref(), Some("http://host:8080/p"));
        assert_eq!(url("", "/p", true), None);
        assert_eq!(url("user@host", "/p", true), None);
        assert_eq!(url("host/path", "/p", true), None);
    }

    #[test]
    fn client_id_is_kept() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("nested").join("cloud-client-id");
        let id = client_id(&path).unwrap();
        assert_ne!(id, 0);
        assert_eq!(client_id(&path).unwrap(), id);
        fs::write(&path, "0").unwrap();
        assert_ne!(client_id(&path).unwrap(), 0);
    }
}
