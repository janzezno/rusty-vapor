//! Installing and updating one depot into a folder.
//!
//! [`plan`] compares the new manifest with the installed one (if any) and
//! lists what to do. It is pure, so the rules are easy to test. [`run`] does it:
//! up to [`CONCURRENCY`] chunks are fetched and decoded at once, each file is
//! assembled in `<name>.rvpart` and renamed into place when complete, so a
//! file at its final path is never half-written.
//!
//! Interrupting [`run`] is safe. The caller records the files it reported as
//! finished and passes them as `done` to the next [`plan`], which then picks
//! up where it stopped. Within a file left half-done, chunks already in its
//! `.rvpart` are kept when their checksum matches.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};

use futures_util::StreamExt;
use tokio::task::JoinHandle;

use crate::cdn::CdnClient;
use crate::chunk::{self, adler32};
use crate::crypto::DepotKey;
use crate::manifest::{Chunk, Manifest};
use crate::{Error, Result};

/// Chunks fetched at once. Each is about 1 MB, so this also bounds memory.
pub const CONCURRENCY: usize = 8;

const PART_SUFFIX: &str = ".rvpart";

/// What installing one depot version involves.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Plan {
    /// Directories to create, relative to the install folder.
    pub dirs: Vec<PathBuf>,
    /// Files to write.
    pub files: Vec<FilePlan>,
    /// Symlinks to create: path and target, both relative.
    pub symlinks: Vec<(PathBuf, String)>,
    /// Files of the old version that the new one no longer has.
    pub delete: Vec<PathBuf>,
    /// Remove an entry of the wrong kind in the way, instead of failing: a
    /// file or link where a directory goes, or an empty directory where a
    /// file or link goes. Set for a repair, where such damage is expected.
    pub replace: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct FilePlan {
    /// Index of the file in the new manifest.
    pub index: usize,
    pub path: PathBuf,
    pub size: u64,
    pub parts: Vec<Part>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Download(Chunk),
    /// Reuse the data at `from` in the installed version of the same file.
    Copy {
        from: u64,
        chunk: Chunk,
    },
}

impl Part {
    pub fn chunk(&self) -> &Chunk {
        match self {
            Part::Download(c) | Part::Copy { chunk: c, .. } => c,
        }
    }
}

impl Plan {
    /// Bytes written by the whole plan (downloaded or copied).
    pub fn total_bytes(&self) -> u64 {
        self.parts().map(|p| p.chunk().size as u64).sum()
    }

    /// Bytes that have to come from the CDN (uncompressed).
    pub fn download_bytes(&self) -> u64 {
        self.parts()
            .filter(|p| matches!(p, Part::Download(_)))
            .map(|p| p.chunk().size as u64)
            .sum()
    }

    fn parts(&self) -> impl Iterator<Item = &Part> {
        self.files.iter().flat_map(|f| &f.parts)
    }
}

/// Works out how to go from `old` (installed, if any) to `new`.
///
/// `done` holds indices of files in `new` already written by an earlier,
/// interrupted run. Fails if the manifest names a path outside the folder.
pub fn plan(old: Option<&Manifest>, new: &Manifest, done: &HashSet<usize>) -> Result<Plan> {
    let old_files: HashMap<PathBuf, &crate::FileEntry> = match old {
        Some(old) => old
            .files
            .iter()
            .filter(|f| !f.is_dir())
            .map(|f| Ok((safe_path(&f.name)?, f)))
            .collect::<Result<_>>()?,
        None => HashMap::new(),
    };

    let mut plan = Plan::default();
    let mut kept = HashSet::new();
    for (index, file) in new.files.iter().enumerate() {
        let path = safe_path(&file.name)?;
        if file.is_dir() {
            plan.dirs.push(path);
            continue;
        }
        kept.insert(path.clone());
        if let Some(target) = &file.link_target
            && file.is_symlink()
        {
            check_link(&path, target)?;
            plan.symlinks.push((path, target.clone()));
            continue;
        }
        let previous = old_files.get(&path);
        if done.contains(&index) || previous.is_some_and(|p| p.sha == file.sha && p.size == file.size) {
            continue;
        }
        let reusable: HashMap<[u8; 20], u64> = previous
            .map(|p| p.chunks.iter().map(|c| (c.id, c.offset)).collect())
            .unwrap_or_default();
        let parts = file
            .chunks
            .iter()
            .map(|&chunk| match reusable.get(&chunk.id) {
                Some(&from) => Part::Copy { from, chunk },
                None => Part::Download(chunk),
            })
            .collect();
        plan.files.push(FilePlan {
            index,
            path,
            size: file.size,
            parts,
        });
    }
    plan.delete = old_files.into_keys().filter(|p| !kept.contains(p)).collect();
    plan.delete.sort();
    Ok(plan)
}

/// Turns a manifest file name into a relative path that stays inside the
/// install folder. Steam uses `\` on every platform.
pub fn safe_path(name: &str) -> Result<PathBuf> {
    let unsafe_path = || Error::UnsafePath(name.to_owned());
    let normalized = name.replace('\\', "/");
    if normalized.starts_with('/') || normalized.contains(':') {
        return Err(unsafe_path());
    }
    let mut path = PathBuf::new();
    for part in normalized.split('/') {
        match part {
            "" | "." => {}
            ".." => return Err(unsafe_path()),
            part => path.push(part),
        }
    }
    if path.as_os_str().is_empty() {
        return Err(unsafe_path());
    }
    Ok(path)
}

/// A symlink at `link` pointing to `target` must not lead out of the folder.
pub(crate) fn check_link(link: &Path, target: &str) -> Result<()> {
    let unsafe_link = || Error::UnsafePath(format!("{} -> {target}", link.display()));
    let target = target.replace('\\', "/");
    if target.starts_with('/') || target.contains(':') {
        return Err(unsafe_link());
    }
    let mut depth: Vec<Component> = link.parent().map(|p| p.components().collect()).unwrap_or_default();
    for part in target.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                depth.pop().ok_or_else(unsafe_link)?;
            }
            _ => depth.push(Component::CurDir), // any normal name, depth is what counts
        }
    }
    Ok(())
}

/// Carries out `plan` for one depot into `root`.
///
/// `progress` grows by each chunk's size as it is written. `file_done` is
/// called with the manifest index of every file once it is in place. `cdn`
/// may be `None` for a plan with nothing to download
/// ([`Plan::download_bytes`] is 0).
///
/// # Errors
///
/// [`Error::UnsafePath`] for a link leading out of `root`, I/O errors, a
/// path through a linked directory, download errors, and
/// [`Error::NoServers`] if a chunk has to be downloaded without `cdn`.
pub async fn run(
    cdn: Option<Arc<CdnClient>>,
    depot_id: u32,
    key: DepotKey,
    root: &Path,
    plan: Plan,
    progress: &AtomicU64,
    mut file_done: impl FnMut(usize),
) -> Result<()> {
    for (link, target) in &plan.symlinks {
        check_link(link, target)?;
    }
    let root = root.to_path_buf();
    let root = blocking(move || {
        std::fs::create_dir_all(&root)?;
        root.canonicalize()
    })
    .await?;
    let replace = plan.replace;
    {
        let (root, dirs) = (root.clone(), plan.dirs.clone());
        blocking(move || {
            dirs.iter().try_for_each(|d| {
                if replace {
                    clear_wrong_kind(&root, d, true)?;
                }
                safe_dir(&root, d)
            })
        })
        .await?;
    }

    let files: Arc<Vec<FilePlan>> = Arc::new(plan.files);
    // Files a stopped run left half-done: their chunks may already be there.
    let resumable: Arc<Vec<bool>> = {
        let (root, files) = (root.clone(), files.clone());
        Arc::new(blocking(move || Ok(files.iter().map(|f| part_path(&root.join(&f.path)).exists()).collect())).await?)
    };
    let mut remaining: Vec<usize> = files.iter().map(|f| f.parts.len()).collect();
    let mut started = vec![false; files.len()];

    // Files without chunks are written right away. Usually they are empty,
    // but a manifest can give one a size and no data: it is zeros up to that
    // size (DepotDownloader sets the length the same way), which is also the
    // length `verify::check` expects.
    for (i, file) in files.iter().enumerate().filter(|(_, f)| f.parts.is_empty()) {
        let (root, path, size) = (root.clone(), file.path.clone(), file.size);
        blocking(move || {
            let target = safe_file(&root, &path, true, true)?;
            let part = part_path(&target);
            open_part(&part, size)?;
            if replace {
                clear_wrong_kind(&root, &path, false)?;
            }
            finish_file(&target, &part)
        })
        .await?;
        file_done(files[i].index);
    }

    // Owned (file, part) pairs: a stream borrowing `files` through nested
    // closures would make this future fail the `Send` check.
    let parts: Vec<(usize, Part)> = files
        .iter()
        .enumerate()
        .flat_map(|(i, f)| f.parts.iter().map(move |&part| (i, part)))
        .collect();
    let jobs = {
        let (cdn, root, files) = (cdn.clone(), root.clone(), files.clone());
        parts.into_iter().map(move |(i, part)| {
            let (cdn, root, files) = (cdn.clone(), root.clone(), files.clone());
            let resume = resumable[i];
            AbortOnDrop(tokio::spawn(async move {
                let (data, downloaded) =
                    fetch_part(cdn.as_deref(), depot_id, &key, &root, &files[i].path, resume, part).await?;
                Ok::<_, Error>((i, part.chunk().offset, data, downloaded))
            }))
        })
    };
    let mut results = futures_util::stream::iter(jobs).buffer_unordered(CONCURRENCY);
    let (mut downloaded_bytes, mut reused_bytes) = (0u64, 0u64);

    while let Some(result) = results.next().await {
        let (i, offset, data, downloaded) = result.map_err(|e| Error::Io(io::Error::other(e)))??;
        if downloaded {
            downloaded_bytes += data.len() as u64;
        } else {
            reused_bytes += data.len() as u64;
        }
        let file = &files[i];
        let target = root.join(&file.path);
        let len = data.len() as u64;
        let first = !std::mem::replace(&mut started[i], true);
        let size = file.size;
        let (write_root, file_path) = (root.clone(), file.path.clone());
        blocking(move || {
            let target = safe_file(&write_root, &file_path, true, true)?;
            let part = part_path(&target);
            let mut f = if first {
                open_part(&part, size)?
            } else {
                open_existing(&part, true)?
            };
            f.seek(SeekFrom::Start(offset))?;
            f.write_all(&data)
        })
        .await?;
        progress.fetch_add(len, Ordering::Relaxed);

        remaining[i] -= 1;
        if remaining[i] == 0 {
            let part = part_path(&target);
            let (root, path) = (root.clone(), file.path.clone());
            blocking(move || {
                let target = safe_file(&root, &path, false, true)?;
                if replace {
                    clear_wrong_kind(&root, &path, false)?;
                }
                finish_file(&target, &part)
            })
            .await?;
            file_done(file.index);
        }
    }

    tracing::info!(depot_id, downloaded_bytes, reused_bytes, "depot files written");

    let (symlinks, delete) = (plan.symlinks, plan.delete);
    blocking(move || {
        for (link, target) in &symlinks {
            if replace {
                clear_wrong_kind(&root, link, false)?;
            }
            make_symlink(&safe_file(&root, link, true, true)?, target)?;
        }
        for path in &delete {
            match safe_file(&root, path, false, true).and_then(std::fs::remove_file) {
                Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
                _ => {}
            }
        }
        Ok(())
    })
    .await?;
    Ok(())
}

/// Gets the data of one part, and whether it came from the CDN. In order: what a stopped run already wrote to
/// the `.rvpart` (if `resume`), the old file (for a copy), the CDN. Local
/// data is used only if its checksum matches.
async fn fetch_part(
    cdn: Option<&CdnClient>,
    depot_id: u32,
    key: &DepotKey,
    root: &Path,
    path: &Path,
    resume: bool,
    part: Part,
) -> Result<(Vec<u8>, bool)> {
    let chunk = *part.chunk();
    let mut local = Vec::new();
    if resume {
        local.push((true, chunk.offset));
    }
    if let Part::Copy { from, .. } = part {
        local.push((false, from));
    }
    for (partial, offset) in local {
        let (root, path) = (root.to_path_buf(), path.to_path_buf());
        let read = blocking(move || {
            let target = safe_file(&root, &path, false, false)?;
            let mut f = open_existing(&if partial { part_path(&target) } else { target }, false)?;
            f.seek(SeekFrom::Start(offset))?;
            let mut buf = vec![0; chunk.size as usize];
            f.read_exact(&mut buf)?;
            Ok(buf)
        })
        .await;
        if let Ok(data) = read
            && adler32(&data) == chunk.crc
        {
            return Ok((data, false));
        }
    }
    let raw = cdn.ok_or(Error::NoServers)?.chunk(depot_id, &chunk).await?;
    let key = *key;
    let data = tokio::task::spawn_blocking(move || chunk::decode(&raw, &key, &chunk))
        .await
        .map_err(|e| Error::Io(io::Error::other(e)))??;
    Ok((data, true))
}

/// Removes what is at `relative` if it is the wrong kind: anything but a
/// directory when `want_dir`, an empty directory otherwise. Never follows a
/// link. A directory with something in it stays, and what comes next fails.
///
/// A link where a directory goes is refused, not removed, even a dangling
/// one: it is how a player moves part of a game to another drive, and that
/// drive may just not be mounted.
fn clear_wrong_kind(root: &Path, relative: &Path, want_dir: bool) -> io::Result<()> {
    let path = safe_file(root, relative, true, true)?;
    match std::fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_dir() == want_dir => Ok(()),
        Ok(meta) if want_dir && meta.file_type().is_symlink() => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "{} is a link to a folder, and rusty-vapor won't replace it",
                relative.display()
            ),
        )),
        Ok(meta) if meta.is_dir() => std::fs::remove_dir(&path),
        Ok(_) => std::fs::remove_file(&path),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

fn part_path(target: &Path) -> PathBuf {
    let mut name = target.as_os_str().to_owned();
    name.push(PART_SUFFIX);
    PathBuf::from(name)
}

/// Walks from the canonical install root without accepting a linked directory.
/// A game may have left links in the folder since the previous install.
fn safe_dir(root: &Path, relative: &Path) -> io::Result<()> {
    let mut at = root.to_path_buf();
    for component in relative.components() {
        let Component::Normal(name) = component else {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "unsafe install path"));
        };
        at.push(name);
        match std::fs::symlink_metadata(&at) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "linked or non-directory install path",
                ));
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                std::fs::create_dir(&at)?;
            }
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

/// `root.join(relative)`, after checking that no directory on the way is a
/// link. `allow_final_link` lets the file itself be one, for callers that
/// replace it or read it without following it.
pub(crate) fn safe_file(
    root: &Path,
    relative: &Path,
    create_parents: bool,
    allow_final_link: bool,
) -> io::Result<PathBuf> {
    if relative.as_os_str().is_empty() || !relative.components().all(|c| matches!(c, Component::Normal(_))) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "unsafe install path"));
    }
    let parent = relative.parent().unwrap_or_else(|| Path::new(""));
    if create_parents {
        safe_dir(root, parent)?;
    } else {
        let mut at = root.to_path_buf();
        for component in parent.components() {
            let Component::Normal(name) = component else {
                unreachable!()
            };
            at.push(name);
            let meta = std::fs::symlink_metadata(&at)?;
            if !meta.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "linked or non-directory install path",
                ));
            }
        }
    }
    let path = root.join(relative);
    if !allow_final_link {
        reject_symlink(&path)?;
    }
    Ok(path)
}

fn reject_symlink(path: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            Err(io::Error::new(io::ErrorKind::PermissionDenied, "linked install file"))
        }
        Ok(_) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

pub(crate) fn open_existing(path: &Path, write: bool) -> io::Result<std::fs::File> {
    reject_symlink(path)?;
    let mut options = std::fs::OpenOptions::new();
    options.read(!write).write(write);
    no_follow(&mut options);
    options.open(path)
}

#[cfg(unix)]
fn no_follow(options: &mut std::fs::OpenOptions) {
    use std::os::unix::fs::OpenOptionsExt;
    options.custom_flags(libc::O_NOFOLLOW);
}

#[cfg(not(unix))]
fn no_follow(_: &mut std::fs::OpenOptions) {}

fn open_part(part: &Path, size: u64) -> io::Result<std::fs::File> {
    reject_symlink(part)?;
    // Not truncated: a stopped run's data stays for `fetch_part` to reuse.
    // Every chunk's range is written again, so nothing stale survives.
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(false);
    no_follow(&mut options);
    let f = options.open(part)?;
    f.set_len(size)?;
    Ok(f)
}

/// Moves a finished download into place. On Unix every file gets mode 755,
/// whatever the manifest's executable flag says: the official client does
/// the same, and some manifests leave the flag off programs that a launch
/// script runs (Satisfactory Modeler's `bin/satisfactory_modeler`).
fn finish_file(target: &Path, part: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        open_existing(part, true)?.set_permissions(std::fs::Permissions::from_mode(0o755))?;
    }
    std::fs::rename(part, target)
}

fn make_symlink(link: &Path, target: &str) -> io::Result<()> {
    #[cfg(unix)]
    {
        match std::fs::remove_file(link) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
            _ => {}
        }
        std::os::unix::fs::symlink(target.replace('\\', "/"), link)
    }
    #[cfg(not(unix))]
    {
        // Needs extra privileges on Windows; Windows depots rarely have any.
        tracing::warn!(link = %link.display(), target, "skipping symlink");
        Ok(())
    }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> io::Result<T> + Send + 'static) -> io::Result<T> {
    tokio::task::spawn_blocking(f).await.map_err(io::Error::other)?
}

/// A spawned task that is cancelled when its handle is dropped, so that
/// dropping [`run`] stops its downloads too.
struct AbortOnDrop<T>(JoinHandle<T>);

impl<T> Future for AbortOnDrop<T> {
    type Output = std::result::Result<T, tokio::task::JoinError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        Pin::new(&mut self.0).poll(cx)
    }
}

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::FileEntry;
    use crate::manifest::flags;
    use crate::manifest::tests::{chunk, file};

    fn manifest(files: Vec<FileEntry>) -> Manifest {
        Manifest {
            depot_id: 1,
            gid: 1,
            creation_time: 0,
            files,
        }
    }

    fn unused_cdn() -> Option<Arc<CdnClient>> {
        Some(Arc::new(CdnClient::new(
            crate::cdn::HttpClient::new(),
            vec![crate::CdnServer {
                base_url: "http://127.0.0.1:9".into(),
                load: 0.0,
            }],
        )))
    }

    #[test]
    fn fresh_install_downloads_everything() {
        let new = manifest(vec![
            FileEntry {
                flags: flags::DIRECTORY,
                ..file("data", 0, vec![])
            },
            FileEntry {
                flags: flags::EXECUTABLE,
                ..file("bin\\game", 1, vec![chunk(1, 0, 10), chunk(2, 10, 5)])
            },
            file("empty.txt", 2, vec![]),
        ]);
        let p = plan(None, &new, &HashSet::new()).unwrap();
        assert_eq!(p.dirs, [PathBuf::from("data")]);
        assert_eq!(p.files.len(), 2);
        assert_eq!(p.files[0].path, Path::new("bin").join("game"));
        assert!(p.files[0].parts.iter().all(|p| matches!(p, Part::Download(_))));
        assert!(p.files[1].parts.is_empty());
        assert_eq!((p.total_bytes(), p.download_bytes()), (15, 15));
        assert!(p.delete.is_empty());
    }

    #[test]
    fn update_reuses_unchanged_data() {
        let old = manifest(vec![
            file("same", 1, vec![chunk(1, 0, 10)]),
            file("changed", 2, vec![chunk(2, 0, 10), chunk(3, 10, 10)]),
            file("gone", 4, vec![chunk(4, 0, 10)]),
        ]);
        let new = manifest(vec![
            file("same", 1, vec![chunk(1, 0, 10)]),
            // Chunk 3 moved to the front; chunk 5 is new.
            file("changed", 9, vec![chunk(3, 0, 10), chunk(5, 10, 10)]),
            file("new", 6, vec![chunk(6, 0, 10)]),
        ]);
        let p = plan(Some(&old), &new, &HashSet::new()).unwrap();
        let paths: Vec<_> = p.files.iter().map(|f| f.path.clone()).collect();
        assert_eq!(paths, [PathBuf::from("changed"), PathBuf::from("new")]);
        assert_eq!(
            p.files[0].parts,
            [
                Part::Copy {
                    from: 10,
                    chunk: chunk(3, 0, 10)
                },
                Part::Download(chunk(5, 10, 10)),
            ]
        );
        assert_eq!((p.total_bytes(), p.download_bytes()), (30, 20));
        assert_eq!(p.delete, [PathBuf::from("gone")]);
    }

    #[test]
    fn resume_skips_finished_files() {
        let new = manifest(vec![
            file("a", 1, vec![chunk(1, 0, 10)]),
            file("b", 2, vec![chunk(2, 0, 10)]),
        ]);
        let p = plan(None, &new, &HashSet::from([0])).unwrap();
        assert_eq!(p.files.len(), 1);
        assert_eq!(p.files[0].index, 1);
    }

    #[test]
    fn rejects_paths_outside_the_folder() {
        for bad in ["../x", "a\\..\\..\\x", "/etc/passwd", "\\x", "C:\\x", "", "."] {
            assert!(safe_path(bad).is_err(), "{bad:?}");
        }
        assert_eq!(safe_path("a\\.\\b//c").unwrap(), Path::new("a").join("b").join("c"));

        let link = |target: &str| {
            let new = manifest(vec![FileEntry {
                flags: flags::SYMLINK,
                link_target: Some(target.into()),
                ..file("lib/libfoo.so", 0, vec![])
            }]);
            plan(None, &new, &HashSet::new())
        };
        assert!(link("libfoo.so.1").is_ok());
        assert!(link("../bin/x").is_ok());
        assert!(link("../../x").is_err());
        assert!(link("/usr/lib/libfoo.so").is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_refuses_existing_linked_parent_for_writes_and_deletes() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("game");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("keep"), b"safe").unwrap();
        symlink(&outside, root.join("redirect")).unwrap();

        let new = manifest(vec![file("redirect/new", 1, vec![])]);
        let write = plan(None, &new, &HashSet::new()).unwrap();
        assert!(
            run(unused_cdn(), 1, [0; 32], &root, write, &AtomicU64::new(0), |_| {})
                .await
                .is_err()
        );
        assert!(!outside.join("new").exists());

        let old = manifest(vec![file("redirect/keep", 1, vec![])]);
        let delete = plan(Some(&old), &manifest(vec![]), &HashSet::new()).unwrap();
        assert!(
            run(unused_cdn(), 1, [0; 32], &root, delete, &AtomicU64::new(0), |_| {})
                .await
                .is_err()
        );
        assert_eq!(std::fs::read(outside.join("keep")).unwrap(), b"safe");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_refuses_linked_partial_file() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("game");
        std::fs::create_dir_all(&root).unwrap();
        let outside = dir.path().join("keep");
        std::fs::write(&outside, b"safe").unwrap();
        symlink(&outside, root.join("f.rvpart")).unwrap();

        let new = manifest(vec![file("f", 1, vec![])]);
        let plan = plan(None, &new, &HashSet::new()).unwrap();
        assert!(
            run(unused_cdn(), 1, [0; 32], &root, plan, &AtomicU64::new(0), |_| {})
                .await
                .is_err()
        );
        assert_eq!(std::fs::read(outside).unwrap(), b"safe");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_replaces_a_link_at_the_final_file_without_following_it() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("game");
        std::fs::create_dir_all(&root).unwrap();
        let outside = dir.path().join("keep");
        std::fs::write(&outside, b"safe").unwrap();
        symlink(&outside, root.join("f")).unwrap();

        let new = manifest(vec![file("f", 1, vec![])]);
        let plan = plan(None, &new, &HashSet::new()).unwrap();
        run(unused_cdn(), 1, [0; 32], &root, plan, &AtomicU64::new(0), |_| {})
            .await
            .unwrap();
        assert_eq!(std::fs::read(&outside).unwrap(), b"safe");
        assert_eq!(std::fs::read(root.join("f")).unwrap(), b"");
    }

    /// A half-done `.rvpart` from a stopped run: its chunks are reused, so the
    /// (unreachable) CDN is never needed.
    #[tokio::test]
    async fn run_resumes_a_half_done_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (a, b) = (vec![1u8; 10], vec![2u8; 6]);
        let ca = Chunk {
            crc: adler32(&a),
            ..chunk(1, 0, 10)
        };
        let cb = Chunk {
            crc: adler32(&b),
            ..chunk(2, 10, 6)
        };
        std::fs::write(root.join("f.rvpart"), [a.clone(), b.clone()].concat()).unwrap();
        let new = manifest(vec![file("f", 1, vec![ca, cb])]);
        let p = plan(None, &new, &HashSet::new()).unwrap();
        assert_eq!(p.download_bytes(), 16);

        let cdn = Arc::new(CdnClient::new(
            crate::cdn::HttpClient::new(),
            vec![crate::CdnServer {
                base_url: "http://127.0.0.1:9".into(),
                load: 0.0,
            }],
        ));
        let progress = AtomicU64::new(0);
        run(Some(cdn), 1, [0; 32], root, p, &progress, |_| {}).await.unwrap();
        assert_eq!(std::fs::read(root.join("f")).unwrap(), [a, b].concat());
        assert_eq!(progress.load(Ordering::Relaxed), 16);
    }

    /// `run` with copy parts only, so no CDN is needed: an update that
    /// reorders a file's data, removes a file, and adds an empty one.
    #[tokio::test]
    async fn run_applies_an_update_from_local_data() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (a, b) = (vec![1u8; 10], vec![2u8; 6]);
        std::fs::write(root.join("f"), [a.clone(), b.clone()].concat()).unwrap();
        std::fs::write(root.join("gone"), b"x").unwrap();

        let ca = Chunk {
            crc: adler32(&a),
            ..chunk(1, 0, 10)
        };
        let cb = Chunk {
            crc: adler32(&b),
            ..chunk(2, 10, 6)
        };
        let old = manifest(vec![file("f", 1, vec![ca, cb]), file("gone", 3, vec![])]);
        let new = manifest(vec![
            file("f", 2, vec![Chunk { offset: 0, ..cb }, Chunk { offset: 6, ..ca }]),
            file("sub\\empty", 4, vec![]),
        ]);
        let p = plan(Some(&old), &new, &HashSet::new()).unwrap();
        assert_eq!(p.download_bytes(), 0);
        let total = p.total_bytes();

        // Never used: every part is a copy.
        let cdn = Arc::new(CdnClient::new(
            crate::cdn::HttpClient::new(),
            vec![crate::CdnServer {
                base_url: "http://127.0.0.1:9".into(),
                load: 0.0,
            }],
        ));
        let progress = AtomicU64::new(0);
        let mut done = Vec::new();
        run(Some(cdn), 1, [0; 32], root, p, &progress, |i| done.push(i))
            .await
            .unwrap();

        assert_eq!(std::fs::read(root.join("f")).unwrap(), [b, a].concat());
        assert_eq!(std::fs::read(root.join("sub").join("empty")).unwrap(), b"");
        assert!(!root.join("gone").exists());
        assert!(!root.join("f.rvpart").exists());
        assert_eq!(progress.load(Ordering::Relaxed), total);
        done.sort();
        assert_eq!(done, [0, 1]);
    }

    #[cfg(unix)]
    #[test]
    fn finished_files_are_all_executable() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let (part, target) = (dir.path().join("a.part"), dir.path().join("a"));
        std::fs::write(&part, b"x").unwrap();
        std::fs::set_permissions(&part, std::fs::Permissions::from_mode(0o600)).unwrap();
        finish_file(&target, &part).unwrap();
        assert_eq!(std::fs::metadata(&target).unwrap().permissions().mode() & 0o777, 0o755);
    }
}
