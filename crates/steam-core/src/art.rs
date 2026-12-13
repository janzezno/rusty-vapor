//! Game artwork: covers, hero banners, logos, icons and store screenshots
//! from Steam's image CDN.
//!
//! App info names each picture's path (`common/library_assets_full`); newer
//! apps put a content hash in it, so the old fixed names don't work for them.
//! Pictures are fetched only when the UI asks (it asks for what it is about
//! to draw), shrunk to the size the UI shows them at, and kept in
//! `<cache dir>/rusty-vapor/art/<appid>/<kind>-<key>.<ext>`, where `<key>`
//! comes from the CDN path: new artwork gets a new file, and the old one is
//! removed. A picture Steam doesn't have is remembered as an empty `.none`
//! file, so it isn't asked for again.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use steam_net::cm::HttpClient;
use tokio::sync::{Semaphore, mpsc};

use crate::vdf::Vdf;

const STORE_ASSETS: &str = "https://shared.steamstatic.com/store_item_assets/steam/apps";
const COMMUNITY_ICONS: &str = "https://shared.steamstatic.com/community_assets/images/apps";
/// Downloads at once.
const PARALLEL: usize = 4;
/// Heroes are the largest, around 250 KB to 2 MB.
const MAX_SIZE: usize = 8 * 1024 * 1024;
/// How often finished pictures go to the UI, at most.
const TELL_INTERVAL: Duration = Duration::from_millis(150);

/// Kept sizes, in pixels. The UI shows covers at about 180×270 and heroes
/// across the page; this leaves room for scaled displays.
const COVER_SIZE: (u32, u32) = (300, 450);
const HERO_WIDTH: u32 = 1600;
const LOGO_WIDTH: u32 = 640;
/// Screenshot thumbnails show about 200 pixels wide, and open at up to the
/// page's width.
const THUMBNAIL_WIDTH: u32 = 400;
const SCREENSHOT_WIDTH: u32 = 1600;

/// Which picture of an app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ArtKind {
    /// The 2:3 box art of the library grid.
    Cover,
    /// The wide banner at the top of a game's page.
    Hero,
    /// The game's name as artwork, drawn over the hero.
    Logo,
    /// The small square icon of list rows.
    Icon,
    /// One of the store page's screenshots, by its place there
    /// ([`StorePage::screenshots`](crate::store::StorePage::screenshots)):
    /// the thumbnail, or the `full` picture. Made with
    /// [`ArtKind::screenshot`].
    Screenshot {
        index: u8,
        full: bool,
        /// A hash of the picture's source, so a screenshot the developer
        /// replaced or moved is a new picture, not the one fetched before.
        source: u64,
    },
}

impl ArtKind {
    /// The kind of a screenshot at `index` on the store page, whose picture
    /// is at `source` ([`Screenshot`](crate::store::Screenshot)).
    pub fn screenshot(index: u8, full: bool, source: &str) -> ArtKind {
        ArtKind::Screenshot {
            index,
            full,
            source: hash(source),
        }
    }

    /// The start of its file names, up to the first `-`.
    fn name(self) -> String {
        match self {
            ArtKind::Cover => "cover".into(),
            ArtKind::Hero => "hero".into(),
            ArtKind::Logo => "logo".into(),
            ArtKind::Icon => "icon".into(),
            ArtKind::Screenshot { index, full: false, .. } => format!("shot{index}"),
            ArtKind::Screenshot { index, full: true, .. } => format!("shotfull{index}"),
        }
    }

    fn extension(self) -> &'static str {
        match self {
            ArtKind::Logo => "png",
            _ => "jpg",
        }
    }
}

/// Where an app's pictures are on the CDN, from its app info. `None` when
/// the app has no such picture.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppArt {
    /// Path of the cover under the app's store-assets folder.
    pub cover: Option<String>,
    pub hero: Option<String>,
    pub logo: Option<String>,
    /// Hash of the community icon.
    pub icon: Option<String>,
    /// Where the logo goes on the hero.
    pub logo_position: LogoPosition,
}

impl AppArt {
    /// The source of one picture: the part of its URL that names it.
    /// `None` for screenshots, which come from the store page instead.
    pub fn source(&self, kind: ArtKind) -> Option<&str> {
        match kind {
            ArtKind::Cover => self.cover.as_deref(),
            ArtKind::Hero => self.hero.as_deref(),
            ArtKind::Logo => self.logo.as_deref(),
            ArtKind::Icon => self.icon.as_deref(),
            ArtKind::Screenshot { .. } => None,
        }
    }
}

/// Where the logo sits on the hero, as the official client places it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogoPosition {
    pub pin: LogoPin,
    /// The logo's largest width and height, in thousandths of the hero's.
    pub width: u16,
    pub height: u16,
}

impl Default for LogoPosition {
    fn default() -> Self {
        LogoPosition {
            pin: LogoPin::BottomLeft,
            width: 500,
            height: 500,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LogoPin {
    #[default]
    BottomLeft,
    UpperLeft,
    UpperCenter,
    CenterCenter,
    BottomCenter,
}

impl LogoPin {
    fn parse(text: &str) -> Self {
        match text {
            "UpperLeft" => LogoPin::UpperLeft,
            "UpperCenter" => LogoPin::UpperCenter,
            "CenterCenter" => LogoPin::CenterCenter,
            "BottomCenter" => LogoPin::BottomCenter,
            _ => LogoPin::BottomLeft,
        }
    }

    pub(crate) fn to_u8(self) -> u8 {
        match self {
            LogoPin::BottomLeft => 0,
            LogoPin::UpperLeft => 1,
            LogoPin::UpperCenter => 2,
            LogoPin::CenterCenter => 3,
            LogoPin::BottomCenter => 4,
        }
    }

    pub(crate) fn from_u8(value: u8) -> Self {
        match value {
            1 => LogoPin::UpperLeft,
            2 => LogoPin::UpperCenter,
            3 => LogoPin::CenterCenter,
            4 => LogoPin::BottomCenter,
            _ => LogoPin::BottomLeft,
        }
    }
}

/// Reads the picture paths from an app's `common` section.
pub fn parse(common: Option<&Vdf>) -> AppArt {
    let Some(common) = common else {
        return AppArt::default();
    };
    let full = common.get("library_assets_full");
    // Older app info only says which pictures exist; they have fixed names.
    let listed = |asset: &str| common.path(&["library_assets", asset]).is_some();
    let path = |asset: &str, fixed: &str| {
        full.and_then(|f| f.path(&[asset, "image"]))
            .and_then(english)
            .or_else(|| listed(asset).then(|| fixed.to_owned()))
    };
    let position = common
        .path(&["library_assets", "logo_position"])
        .or_else(|| full.and_then(|f| f.path(&["library_logo", "logo_position"])));
    AppArt {
        cover: path("library_capsule", "library_600x900.jpg"),
        hero: path("library_hero", "library_hero.jpg"),
        logo: path("library_logo", "logo.png"),
        icon: common
            .get("icon")
            .and_then(Vdf::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        logo_position: position.map(logo_position).unwrap_or_default(),
    }
}

/// The English entry of a per-language map, or the first one.
fn english(images: &Vdf) -> Option<String> {
    images
        .get("english")
        .or_else(|| images.entries().first().map(|(_, v)| v))
        .and_then(Vdf::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn logo_position(node: &Vdf) -> LogoPosition {
    let per_mille = |key: &str, default: u16| {
        node.get(key)
            .and_then(Vdf::as_str)
            .and_then(|s| s.trim().parse::<f32>().ok())
            .map_or(default, |pct| (pct * 10.0).clamp(0.0, 1000.0).round() as u16)
    };
    let default = LogoPosition::default();
    LogoPosition {
        pin: node
            .get("pinned_position")
            .and_then(Vdf::as_str)
            .map(LogoPin::parse)
            .unwrap_or_default(),
        width: per_mille("width_pct", default.width),
        height: per_mille("height_pct", default.height),
    }
}

/// The CDN address of a picture, from its [`AppArt::source`] or, for a
/// screenshot, its [`Screenshot`](crate::store::Screenshot) source.
pub fn url(appid: u32, kind: ArtKind, source: &str) -> String {
    match kind {
        ArtKind::Icon => format!("{COMMUNITY_ICONS}/{appid}/{source}.jpg"),
        _ => format!("{STORE_ASSETS}/{appid}/{source}"),
    }
}

/// A short, stable name for a CDN path.
fn key(source: &str) -> String {
    format!("{:016x}", hash(source))
}

/// FNV-1a: stable across runs and builds, unlike `std`'s hasher.
fn hash(source: &str) -> u64 {
    source.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Pictures on disk, by app and kind.
pub type ArtIndex = HashMap<(u32, ArtKind), PathBuf>;

/// One picture the UI wants.
#[derive(Debug, Clone)]
pub struct ArtRequest {
    pub appid: u32,
    pub kind: ArtKind,
    /// From [`AppArt::source`].
    pub source: String,
}

/// Hands requests to the art task.
#[derive(Debug, Clone)]
pub struct ArtSender(mpsc::UnboundedSender<Vec<ArtRequest>>);

impl ArtSender {
    pub fn want(&self, requests: Vec<ArtRequest>) {
        if !requests.is_empty() {
            let _ = self.0.send(requests);
        }
    }
}

/// Starts the art task. `tell` gets every picture on disk so far, whenever
/// more are ready.
pub fn spawn(http: HttpClient, tell: impl Fn(Arc<ArtIndex>) + Send + 'static) -> ArtSender {
    let dir = crate::dirs::cache_dir().map(|d| d.join("rusty-vapor").join("art"));
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(Worker::new(dir, http).run(rx, tell));
    ArtSender(tx)
}

/// Pictures looked for: the file, or `None` when Steam has none or it failed.
type Done = Vec<((u32, ArtKind), Option<PathBuf>)>;

/// One picture to look for on disk, then download if it isn't there.
struct Job {
    request: ArtRequest,
    file: PathBuf,
    /// Marks a picture Steam doesn't have.
    missing: PathBuf,
}

struct Worker {
    dir: Option<PathBuf>,
    http: HttpClient,
    ready: ArtIndex,
    /// Looked for, found, missing or failed this session; not tried again.
    tried: HashSet<(u32, ArtKind)>,
    limit: Arc<Semaphore>,
    done_tx: mpsc::UnboundedSender<Done>,
    done_rx: mpsc::UnboundedReceiver<Done>,
}

impl Worker {
    fn new(dir: Option<PathBuf>, http: HttpClient) -> Self {
        let (done_tx, done_rx) = mpsc::unbounded_channel();
        Worker {
            dir,
            http,
            ready: HashMap::new(),
            tried: HashSet::new(),
            limit: Arc::new(Semaphore::new(PARALLEL)),
            done_tx,
            done_rx,
        }
    }

    async fn run(mut self, mut requests: mpsc::UnboundedReceiver<Vec<ArtRequest>>, tell: impl Fn(Arc<ArtIndex>)) {
        let mut tick = tokio::time::interval(TELL_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut dirty = false;
        loop {
            tokio::select! {
                batch = requests.recv() => match batch {
                    Some(batch) => self.want(batch),
                    None => return,
                },
                Some(done) = self.done_rx.recv() => {
                    for (key, path) in done {
                        if let Some(path) = path {
                            self.ready.insert(key, path);
                            dirty = true;
                        }
                    }
                }
                _ = tick.tick(), if dirty => {
                    dirty = false;
                    tell(Arc::new(self.ready.clone()));
                }
            }
        }
    }

    /// Looks for a batch's pictures on disk in one go, so those already
    /// there reach the UI together rather than over several ticks, and
    /// downloads the rest.
    fn want(&mut self, batch: Vec<ArtRequest>) {
        let Some(dir) = &self.dir else { return };
        let jobs: Vec<Job> = batch
            .into_iter()
            .filter(|request| self.tried.insert((request.appid, request.kind)))
            .map(|request| {
                let folder = dir.join(request.appid.to_string());
                let stem = format!("{}-{}", request.kind.name(), key(&request.source));
                Job {
                    file: folder.join(format!("{stem}.{}", request.kind.extension())),
                    missing: folder.join(format!("{stem}.none")),
                    request,
                }
            })
            .collect();
        if jobs.is_empty() {
            return;
        }
        let (http, limit, done) = (self.http.clone(), self.limit.clone(), self.done_tx.clone());
        tokio::spawn(async move {
            let (known, absent) = tokio::task::spawn_blocking(move || {
                let mut known = Vec::new();
                let mut absent = Vec::new();
                for job in jobs {
                    let id = (job.request.appid, job.request.kind);
                    if job.file.is_file() {
                        known.push((id, Some(job.file)));
                    } else if job.missing.is_file() {
                        known.push((id, None));
                    } else {
                        absent.push(job);
                    }
                }
                (known, absent)
            })
            .await
            .unwrap_or_default();
            if !known.is_empty() {
                let _ = done.send(known);
            }
            for job in absent {
                let (http, limit, done) = (http.clone(), limit.clone(), done.clone());
                tokio::spawn(async move {
                    let Ok(_permit) = limit.acquire_owned().await else {
                        return;
                    };
                    let id = (job.request.appid, job.request.kind);
                    let found = fetch(&http, &job.request, job.file, job.missing).await;
                    let _ = done.send(vec![(id, found)]);
                });
            }
        });
    }
}

/// Downloads, shrinks and stores one picture. Returns its file, or `None`
/// when Steam has no such picture or something failed.
async fn fetch(http: &HttpClient, request: &ArtRequest, file: PathBuf, missing: PathBuf) -> Option<PathBuf> {
    let url = url(request.appid, request.kind, &request.source);
    let response = match http.get(&url).send().await {
        Ok(response) => response,
        Err(err) => {
            tracing::info!(%url, %err, "could not download artwork");
            return None;
        }
    };
    let status = response.status().as_u16();
    if status == 404 || status == 403 {
        // Steam answers 404 (or 403 from some edges) for pictures it doesn't have.
        tracing::debug!(%url, %status, "no such artwork");
        let _ = tokio::task::spawn_blocking(move || write_file(&missing, &[])).await;
        return None;
    }
    let bytes = match response.error_for_status() {
        Ok(response) => response.bytes().await.ok()?,
        Err(err) => {
            tracing::info!(%url, %err, "could not download artwork");
            return None;
        }
    };
    if bytes.is_empty() || bytes.len() > MAX_SIZE {
        tracing::info!(%url, size = bytes.len(), "artwork of unexpected size");
        return None;
    }
    let kind = request.kind;
    tokio::task::spawn_blocking(move || {
        let data = shrink(kind, &bytes).inspect_err(|err| tracing::info!(%url, %err, "bad artwork"))?;
        write_file(&file, &data).inspect_err(|err| tracing::warn!(%err, "could not save artwork"))?;
        remove_older(&file);
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(file)
    })
    .await
    .ok()?
    .ok()
}

/// Shrinks a picture to the size it is shown at, re-encoded in the format
/// its file name says. Icons are already small and stay as they are.
fn shrink(kind: ArtKind, bytes: &[u8]) -> Result<Vec<u8>, image::ImageError> {
    if kind == ArtKind::Icon {
        return Ok(bytes.to_vec());
    }
    let picture = image::load_from_memory(bytes)?;
    let (width, height) = match kind {
        ArtKind::Cover => COVER_SIZE,
        ArtKind::Hero => (HERO_WIDTH, u32::MAX),
        ArtKind::Logo => (LOGO_WIDTH, u32::MAX),
        ArtKind::Screenshot { full: false, .. } => (THUMBNAIL_WIDTH, u32::MAX),
        ArtKind::Screenshot { full: true, .. } => (SCREENSHOT_WIDTH, u32::MAX),
        ArtKind::Icon => unreachable!(),
    };
    let picture = if picture.width() > width || picture.height() > height {
        picture.resize(width, height, image::imageops::FilterType::Triangle)
    } else {
        picture
    };
    let mut out = std::io::Cursor::new(Vec::new());
    match kind {
        ArtKind::Logo => picture.write_to(&mut out, image::ImageFormat::Png)?,
        _ => {
            let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 85);
            picture.to_rgb8().write_with_encoder(encoder)?;
        }
    }
    Ok(out.into_inner())
}

/// Writes then renames, so a cut-off write never looks finished.
fn write_file(file: &Path, data: &[u8]) -> std::io::Result<()> {
    std::fs::create_dir_all(file.parent().expect("art file has a folder"))?;
    let partial = file.with_extension("part");
    std::fs::write(&partial, data)?;
    std::fs::rename(&partial, file)
}

/// Removes the files an older version of the same picture left.
fn remove_older(file: &Path) {
    let (Some(folder), Some(name)) = (file.parent(), file.file_name().and_then(|n| n.to_str())) else {
        return;
    };
    let Some((kind, _)) = name.split_once('-') else { return };
    let Ok(entries) = std::fs::read_dir(folder) else { return };
    for entry in entries.flatten() {
        let other = entry.file_name();
        let Some(other) = other.to_str() else { continue };
        if other != name && other.split_once('-').is_some_and(|(k, _)| k == kind) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vdf;

    fn common(text: &str) -> Vdf {
        let (_, root) = vdf::parse_text(text).unwrap();
        root.get("common").unwrap().clone()
    }

    #[test]
    fn paths_from_full_assets() {
        // Shaped like PEAK's (3527290) app info: hashed folders, several languages.
        let art = parse(Some(&common(
            r#""appinfo" { "common" {
                "icon" "b3a992fd5991bd2f4c956d58e062b0ce2988d6cd"
                "library_assets" { "library_capsule" "en" "logo_position" {
                    "pinned_position" "BottomCenter" "width_pct" "69.09196740395808" "height_pct" "52.27974352885299" } }
                "library_assets_full" {
                    "library_capsule" { "image" { "english" "480bd879/library_600x900.jpg" "schinese" "x.jpg" } }
                    "library_hero" { "image2x" { "english" "d751/library_hero_2x.jpg" } "image" { "english" "d751/library_hero.jpg" } }
                    "library_logo" { "image" { "english" "logo.png" } }
                }
            } }"#,
        )));
        assert_eq!(art.cover.as_deref(), Some("480bd879/library_600x900.jpg"));
        assert_eq!(art.hero.as_deref(), Some("d751/library_hero.jpg"));
        assert_eq!(art.logo.as_deref(), Some("logo.png"));
        assert_eq!(art.icon.as_deref(), Some("b3a992fd5991bd2f4c956d58e062b0ce2988d6cd"));
        assert_eq!(
            art.logo_position,
            LogoPosition {
                pin: LogoPin::BottomCenter,
                width: 691,
                height: 523
            }
        );
    }

    #[test]
    fn fixed_names_when_only_listed() {
        let art = parse(Some(&common(
            r#""appinfo" { "common" { "library_assets" { "library_capsule" "en" "library_hero" "en" } } }"#,
        )));
        assert_eq!(art.cover.as_deref(), Some("library_600x900.jpg"));
        assert_eq!(art.hero.as_deref(), Some("library_hero.jpg"));
        assert_eq!(art.logo, None);
        assert_eq!(art.icon, None);
        assert_eq!(art.logo_position, LogoPosition::default());
    }

    #[test]
    fn no_common_section() {
        assert_eq!(parse(None), AppArt::default());
    }

    #[test]
    fn urls() {
        assert_eq!(
            url(3527290, ArtKind::Cover, "480bd879/library_600x900.jpg"),
            "https://shared.steamstatic.com/store_item_assets/steam/apps/3527290/480bd879/library_600x900.jpg"
        );
        assert_eq!(
            url(503560, ArtKind::Icon, "823158b3"),
            "https://shared.steamstatic.com/community_assets/images/apps/503560/823158b3.jpg"
        );
    }

    #[test]
    fn keys_differ_by_source() {
        assert_eq!(key("a/library_hero.jpg"), key("a/library_hero.jpg"));
        assert_ne!(key("a/library_hero.jpg"), key("b/library_hero.jpg"));
        assert_eq!(key("x").len(), 16);
    }

    fn jpeg(width: u32, height: u32) -> Vec<u8> {
        let picture = image::DynamicImage::ImageRgb8(image::RgbImage::new(width, height));
        let mut out = std::io::Cursor::new(Vec::new());
        picture.write_to(&mut out, image::ImageFormat::Jpeg).unwrap();
        out.into_inner()
    }

    #[test]
    fn shrinks_to_display_size() {
        let size = |bytes: &[u8]| {
            let picture = image::load_from_memory(bytes).unwrap();
            (picture.width(), picture.height())
        };
        assert_eq!(size(&shrink(ArtKind::Cover, &jpeg(600, 900)).unwrap()), (300, 450));
        assert_eq!(size(&shrink(ArtKind::Hero, &jpeg(3840, 1240)).unwrap()), (1600, 517));
        // Smaller pictures aren't blown up.
        assert_eq!(size(&shrink(ArtKind::Cover, &jpeg(200, 300)).unwrap()), (200, 300));
        let logo = shrink(ArtKind::Logo, &jpeg(1280, 720)).unwrap();
        assert_eq!(image::guess_format(&logo).unwrap(), image::ImageFormat::Png);
        assert_eq!(size(&logo), (640, 360));
        let thumbnail = ArtKind::screenshot(0, false, "a.jpg");
        assert_eq!(size(&shrink(thumbnail, &jpeg(600, 338)).unwrap()), (400, 225));
        let full = ArtKind::screenshot(0, true, "a.jpg");
        assert_eq!(size(&shrink(full, &jpeg(1920, 1080)).unwrap()), (1600, 900));
    }

    #[test]
    fn older_versions_are_removed() {
        let dir = tempfile::tempdir().unwrap();
        for name in [
            "cover-old.jpg",
            "cover-new.jpg",
            "hero-1.jpg",
            "cover-gone.none",
            "shot1-a.jpg",
            "shotfull1-b.jpg",
        ] {
            std::fs::write(dir.path().join(name), b"x").unwrap();
        }
        remove_older(&dir.path().join("cover-new.jpg"));
        let mut left: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, ["cover-new.jpg", "hero-1.jpg", "shot1-a.jpg", "shotfull1-b.jpg"]);
    }
}
