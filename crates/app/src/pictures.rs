//! Artwork decoded once and kept in memory, so a picture shows the moment it is drawn.
//!
//! iced decodes a `Handle::from_path` picture on its single image thread, and
//! whenever a new picture loads it drops every picture the last frame didn't
//! draw (`iced_wgpu` `image::raster::Cache::trim`). Scrolling back then
//! decodes the same covers again, and they pop in late. Here each picture a
//! page wants is decoded off the UI thread into an RGBA handle, which iced
//! uploads in the same frame, and kept until it is the least recently wanted
//! one past [`BUDGET`].

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use iced::Task;
use iced::widget::image::Handle;
use steam_core::art::{ArtIndex, ArtKind};
use tokio::sync::Semaphore;

use crate::Message;

type Key = (u32, ArtKind);

/// Bytes of decoded pixels to keep: about a hundred covers. Pictures the
/// page wanted last are kept even past it.
const BUDGET: usize = 64 * 1024 * 1024;
/// Pictures decoded at once.
const PARALLEL: usize = 4;

/// The pictures on disk, and the decoded ones among them.
pub(crate) struct Pictures {
    index: Arc<ArtIndex>,
    decoded: HashMap<Key, Decoded>,
    /// Decoding, decoded or failed, so not decoded again until dropped, with
    /// the `round` each was last wanted in. A decode that finishes after the
    /// page moved on keeps that older round, so it can be dropped first.
    started: HashMap<Key, u64>,
    /// Wanted, on disk and not started yet; [`Pictures::start`] decodes them.
    queue: Vec<(Key, PathBuf)>,
    /// Sum of `Decoded::bytes`.
    bytes: usize,
    /// Counts [`Pictures::want`] calls. Pictures wanted in the latest one
    /// are on screen, so they are never dropped.
    round: u64,
    limit: Arc<Semaphore>,
    /// Drawn while a picture decodes: one clear pixel.
    blank: Handle,
}

struct Decoded {
    handle: Handle,
    /// The file it was decoded from, to notice new artwork replacing it.
    path: PathBuf,
    bytes: usize,
}

/// A decoded picture, on its way from [`decode`] to [`Pictures::insert`].
#[derive(Debug, Clone)]
pub(crate) struct Picture {
    handle: Handle,
    bytes: usize,
}

impl Default for Pictures {
    fn default() -> Self {
        Pictures {
            index: Arc::default(),
            decoded: HashMap::new(),
            started: HashMap::new(),
            queue: Vec::new(),
            bytes: 0,
            round: 0,
            limit: Arc::new(Semaphore::new(PARALLEL)),
            blank: Handle::from_rgba(1, 1, vec![0; 4]),
        }
    }
}

impl Pictures {
    /// The picture to draw, or `None` when it isn't on disk. A picture still
    /// decoding draws as nothing, in the size it will take.
    pub(crate) fn get(&self, key: &Key) -> Option<Handle> {
        self.index.get(key)?;
        Some(self.decoded.get(key).map_or(&self.blank, |d| &d.handle).clone())
    }

    /// Whether the picture is on disk.
    pub(crate) fn on_disk(&self, key: &Key) -> bool {
        self.index.contains_key(key)
    }

    /// Takes the art task's latest list of pictures on disk.
    pub(crate) fn set_index(&mut self, index: Arc<ArtIndex>) {
        let stale: Vec<Key> = self
            .decoded
            .iter()
            .filter(|(key, d)| index.get(key) != Some(&d.path))
            .map(|(key, _)| *key)
            .collect();
        for key in stale {
            self.forget(key);
        }
        self.index = index;
    }

    /// Marks what the page shows now, all at once, queues the pictures among
    /// them that are on disk but not started, and drops the least recently
    /// wanted ones past [`BUDGET`].
    pub(crate) fn want(&mut self, keys: impl IntoIterator<Item = Key>) {
        self.round += 1;
        for key in keys {
            if let Some(used) = self.started.get_mut(&key) {
                *used = self.round;
            } else if let Some(path) = self.index.get(&key) {
                self.started.insert(key, self.round);
                self.queue.push((key, path.clone()));
            }
        }
        // Pictures kept past the budget because they were on screen can go
        // once the page shows fewer of them.
        self.trim();
    }

    /// Starts decoding the queued pictures, in the order they were wanted.
    /// `None` when nothing is queued, so the caller needn't batch an empty task.
    pub(crate) fn start(&mut self) -> Option<Task<Message>> {
        if self.queue.is_empty() {
            return None;
        }
        Some(Task::batch(self.queue.drain(..).map(|(key, path)| {
            Task::perform(decode(path.clone(), self.limit.clone()), move |picture| {
                Message::Decoded(key, path, picture)
            })
        })))
    }

    /// Keeps a picture [`decode`] finished, then drops the least recently
    /// wanted ones past [`BUDGET`].
    pub(crate) fn insert(&mut self, key: Key, path: PathBuf, picture: Option<Picture>) {
        // A picture that didn't decode stays started, so it isn't tried again.
        let Some(picture) = picture else { return };
        if self.index.get(&key) != Some(&path) {
            // New artwork replaced the file while it decoded.
            self.started.remove(&key);
            return;
        }
        let decoded = Decoded {
            handle: picture.handle,
            path,
            bytes: picture.bytes,
        };
        self.bytes += decoded.bytes;
        if let Some(old) = self.decoded.insert(key, decoded) {
            self.bytes -= old.bytes;
        }
        self.trim();
    }

    /// Drops the least recently wanted decoded pictures until they fit in
    /// [`BUDGET`], but never one wanted in the latest round.
    fn trim(&mut self) {
        while self.bytes > BUDGET {
            let oldest = self
                .decoded
                .keys()
                .filter_map(|key| Some((*key, *self.started.get(key)?)))
                .filter(|&(_, used)| used < self.round)
                .min_by_key(|&(_, used)| used)
                .map(|(key, _)| key);
            match oldest {
                Some(key) => self.forget(key),
                None => break,
            }
        }
    }

    /// Drops a decoded picture; it decodes again when it is wanted.
    fn forget(&mut self, key: Key) {
        if let Some(decoded) = self.decoded.remove(&key) {
            self.bytes -= decoded.bytes;
        }
        self.started.remove(&key);
    }
}

/// Decodes a picture on a blocking thread, at most [`PARALLEL`] at once.
/// `None` when the file can't be read or decoded.
async fn decode(path: PathBuf, limit: Arc<Semaphore>) -> Option<Picture> {
    let _permit = limit.acquire_owned().await.ok()?;
    tokio::task::spawn_blocking(move || {
        let decoded = image::ImageReader::open(&path)
            .and_then(image::ImageReader::with_guessed_format)
            .map_err(image::ImageError::from)
            .and_then(image::ImageReader::decode);
        let rgba = match decoded {
            Ok(picture) => picture.into_rgba8(),
            Err(err) => {
                tracing::info!(path = %path.display(), %err, "could not decode artwork");
                return None;
            }
        };
        let (width, height) = rgba.dimensions();
        let pixels = rgba.into_raw();
        Some(Picture {
            bytes: pixels.len(),
            handle: Handle::from_rgba(width, height, pixels),
        })
    })
    .await
    .ok()
    .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(bytes: usize) -> Option<Picture> {
        Some(Picture {
            handle: Handle::from_rgba(1, 1, vec![0; 4]),
            bytes,
        })
    }

    fn pictures(keys: &[Key]) -> Pictures {
        let index = keys
            .iter()
            .map(|&key| (key, PathBuf::from(format!("{}", key.0))))
            .collect();
        let mut pictures = Pictures::default();
        pictures.set_index(Arc::new(index));
        pictures
    }

    const A: Key = (1, ArtKind::Cover);
    const B: Key = (2, ArtKind::Cover);
    const C: Key = (3, ArtKind::Cover);

    #[test]
    fn wants_only_pictures_on_disk_and_only_once() {
        let mut p = pictures(&[A]);
        p.want([A, B]);
        p.want([A, B]);
        assert_eq!(p.queue, vec![(A, PathBuf::from("1"))]);
    }

    #[test]
    fn drops_the_least_recently_wanted_past_the_budget() {
        let mut p = pictures(&[A, B, C]);
        p.want([A]);
        p.insert(A, "1".into(), picture(BUDGET / 2));
        p.want([B]);
        p.insert(B, "2".into(), picture(BUDGET / 2));
        p.want([C]);
        p.insert(C, "3".into(), picture(BUDGET / 2));
        assert!(!p.decoded.contains_key(&A));
        assert!(p.decoded.contains_key(&B) && p.decoded.contains_key(&C));
        assert_eq!(p.bytes, BUDGET);
        // Dropped, so wanting it again decodes it again.
        p.want([A]);
        assert_eq!(p.queue.last(), Some(&(A, PathBuf::from("1"))));
    }

    #[test]
    fn keeps_what_is_on_screen_past_the_budget() {
        let mut p = pictures(&[A, B]);
        p.want([A, B]);
        p.insert(A, "1".into(), picture(BUDGET));
        p.insert(B, "2".into(), picture(BUDGET));
        assert_eq!(p.decoded.len(), 2);
    }

    #[test]
    fn a_late_decode_keeps_the_round_it_was_wanted_in() {
        let mut p = pictures(&[A, B]);
        // A scrolls past before it decodes; B is what stays on screen.
        p.want([A]);
        p.want([B]);
        p.insert(B, "2".into(), picture(BUDGET));
        p.insert(A, "1".into(), picture(BUDGET));
        assert!(!p.decoded.contains_key(&A));
        assert!(p.decoded.contains_key(&B));
    }

    #[test]
    fn drops_what_left_the_screen_once_the_page_shows_less() {
        let mut p = pictures(&[A, B]);
        p.want([A, B]);
        p.insert(A, "1".into(), picture(BUDGET));
        p.insert(B, "2".into(), picture(BUDGET));
        p.want([B]);
        assert!(!p.decoded.contains_key(&A));
        assert_eq!(p.bytes, BUDGET);
    }

    #[test]
    fn new_artwork_replaces_the_decoded_picture() {
        let mut p = pictures(&[A]);
        p.want([A]);
        p.insert(A, "1".into(), picture(10));
        p.set_index(Arc::new([(A, PathBuf::from("new"))].into()));
        assert!(p.decoded.is_empty() && p.bytes == 0);
        // A decode of the old file that finishes late is thrown away.
        p.insert(A, "1".into(), picture(10));
        assert!(p.decoded.is_empty());
    }
}
