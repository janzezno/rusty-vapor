//! Checking an installed depot's files against its manifest, and planning
//! the repair of what doesn't match.
//!
//! [`check`] reads each file one chunk at a time and compares the chunk's
//! SHA-1 with its id, so a damaged file tells which of its chunks are bad.
//! [`repair_plan`] turns that into an [`install::Plan`] that copies the good
//! chunks from the file itself and downloads only the bad ones, which
//! [`install::run`] then carries out like any update.

use std::collections::{BTreeMap, HashSet};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use sha1::{Digest, Sha1};

use crate::install::{self, FilePlan, Part, Plan};
use crate::manifest::{FileEntry, Manifest};
use crate::{Error, Result};

/// What [`check`] found for one manifest entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileCheck {
    /// Every chunk matches and the size is right; a directory or symlink is
    /// there as the manifest says.
    Intact,
    /// The file has to be written again. `bad_chunks` are indices into the
    /// file's `chunks` whose data is missing or wrong; the others can be
    /// copied from the file as it is. A file of the wrong size is damaged
    /// even when all of its chunks match. A directory or symlink that is
    /// missing or wrong is damaged with no chunks.
    Damaged { bad_chunks: Vec<usize> },
}

/// Bytes [`check`] reads for `manifest`, leaving out the files in `skip`.
pub fn bytes_to_check(manifest: &Manifest, skip: &HashSet<usize>) -> u64 {
    files_to_check(manifest, skip).map(|(_, f)| f.size).sum()
}

fn files_to_check<'a>(
    manifest: &'a Manifest,
    skip: &'a HashSet<usize>,
) -> impl Iterator<Item = (usize, &'a FileEntry)> + 'a {
    manifest.files.iter().enumerate().filter(|(i, _)| !skip.contains(i))
}

/// Checks every entry of `manifest` under `root` (files, directories and
/// symlinks), except those whose index is in `skip`.
///
/// Blocks. `on_file` is called with each checked entry's manifest index.
/// `progress` grows by each file's size as it is read, to [`bytes_to_check`]
/// in all. Files that aren't in the manifest are left alone.
///
/// # Errors
///
/// [`Error::UnsafePath`] if the manifest names a path outside `root`, and an
/// [`io::ErrorKind::Interrupted`] error once `cancel` is set. A file that
/// can't be read is reported as damaged, not as an error.
pub fn check(
    root: &Path,
    manifest: &Manifest,
    skip: &HashSet<usize>,
    progress: &AtomicU64,
    cancel: &AtomicBool,
    mut on_file: impl FnMut(usize, FileCheck),
) -> Result<()> {
    // Reused for every chunk; chunks are about 1 MB.
    let mut buf = Vec::new();
    for (index, file) in files_to_check(manifest, skip) {
        let path = install::safe_path(&file.name)?;
        let result = if file.is_dir() {
            check_dir(root, &path)
        } else if file.is_symlink() {
            check_link(root, &path, file)
        } else {
            check_file(root, &path, file, &mut buf, progress, cancel)
        };
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Io(io::Error::from(io::ErrorKind::Interrupted)));
        }
        on_file(index, result);
    }
    Ok(())
}

fn damaged_if(bad: bool) -> FileCheck {
    if bad {
        FileCheck::Damaged { bad_chunks: Vec::new() }
    } else {
        FileCheck::Intact
    }
}

fn check_dir(root: &Path, path: &Path) -> FileCheck {
    let is_dir = install::safe_file(root, path, false, false)
        .and_then(std::fs::symlink_metadata)
        .is_ok_and(|meta| meta.is_dir());
    damaged_if(!is_dir)
}

#[cfg(unix)]
fn check_link(root: &Path, path: &Path, file: &FileEntry) -> FileCheck {
    let Some(target) = &file.link_target else {
        // `install::plan` doesn't make a link without a target either.
        return FileCheck::Intact;
    };
    let points_right = install::safe_file(root, path, false, true)
        .and_then(std::fs::read_link)
        .is_ok_and(|found| found == Path::new(&target.replace('\\', "/")));
    damaged_if(!points_right)
}

/// Windows depots rarely have links, and `install::run` doesn't make them
/// on other systems, so checking for them would only report damage forever.
#[cfg(not(unix))]
fn check_link(_: &Path, _: &Path, _: &FileEntry) -> FileCheck {
    FileCheck::Intact
}

fn check_file(
    root: &Path,
    path: &Path,
    file: &FileEntry,
    buf: &mut Vec<u8>,
    progress: &AtomicU64,
    cancel: &AtomicBool,
) -> FileCheck {
    let all_bad = || FileCheck::Damaged {
        bad_chunks: (0..file.chunks.len()).collect(),
    };
    // Counted up front for a file that can't be read, chunk by chunk otherwise.
    let opened = install::safe_file(root, path, false, false)
        .and_then(|target| install::open_existing(&target, false))
        .and_then(|f| Ok((f.metadata()?, f)));
    let (meta, mut f) = match opened {
        Ok((meta, f)) if meta.is_file() => (meta, f),
        _ => {
            progress.fetch_add(file.size, Ordering::Relaxed);
            return all_bad();
        }
    };

    let mut bad_chunks = Vec::new();
    for (i, chunk) in file.chunks.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let end = chunk.offset + u64::from(chunk.size);
        let intact = end <= meta.len() && {
            buf.resize(chunk.size as usize, 0);
            f.seek(SeekFrom::Start(chunk.offset)).is_ok()
                && f.read_exact(buf).is_ok()
                && Sha1::digest(buf.as_slice()).as_slice() == chunk.id
        };
        if !intact {
            bad_chunks.push(i);
        }
        progress.fetch_add(u64::from(chunk.size), Ordering::Relaxed);
    }
    if bad_chunks.is_empty() && meta.len() == file.size {
        FileCheck::Intact
    } else {
        FileCheck::Damaged { bad_chunks }
    }
}

/// A plan that makes again the entries in `damaged` (manifest index to bad
/// chunk indices, as [`FileCheck::Damaged`] gave them): files, directories
/// and symlinks. Nothing is deleted.
///
/// # Errors
///
/// [`Error::UnsafePath`] if the manifest names a path, or a link target,
/// outside the install folder, and [`Error::BadData`] for an index the
/// manifest doesn't have.
pub fn repair_plan(manifest: &Manifest, damaged: &BTreeMap<usize, Vec<usize>>) -> Result<Plan> {
    let mut plan = Plan::default();
    for (&index, bad) in damaged {
        let file = manifest
            .files
            .get(index)
            .ok_or(Error::BadData("damaged file is not in the manifest"))?;
        let path = install::safe_path(&file.name)?;
        if file.is_dir() {
            plan.dirs.push(path);
            continue;
        }
        if let Some(target) = &file.link_target
            && file.is_symlink()
        {
            install::check_link(&path, target)?;
            plan.symlinks.push((path, target.clone()));
            continue;
        }
        let parts = file
            .chunks
            .iter()
            .enumerate()
            .map(|(i, &chunk)| {
                if bad.contains(&i) {
                    Part::Download(chunk)
                } else {
                    // The file's own data at the same place, which `check`
                    // found intact.
                    Part::Copy {
                        from: chunk.offset,
                        chunk,
                    }
                }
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
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use super::*;
    use crate::chunk::adler32;
    use crate::manifest::flags;
    use crate::manifest::tests::file;
    use crate::{Chunk, FileEntry};

    /// A chunk whose id and checksum match `data`, placed at `offset`.
    fn real_chunk(data: &[u8], offset: u64) -> Chunk {
        Chunk {
            id: Sha1::digest(data).into(),
            crc: adler32(data),
            offset,
            size: data.len() as u32,
            compressed: data.len() as u32,
        }
    }

    fn manifest(files: Vec<FileEntry>) -> Manifest {
        Manifest {
            depot_id: 1,
            gid: 1,
            creation_time: 0,
            files,
        }
    }

    fn run_check(root: &Path, m: &Manifest, skip: &HashSet<usize>) -> (BTreeMap<usize, FileCheck>, u64) {
        let progress = AtomicU64::new(0);
        let mut found = BTreeMap::new();
        check(root, m, skip, &progress, &AtomicBool::new(false), |i, c| {
            found.insert(i, c);
        })
        .unwrap();
        (found, progress.into_inner())
    }

    /// The same layout every test starts from: `a` with two chunks, `b`
    /// with one, an empty file, a directory and a symlink.
    fn sample(root: &Path) -> Manifest {
        let (a1, a2, b) = (vec![1u8; 10], vec![2u8; 6], vec![3u8; 4]);
        std::fs::write(root.join("a"), [a1.clone(), a2.clone()].concat()).unwrap();
        std::fs::create_dir(root.join("dir")).unwrap();
        std::fs::write(root.join("dir").join("b"), &b).unwrap();
        std::fs::write(root.join("empty"), b"").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("a", root.join("link")).unwrap();
        manifest(vec![
            file("a", 1, vec![real_chunk(&a1, 0), real_chunk(&a2, 10)]),
            FileEntry {
                flags: flags::DIRECTORY,
                ..file("dir", 0, vec![])
            },
            file("dir\\b", 2, vec![real_chunk(&b, 0)]),
            file("empty", 3, vec![]),
            FileEntry {
                flags: flags::SYMLINK,
                link_target: Some("a".into()),
                ..file("link", 0, vec![])
            },
        ])
    }

    #[test]
    fn intact_files_pass() {
        let dir = tempfile::tempdir().unwrap();
        let m = sample(dir.path());
        let (found, progress) = run_check(dir.path(), &m, &HashSet::new());
        assert_eq!(found.len(), 5);
        assert!(found.values().all(|c| *c == FileCheck::Intact), "{found:?}");
        assert_eq!(progress, 20);
        assert_eq!(bytes_to_check(&m, &HashSet::new()), 20);
    }

    #[test]
    fn finds_missing_resized_and_corrupt_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let m = sample(root);
        // One byte of a's second chunk flipped.
        let mut a = std::fs::read(root.join("a")).unwrap();
        a[12] ^= 0xff;
        std::fs::write(root.join("a"), a).unwrap();
        std::fs::remove_file(root.join("dir").join("b")).unwrap();
        std::fs::write(root.join("empty"), b"extra").unwrap();

        let (found, progress) = run_check(root, &m, &HashSet::new());
        assert_eq!(
            found,
            BTreeMap::from([
                (0, FileCheck::Damaged { bad_chunks: vec![1] }),
                (1, FileCheck::Intact),
                (2, FileCheck::Damaged { bad_chunks: vec![0] }),
                (3, FileCheck::Damaged { bad_chunks: vec![] }),
                (4, FileCheck::Intact),
            ])
        );
        assert_eq!(progress, 20);
    }

    #[test]
    fn a_short_file_loses_only_the_chunks_past_its_end() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let m = sample(root);
        let a = std::fs::read(root.join("a")).unwrap();
        std::fs::write(root.join("a"), &a[..12]).unwrap();
        let (found, _) = run_check(root, &m, &HashSet::new());
        assert_eq!(found[&0], FileCheck::Damaged { bad_chunks: vec![1] });
    }

    #[test]
    fn skips_files_already_checked() {
        let dir = tempfile::tempdir().unwrap();
        let m = sample(dir.path());
        let skip = HashSet::from([0, 1, 3, 4]);
        let (found, progress) = run_check(dir.path(), &m, &skip);
        assert_eq!(found.keys().copied().collect::<Vec<_>>(), [2]);
        assert_eq!(progress, 4);
        assert_eq!(bytes_to_check(&m, &skip), 4);
    }

    #[test]
    fn stops_when_cancelled() {
        let dir = tempfile::tempdir().unwrap();
        let m = sample(dir.path());
        let cancel = AtomicBool::new(false);
        let mut seen = 0;
        let result = check(dir.path(), &m, &HashSet::new(), &AtomicU64::new(0), &cancel, |_, _| {
            seen += 1;
            cancel.store(true, Ordering::Relaxed);
        });
        assert!(matches!(result, Err(Error::Io(e)) if e.kind() == io::ErrorKind::Interrupted));
        assert_eq!(seen, 1);
    }

    #[cfg(unix)]
    #[test]
    fn does_not_read_through_links() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("game");
        std::fs::create_dir(&root).unwrap();
        let m = sample(&root);
        // The same data, but behind a link: it doesn't count as the file.
        let outside = dir.path().join("outside");
        std::fs::rename(root.join("a"), &outside).unwrap();
        symlink(&outside, root.join("a")).unwrap();
        let (found, _) = run_check(&root, &m, &HashSet::new());
        assert_eq!(found[&0], FileCheck::Damaged { bad_chunks: vec![0, 1] });
    }

    #[cfg(unix)]
    #[test]
    fn finds_a_wrong_link_and_a_missing_directory() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let m = sample(root);
        std::fs::remove_file(root.join("link")).unwrap();
        std::os::unix::fs::symlink("elsewhere", root.join("link")).unwrap();
        std::fs::remove_dir_all(root.join("dir")).unwrap();
        let (found, _) = run_check(root, &m, &HashSet::new());
        assert_eq!(found[&1], FileCheck::Damaged { bad_chunks: vec![] });
        assert_eq!(found[&4], FileCheck::Damaged { bad_chunks: vec![] });
    }

    #[test]
    fn repair_plan_downloads_only_bad_chunks() {
        let dir = tempfile::tempdir().unwrap();
        let m = sample(dir.path());
        let damaged = BTreeMap::from([(0, vec![1]), (1, vec![]), (3, vec![]), (4, vec![])]);
        let plan = repair_plan(&m, &damaged).unwrap();
        assert_eq!(plan.dirs, [PathBuf::from("dir")]);
        assert_eq!(plan.symlinks, [(PathBuf::from("link"), "a".to_owned())]);
        assert!(plan.delete.is_empty());
        let chunks = &m.files[0].chunks;
        assert_eq!(
            plan.files[0].parts,
            [
                Part::Copy {
                    from: 0,
                    chunk: chunks[0]
                },
                Part::Download(chunks[1])
            ]
        );
        assert_eq!(plan.files[1].path, PathBuf::from("empty"));
        assert!(plan.files[1].parts.is_empty());
        assert_eq!(plan.download_bytes(), 6);
    }

    /// Damage that needs no download (a file with extra bytes after intact
    /// data, an empty file that isn't, a removed link) is repaired from local
    /// data alone.
    #[cfg(unix)]
    #[tokio::test]
    async fn repair_from_local_data() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let m = sample(root);
        let mut a = std::fs::read(root.join("a")).unwrap();
        let expected_a = a.clone();
        a.extend_from_slice(b"junk");
        std::fs::write(root.join("a"), a).unwrap();
        std::fs::write(root.join("empty"), b"extra").unwrap();
        std::fs::remove_file(root.join("link")).unwrap();

        let (found, _) = run_check(root, &m, &HashSet::new());
        let damaged: BTreeMap<usize, Vec<usize>> = found
            .into_iter()
            .filter_map(|(i, c)| match c {
                FileCheck::Damaged { bad_chunks } => Some((i, bad_chunks)),
                FileCheck::Intact => None,
            })
            .collect();
        assert_eq!(damaged.keys().copied().collect::<Vec<_>>(), [0, 3, 4]);
        let plan = repair_plan(&m, &damaged).unwrap();
        assert_eq!(plan.download_bytes(), 0);

        // Never used: nothing has to be downloaded.
        let cdn = Arc::new(crate::CdnClient::new(
            crate::cdn::HttpClient::new(),
            vec![crate::CdnServer {
                base_url: "http://127.0.0.1:9".into(),
                load: 0.0,
            }],
        ));
        let mut done = Vec::new();
        install::run(cdn, 1, [0; 32], root, plan, &AtomicU64::new(0), |i| done.push(i))
            .await
            .unwrap();
        done.sort();
        assert_eq!(done, [0, 3]);
        assert_eq!(std::fs::read(root.join("a")).unwrap(), expected_a);
        assert_eq!(std::fs::read(root.join("empty")).unwrap(), b"");
        assert_eq!(std::fs::read_link(root.join("link")).unwrap(), Path::new("a"));
        let (found, _) = run_check(root, &m, &HashSet::new());
        assert!(found.values().all(|c| *c == FileCheck::Intact));
    }
}
