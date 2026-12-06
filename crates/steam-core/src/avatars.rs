//! Friends' avatars, downloaded once from Steam's CDN and kept in
//! `<cache dir>/rusty-vapor/avatars/<hash>.jpg`. Steam names an avatar by the
//! hash of its image, so a cached file never goes stale.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use steam_net::cm::HttpClient;
use tokio::sync::{Semaphore, mpsc};

use crate::friends::AvatarHash;

/// Downloads at once; a friends list can name hundreds.
const PARALLEL: usize = 4;
/// Small avatars are about 1 KB; anything this large isn't one.
const MAX_SIZE: usize = 512 * 1024;

pub struct Avatars {
    dir: Option<PathBuf>,
    ready: HashSet<AvatarHash>,
    /// Downloading, or failed this session (not tried again until restart).
    tried: HashSet<AvatarHash>,
    limit: Arc<Semaphore>,
    done_tx: mpsc::UnboundedSender<AvatarHash>,
    done_rx: mpsc::UnboundedReceiver<AvatarHash>,
}

impl Avatars {
    pub fn new() -> Self {
        Self::in_dir(crate::dirs::cache_dir().map(|d| d.join("rusty-vapor").join("avatars")))
    }

    fn in_dir(dir: Option<PathBuf>) -> Self {
        let (done_tx, done_rx) = mpsc::unbounded_channel();
        Avatars {
            dir,
            ready: HashSet::new(),
            tried: HashSet::new(),
            limit: Arc::new(Semaphore::new(PARALLEL)),
            done_tx,
            done_rx,
        }
    }

    fn file(&self, hash: AvatarHash) -> Option<PathBuf> {
        Some(self.dir.as_ref()?.join(format!("{}.jpg", hash.hex())))
    }

    /// The file of an avatar that is on disk.
    pub fn path(&self, hash: AvatarHash) -> Option<PathBuf> {
        self.ready.contains(&hash).then(|| self.file(hash)).flatten()
    }

    /// Makes sure each avatar is on disk, downloading the missing ones in the
    /// background. Returns whether any became ready at once (from the cache).
    pub fn want(&mut self, hashes: impl IntoIterator<Item = AvatarHash>, http: &HttpClient) -> bool {
        let mut found = false;
        for hash in hashes {
            if self.ready.contains(&hash) || self.tried.contains(&hash) {
                continue;
            }
            let Some(file) = self.file(hash) else { continue };
            if file.is_file() {
                self.ready.insert(hash);
                found = true;
                continue;
            }
            self.tried.insert(hash);
            let (http, limit, done) = (http.clone(), self.limit.clone(), self.done_tx.clone());
            tokio::spawn(async move {
                let Ok(_permit) = limit.acquire_owned().await else {
                    return;
                };
                match download(&http, hash, file).await {
                    Ok(()) => {
                        let _ = done.send(hash);
                    }
                    Err(err) => tracing::info!(hash = hash.hex(), %err, "could not download an avatar"),
                }
            });
        }
        found
    }

    /// Waits for a download to finish.
    pub async fn downloaded(&mut self) {
        if let Some(hash) = self.done_rx.recv().await {
            self.ready.insert(hash);
        }
    }
}

impl Default for Avatars {
    fn default() -> Self {
        Self::new()
    }
}

fn url(hash: AvatarHash) -> String {
    format!("https://avatars.steamstatic.com/{}.jpg", hash.hex())
}

async fn download(http: &HttpClient, hash: AvatarHash, file: PathBuf) -> Result<(), String> {
    let response = http
        .get(url(hash))
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| e.to_string())?;
    let bytes = response.bytes().await.map_err(|e| e.to_string())?;
    if bytes.is_empty() || bytes.len() > MAX_SIZE {
        return Err(format!("unexpected size {}", bytes.len()));
    }
    tokio::task::spawn_blocking(move || {
        let dir = file.parent().expect("avatar file has a folder");
        std::fs::create_dir_all(dir)?;
        // Write then rename, so a cut-off download never looks finished.
        let partial = file.with_extension("part");
        std::fs::write(&partial, &bytes)?;
        std::fs::rename(&partial, &file)
    })
    .await
    .expect("avatar write task")
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn avatar_url() {
        let hash = AvatarHash([0xfe; 20]);
        assert_eq!(
            url(hash),
            format!("https://avatars.steamstatic.com/{}.jpg", "fe".repeat(20))
        );
    }

    #[tokio::test]
    async fn cached_files_are_ready_without_downloading() {
        let dir = tempfile::tempdir().unwrap();
        let cached = AvatarHash([1; 20]);
        std::fs::write(dir.path().join(format!("{}.jpg", cached.hex())), b"jpeg").unwrap();

        let mut avatars = Avatars::in_dir(Some(dir.path().to_owned()));
        assert_eq!(avatars.path(cached), None);
        assert!(avatars.want([cached], &HttpClient::new()));
        assert_eq!(
            avatars.path(cached),
            Some(dir.path().join(format!("{}.jpg", cached.hex())))
        );
    }

    /// Needs network: `cargo test -p steam-core avatars -- --ignored`.
    #[tokio::test]
    #[ignore]
    async fn downloads_the_default_avatar() {
        let dir = tempfile::tempdir().unwrap();
        // Steam's default avatar ("?" on a dark background).
        let mut hash = [0; 20];
        for (i, byte) in hash.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&"fef49e7fa7e1997310d705b2a6158ff8dc1cdfeb"[i * 2..i * 2 + 2], 16).unwrap();
        }
        let hash = AvatarHash(hash);
        let mut avatars = Avatars::in_dir(Some(dir.path().to_owned()));
        assert!(!avatars.want([hash], &HttpClient::new()));
        avatars.downloaded().await;
        let file = avatars.path(hash).expect("downloaded");
        let bytes = std::fs::read(file).unwrap();
        assert_eq!(&bytes[..2], &[0xff, 0xd8], "a JPEG");
    }
}
