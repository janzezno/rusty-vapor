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
//! up where it stopped.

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
}

#[derive(Debug, PartialEq, Eq)]
pub struct FilePlan {
    /// Index of the file in the new manifest.
    pub index: usize,
    pub path: PathBuf,
    pub size: u64,
    pub executable: bool,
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
            executable: file.is_executable(),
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
fn check_link(link: &Path, target: &str) -> Result<()> {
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
/// called with the manifest index of every file once it is in place.
pub async fn run(
    cdn: Arc<CdnClient>,
    depot_id: u32,
    key: DepotKey,
    root: &Path,
    plan: Plan,
    progress: &AtomicU64,
    mut file_done: impl FnMut(usize),
) -> Result<()> {
    let root = root.to_path_buf();
    {
        let (root, dirs) = (root.clone(), plan.dirs.clone());
        blocking(move || {
            std::fs::create_dir_all(&root)?;
            dirs.iter().try_for_each(|d| std::fs::create_dir_all(root.join(d)))
        })
        .await?;
    }

    let files: Arc<Vec<FilePlan>> = Arc::new(plan.files);
    let mut remaining: Vec<usize> = files.iter().map(|f| f.parts.len()).collect();
    let mut started = vec![false; files.len()];

    // Files without data (empty files) are written right away.
    for (i, file) in files.iter().enumerate().filter(|(_, f)| f.parts.is_empty()) {
        let (root, path, executable) = (root.clone(), file.path.clone(), file.executable);
        blocking(move || {
            let part = part_path(&root.join(&path));
            open_part(&part, 0)?;
            finish_file(&root.join(&path), &part, executable)
        })
        .await?;
        file_done(files[i].index);
    }

    let jobs = files
        .iter()
        .enumerate()
        .flat_map(|(i, f)| f.parts.iter().map(move |&part| (i, part)))
        .map(|(i, part)| {
            let (cdn, root, files) = (cdn.clone(), root.clone(), files.clone());
            AbortOnDrop(tokio::spawn(async move {
                let data = fetch_part(&cdn, depot_id, &key, &root.join(&files[i].path), part).await?;
                Ok::<_, Error>((i, part.chunk().offset, data))
            }))
        });
    let mut results = futures_util::stream::iter(jobs).buffer_unordered(CONCURRENCY);

    while let Some(result) = results.next().await {
        let (i, offset, data) = result.map_err(|e| Error::Io(io::Error::other(e)))??;
        let file = &files[i];
        let target = root.join(&file.path);
        let part = part_path(&target);
        let len = data.len() as u64;
        let first = !std::mem::replace(&mut started[i], true);
        let size = file.size;
        blocking(move || {
            let mut f = if first {
                if let Some(dir) = part.parent() {
                    std::fs::create_dir_all(dir)?;
                }
                open_part(&part, size)?
            } else {
                std::fs::OpenOptions::new().write(true).open(&part)?
            };
            f.seek(SeekFrom::Start(offset))?;
            f.write_all(&data)
        })
        .await?;
        progress.fetch_add(len, Ordering::Relaxed);

        remaining[i] -= 1;
        if remaining[i] == 0 {
            let (part, executable) = (part_path(&target), file.executable);
            blocking(move || finish_file(&target, &part, executable)).await?;
            file_done(file.index);
        }
    }
    drop(results);

    let (symlinks, delete) = (plan.symlinks, plan.delete);
    blocking(move || {
        for (link, target) in &symlinks {
            make_symlink(&root.join(link), target)?;
        }
        for path in &delete {
            match std::fs::remove_file(root.join(path)) {
                Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
                _ => {}
            }
        }
        Ok(())
    })
    .await?;
    Ok(())
}

/// Gets the data of one part: from the CDN, or copied from the old file
/// (falling back to the CDN if the old data doesn't match).
async fn fetch_part(cdn: &CdnClient, depot_id: u32, key: &DepotKey, old_file: &Path, part: Part) -> Result<Vec<u8>> {
    let chunk = *part.chunk();
    if let Part::Copy { from, .. } = part {
        let old_file = old_file.to_path_buf();
        let copied = blocking(move || {
            let mut f = std::fs::File::open(old_file)?;
            f.seek(SeekFrom::Start(from))?;
            let mut buf = vec![0; chunk.size as usize];
            f.read_exact(&mut buf)?;
            Ok(buf)
        })
        .await;
        match copied {
            Ok(data) if adler32(&data) == chunk.crc => return Ok(data),
            _ => tracing::debug!(chunk = %chunk.id_hex(), "old data unusable, downloading"),
        }
    }
    let raw = cdn.chunk(depot_id, &chunk).await?;
    let key = *key;
    tokio::task::spawn_blocking(move || chunk::decode(&raw, &key, &chunk))
        .await
        .map_err(|e| Error::Io(io::Error::other(e)))?
}

fn part_path(target: &Path) -> PathBuf {
    let mut name = target.as_os_str().to_owned();
    name.push(PART_SUFFIX);
    PathBuf::from(name)
}

fn open_part(part: &Path, size: u64) -> io::Result<std::fs::File> {
    if let Some(dir) = part.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(part)?;
    f.set_len(size)?;
    Ok(f)
}

fn finish_file(target: &Path, part: &Path, executable: bool) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if executable { 0o755 } else { 0o644 };
        std::fs::set_permissions(part, std::fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    let _ = executable;
    std::fs::rename(part, target)
}

fn make_symlink(link: &Path, target: &str) -> io::Result<()> {
    #[cfg(unix)]
    {
        if let Some(dir) = link.parent() {
            std::fs::create_dir_all(dir)?;
        }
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
        assert!(p.files[0].executable);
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
        run(cdn, 1, [0; 32], root, p, &progress, |i| done.push(i))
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
}
