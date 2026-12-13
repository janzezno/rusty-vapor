//! A game's news and screenshots, from Steam's public web API and store.
//!
//! The news is the developer's announcements, from the store's events list
//! (`events/ajaxgetpartnereventspageable`, what the store's news page uses),
//! turned from BBCode into short plain-text excerpts; the screenshots are the store page's (`api/appdetails`), as
//! sources the [`art`](crate::art) task downloads and shrinks like any other
//! picture. Neither needs a key or a logon. A game's page is fetched only
//! when the UI asks, and kept in `<cache dir>/rusty-vapor/store/<appid>.json`
//! for six hours, so opening the same game again soon reads the disk.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use steam_net::cm::HttpClient;
use tokio::sync::mpsc;

// `ISteamNews/GetNewsForApp` has the same posts, but not the ids the store
// links them by.
const EVENTS: &str = "https://store.steampowered.com/events/ajaxgetpartnereventspageable/";
const APP_DETAILS: &str = "https://store.steampowered.com/api/appdetails";
/// How long a fetched page is shown before it is fetched again.
const MAX_AGE: Duration = Duration::from_secs(6 * 60 * 60);
/// Announcements to show.
const NEWS_COUNT: usize = 5;
/// Screenshots to show; store pages have up to about thirty.
const SCREENSHOT_COUNT: usize = 12;
/// Characters in an excerpt, before the ellipsis.
const EXCERPT_CHARS: usize = 280;
/// Whole announcements come back; long patch notes run to tens of KB.
const MAX_RESPONSE: usize = 4 * 1024 * 1024;
/// The cache's format. A file of another version is fetched again: version
/// 1 linked announcements to the wrong page.
const CACHE_VERSION: u32 = 2;
/// Gives up on a request that hangs, so the page stops saying "Loading".
const TIMEOUT: Duration = Duration::from_secs(20);

/// What a game's page shows from its store page. Each part is fetched on
/// its own, so one can be missing when the other isn't.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorePage {
    /// The latest announcements, newest first; at most a handful. `None`
    /// when they couldn't be loaded.
    pub news: Option<Vec<NewsItem>>,
    /// The store page's screenshots, in its order. `None` when they
    /// couldn't be loaded.
    pub screenshots: Option<Vec<Screenshot>>,
}

/// One announcement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewsItem {
    /// Plain text.
    pub title: String,
    /// When it was posted, as Unix seconds.
    pub date: u64,
    /// The start of the post as plain text, ending in "…" when cut short.
    pub excerpt: String,
    /// The whole post on the Steam store, to open in a browser.
    pub url: String,
}

/// One screenshot, as sources for [`art::ArtRequest`](crate::art::ArtRequest):
/// paths under the app's store-assets folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Screenshot {
    /// About 600×338.
    pub thumbnail: String,
    /// About 1920×1080.
    pub full: String,
}

/// What [`spawn`]'s task tells about a game: its page, or why there is none.
pub type StoreResult = Result<Arc<StorePage>, String>;

/// Hands requests to the store task.
#[derive(Debug, Clone)]
pub struct StoreSender(mpsc::UnboundedSender<u32>);

impl StoreSender {
    /// Asks for a game's page. The answer comes once, through `tell`; from
    /// memory or disk when it was fetched less than six hours ago. Asking
    /// again while a fetch runs doesn't start another.
    pub fn want(&self, appid: u32) {
        let _ = self.0.send(appid);
    }
}

/// Starts the store task. `tell` gets each game's page as it is ready.
pub fn spawn(http: HttpClient, tell: impl Fn(u32, StoreResult) + Send + 'static) -> StoreSender {
    let dir = crate::dirs::cache_dir().map(|d| d.join("rusty-vapor").join("store"));
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(run(dir, http, rx, tell));
    StoreSender(tx)
}

/// A page on disk or in memory, with when it was fetched.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Cached {
    /// [`CACHE_VERSION`]; files from before it had none.
    #[serde(default)]
    version: u32,
    /// Unix seconds.
    fetched: u64,
    page: StorePage,
}

impl Cached {
    fn fresh(&self, now: u64) -> bool {
        fresh(self.fetched, now)
    }
}

/// Whether a page fetched at `fetched` is still shown as it is (Unix seconds).
fn fresh(fetched: u64, now: u64) -> bool {
    now.saturating_sub(fetched) < MAX_AGE.as_secs()
}

async fn run(
    dir: Option<PathBuf>,
    http: HttpClient,
    mut requests: mpsc::UnboundedReceiver<u32>,
    tell: impl Fn(u32, StoreResult),
) {
    // Pages told this session, with when they were fetched.
    let mut pages: HashMap<u32, (u64, Arc<StorePage>)> = HashMap::new();
    let mut fetching: HashSet<u32> = HashSet::new();
    let (done_tx, mut done_rx) = mpsc::unbounded_channel::<(u32, Result<Cached, String>)>();
    loop {
        tokio::select! {
            appid = requests.recv() => {
                let Some(appid) = appid else { return };
                let now = crate::played::now();
                if let Some((_, page)) = pages.get(&appid).filter(|(fetched, _)| fresh(*fetched, now)) {
                    tell(appid, Ok(page.clone()));
                } else if fetching.insert(appid) {
                    let file = dir.as_ref().map(|d| d.join(format!("{appid}.json")));
                    let (http, done) = (http.clone(), done_tx.clone());
                    tokio::spawn(async move {
                        let _ = done.send((appid, load(&http, appid, file).await));
                    });
                }
            }
            Some((appid, result)) = done_rx.recv() => {
                fetching.remove(&appid);
                match result {
                    Ok(cached) => {
                        let page = Arc::new(cached.page);
                        tell(appid, Ok(page.clone()));
                        pages.insert(appid, (cached.fetched, page));
                    }
                    Err(error) => tell(appid, Err(error)),
                }
            }
        }
    }
}

/// A game's page from `file` while it is fresh, or else from Steam, saved
/// to `file`. A part Steam doesn't answer comes from the old page when
/// there is one: better than none. Such a page isn't saved, and counts as
/// old, so the next visit asks again.
async fn load(http: &HttpClient, appid: u32, file: Option<PathBuf>) -> Result<Cached, String> {
    let saved = match file.clone() {
        Some(file) => tokio::task::spawn_blocking(move || read_cache(&file))
            .await
            .ok()
            .flatten(),
        None => None,
    };
    let now = crate::played::now();
    if let Some(saved) = saved.as_ref().filter(|s| s.fresh(now)) {
        return Ok(saved.clone());
    }
    // Fetching again: the saved page is only a fallback now.
    let (news, screenshots) = tokio::join!(fetch_news(http, appid), fetch_screenshots(http, appid));
    for err in [news.as_ref().err(), screenshots.as_ref().err()].into_iter().flatten() {
        tracing::info!(appid, %err, "could not load part of the store page");
    }
    let complete = news.is_ok() && screenshots.is_ok();
    let cached = combine(news, screenshots, saved, now)?;
    if complete && let Some(file) = file {
        let json = serde_json::to_vec(&cached).expect("store page serializes");
        let _ = tokio::task::spawn_blocking(move || {
            write_file(&file, &json).inspect_err(|err| tracing::warn!(%err, "could not save store page"))
        })
        .await;
    }
    Ok(cached)
}

/// The page from what Steam answered, each part Steam didn't answer taken
/// from `saved`. Fresh only when Steam answered both.
fn combine(
    news: Result<Vec<NewsItem>, String>,
    screenshots: Result<Vec<Screenshot>, String>,
    saved: Option<Cached>,
    now: u64,
) -> Result<Cached, String> {
    let complete = news.is_ok() && screenshots.is_ok();
    let old = saved.map(|saved| saved.page).unwrap_or_default();
    let page = StorePage {
        news: news.ok().or(old.news),
        screenshots: screenshots.ok().or(old.screenshots),
    };
    if page.news.is_none() && page.screenshots.is_none() {
        return Err("Couldn't reach the Steam store. Open the game again to retry.".to_owned());
    }
    Ok(Cached {
        version: CACHE_VERSION,
        fetched: if complete { now } else { 0 },
        page,
    })
}

fn read_cache(file: &Path) -> Option<Cached> {
    let bytes = std::fs::read(file).ok()?;
    serde_json::from_slice::<Cached>(&bytes)
        .inspect_err(|err| tracing::info!(file = %file.display(), %err, "unreadable store page cache"))
        .ok()
        // Not even as a fallback: an older one may link to the wrong pages.
        .filter(|cached| cached.version == CACHE_VERSION)
}

/// Writes then renames, so a cut-off write never looks finished.
fn write_file(file: &Path, data: &[u8]) -> std::io::Result<()> {
    std::fs::create_dir_all(file.parent().expect("store file has a folder"))?;
    let partial = file.with_extension("part");
    std::fs::write(&partial, data)?;
    std::fs::rename(&partial, file)
}

/// The body of a GET, as long as it is under [`MAX_RESPONSE`]. `None` for a
/// 400 or 403: the events list answers 400 for an app without a developer
/// group, and `appdetails` 403 for some apps it doesn't list.
async fn get(http: &HttpClient, url: &str, query: &[(&str, &str)]) -> Result<Option<Vec<u8>>, String> {
    let response = tokio::time::timeout(TIMEOUT, http.get(url).query(query).send())
        .await
        .map_err(|_| format!("{url}: timed out"))?
        .map_err(|err| err.to_string())?;
    if matches!(response.status().as_u16(), 400 | 403) {
        return Ok(None);
    }
    let mut response = response.error_for_status().map_err(|err| err.to_string())?;
    let too_large = || format!("{url}: larger than {MAX_RESPONSE} bytes");
    if response.content_length().is_some_and(|len| len > MAX_RESPONSE as u64) {
        return Err(too_large());
    }
    // A chunk at a time, so a long body stops at the limit instead of being
    // held whole: the length a server sends can't be trusted, and a
    // compressed body has none.
    let read = async {
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|err| err.to_string())? {
            if body.len() + chunk.len() > MAX_RESPONSE {
                return Err(too_large());
            }
            body.extend_from_slice(&chunk);
        }
        Ok(Some(body))
    };
    tokio::time::timeout(TIMEOUT, read)
        .await
        .map_err(|_| format!("{url}: timed out"))?
}

async fn fetch_news(http: &HttpClient, appid: u32) -> Result<Vec<NewsItem>, String> {
    // A few spare, for hidden ones.
    let (id, count) = (appid.to_string(), (NEWS_COUNT + 3).to_string());
    let query = [
        ("appid", id.as_str()),
        // 0: the app's own developer group.
        ("clan_accountid", "0"),
        ("offset", "0"),
        ("count", count.as_str()),
        ("l", "english"),
    ];
    match get(http, EVENTS, &query).await? {
        Some(body) => parse_news(appid, &body),
        None => Ok(Vec::new()),
    }
}

async fn fetch_screenshots(http: &HttpClient, appid: u32) -> Result<Vec<Screenshot>, String> {
    let id = appid.to_string();
    match get(
        http,
        APP_DETAILS,
        &[("appids", id.as_str()), ("filters", "screenshots")],
    )
    .await?
    {
        Some(body) => parse_screenshots(appid, &body),
        None => Ok(Vec::new()),
    }
}

#[derive(Deserialize)]
struct EventsResponse {
    #[serde(default)]
    events: Vec<Event>,
}

/// One of a developer's events; an announcement has a body.
#[derive(Deserialize)]
struct Event {
    /// The event's id: the store links the post by it (`emgid`).
    gid: String,
    /// The developer group's SteamID (`emclan`).
    clan_steamid: String,
    #[serde(default)]
    hidden: u8,
    #[serde(default)]
    unlisted: u8,
    announcement_body: Option<Announcement>,
}

#[derive(Deserialize)]
struct Announcement {
    headline: String,
    /// BBCode.
    body: String,
    /// Unix seconds.
    posttime: u64,
    #[serde(default)]
    hidden: u8,
}

fn parse_news(appid: u32, body: &[u8]) -> Result<Vec<NewsItem>, String> {
    let response: EventsResponse = serde_json::from_slice(body).map_err(|err| format!("news: {err}"))?;
    // Both ids go into a URL; Steam's are decimal.
    let decimal = |id: &str| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit());
    Ok(response
        .events
        .into_iter()
        .filter(|event| event.hidden == 0 && event.unlisted == 0)
        .filter(|event| decimal(&event.gid) && decimal(&event.clan_steamid))
        .filter_map(|event| {
            let post = event.announcement_body.filter(|post| post.hidden == 0)?;
            Some(NewsItem {
                title: plain_text(&post.headline),
                date: post.posttime,
                excerpt: shorten(&plain_text(&post.body), EXCERPT_CHARS),
                url: format!(
                    "https://store.steampowered.com/news/app/{appid}?emclan={}&emgid={}",
                    event.clan_steamid, event.gid
                ),
            })
        })
        .take(NEWS_COUNT)
        .collect())
}

/// The screenshots in an `appdetails` answer. An app without a store page
/// answers `"success": false`, and one without screenshots leaves them out:
/// both have none.
fn parse_screenshots(appid: u32, body: &[u8]) -> Result<Vec<Screenshot>, String> {
    let response: serde_json::Value = serde_json::from_slice(body).map_err(|err| format!("appdetails: {err}"))?;
    let Some(shots) = response
        .get(appid.to_string())
        .and_then(|app| app.get("data"))
        .and_then(|data| data.get("screenshots"))
        .and_then(|shots| shots.as_array())
    else {
        return Ok(Vec::new());
    };
    Ok(shots
        .iter()
        .filter_map(|shot| {
            let source = |key: &str| shot.get(key)?.as_str().and_then(|url| source(appid, url));
            Some(Screenshot {
                thumbnail: source("path_thumbnail")?,
                full: source("path_full")?,
            })
        })
        .take(SCREENSHOT_COUNT)
        .collect())
}

/// The part of a store-assets URL after the app's folder, which
/// [`art::url`](crate::art::url) puts back on the CDN's address: newer
/// screenshots sit in a hash folder, and the `?t=` cache-buster is dropped.
fn source(appid: u32, url: &str) -> Option<String> {
    let folder = format!("/store_item_assets/steam/apps/{appid}/");
    let (_, rest) = url.split_once(&folder)?;
    let path = rest.split(['?', '#']).next()?;
    let safe = !path.is_empty()
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'-'))
        && !path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..");
    safe.then(|| path.to_owned())
}

/// BBCode tags that start a new block of text, so a space goes where they were.
const BLOCK_TAGS: &[&str] = &[
    "h1", "h2", "h3", "h4", "h5", "h6", "p", "br", "hr", "list", "olist", "*", "li", "ul", "ol", "table", "tr", "td",
    "th", "quote", "code", "div",
];
/// BBCode tags whose content isn't text: a picture's address, a video's id.
const SKIPPED_TAGS: &[&str] = &["img", "previewyoutube", "video", "dynamiclink", "carousel"];
/// BBCode tags that only style or link their text, which is kept.
const INLINE_TAGS: &[&str] = &[
    "b", "i", "u", "s", "strike", "url", "spoiler", "noparse", "em", "strong", "a", "span", "emoticon", "expand",
];

/// The text of an announcement written in Steam's BBCode (or, in older
/// posts, HTML): tags removed, pictures and videos left out, the common
/// entities decoded and every run of white space made one space.
fn plain_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len().min(4096));
    let mut rest = text;
    let mut closings = Closings::default();
    while let Some(at) = rest.find(['[', '<']) {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let close = if rest.starts_with('[') { ']' } else { '>' };
        // Tags are short; a lone bracket in the text isn't one. Searched as
        // bytes because 512 can land inside a character; `close` is ASCII,
        // so where it's found is always a char boundary.
        let window = &rest.as_bytes()[..rest.len().min(512)];
        let Some(end) = window.iter().position(|&b| b == close as u8) else {
            out.push_str(&rest[..1]);
            rest = &rest[1..];
            continue;
        };
        let inner = &rest[1..end];
        let name = tag_name(inner);
        let known = |tags: &[&str]| tags.iter().any(|t| t.eq_ignore_ascii_case(&name));
        if known(SKIPPED_TAGS) && !inner.starts_with('/') {
            out.push(' ');
            let closing = format!("{}/{}{close}", &rest[..1], name.to_ascii_lowercase());
            rest = &rest[end + 1..];
            // Leave out everything up to the closing tag, when there is one.
            // An HTML <img> is a void element, which has none.
            let void = close == '>' && name.eq_ignore_ascii_case("img");
            if !void && let Some(after) = closings.next(text, text.len() - rest.len(), closing) {
                rest = &text[after..];
            }
        } else if known(BLOCK_TAGS) {
            out.push(' ');
            rest = &rest[end + 1..];
        } else if known(INLINE_TAGS) || (close == '>' && is_html_tag(inner)) {
            rest = &rest[end + 1..];
        } else {
            out.push_str(&rest[..1]);
            rest = &rest[1..];
        }
    }
    out.push_str(rest);
    collapse_space(&drop_emoticons(&decode_entities(&out)))
}

/// Leaves out Steam emoticons, which are written `ːnameː` (with U+02D0, not
/// a colon) and would show as their names.
fn drop_emoticons(text: &str) -> String {
    const MARK: char = 'ː';
    if !text.contains(MARK) {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(MARK) {
        let after = &rest[start + MARK.len_utf8()..];
        let name_len = after
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(after.len());
        if name_len > 0 && after[name_len..].starts_with(MARK) {
            out.push_str(&rest[..start]);
            rest = &after[name_len + MARK.len_utf8()..];
        } else {
            out.push_str(&rest[..start + MARK.len_utf8()]);
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// `url` in `url=https://…`, `/url` and `img src="…"`.
fn tag_name(inner: &str) -> String {
    inner
        .trim_start_matches('/')
        .split(|c: char| c == '=' || c.is_whitespace() || c == '/')
        .next()
        .unwrap_or_default()
        .to_owned()
}

/// Whether `<inner>` looks like an HTML tag rather than "a <b" in prose.
fn is_html_tag(inner: &str) -> bool {
    let inner = inner.trim_start_matches('/');
    inner.starts_with('!') || inner.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
}

/// Where [`plain_text`] last found each closing tag, so that a post full of
/// tags that are never closed is searched once per tag, not once per use.
#[derive(Default)]
struct Closings(Vec<(String, Option<usize>)>);

impl Closings {
    /// The end of the first `closing` (lowercase) in `text` at or after
    /// `from`. Calls must not go back: `from` is never less than before.
    fn next(&mut self, text: &str, from: usize, closing: String) -> Option<usize> {
        let at = match self.0.iter_mut().find(|(c, _)| *c == closing) {
            // None left, or one still ahead.
            Some((_, at)) if at.is_none_or(|at| at >= from) => *at,
            Some((_, at)) => {
                *at = find_ignore_case(&text[from..], &closing).map(|i| from + i);
                *at
            }
            None => {
                let at = find_ignore_case(&text[from..], &closing).map(|i| from + i);
                self.0.push((closing.clone(), at));
                at
            }
        };
        Some(at? + closing.len())
    }
}

fn find_ignore_case(haystack: &str, needle: &str) -> Option<usize> {
    let needle = needle.as_bytes();
    haystack
        .as_bytes()
        .windows(needle.len())
        .position(|w| w.eq_ignore_ascii_case(needle))
}

fn decode_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_owned();
    }
    text.replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        // Last, so "&amp;lt;" becomes "&lt;" and not "<".
        .replace("&amp;", "&")
}

fn collapse_space(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `text` cut to at most `max` characters at a word break, with "…" when cut.
fn shorten(text: &str, max: usize) -> String {
    let Some((cut, _)) = text.char_indices().nth(max) else {
        return text.to_owned();
    };
    let head = &text[..cut];
    let head = head.rfind(' ').map_or(head, |space| &head[..space]);
    format!("{}…", head.trim_end_matches([',', ';', ':', ' ', '-']))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bbcode_becomes_plain_text() {
        // Shaped like Balatro's (2379780) announcements.
        let post = "[h1]Deckbuilders Fest![/h1][p][/p][p]Enjoy 20% off. Don&#39;t miss it.[/p][p]\
            [img src=\"{STEAM_CLAN_IMAGE}/44150325/d899.jpg\"][/img][dynamiclink href=\"https://store.steampowered.com/app/2379780/\"][/dynamiclink][/p]\
            [list][*]New [b]Jokers[/b][*][url=https://example.com]A link[/url][/list]";
        assert_eq!(
            plain_text(post),
            "Deckbuilders Fest! Enjoy 20% off. Don't miss it. New Jokers A link"
        );
    }

    #[test]
    fn older_image_tags_and_videos_are_left_out() {
        assert_eq!(
            plain_text("Look [img]{STEAM_CLAN_IMAGE}/1/a.png[/img] here [previewyoutube=abc;full][/previewyoutube]."),
            "Look here ."
        );
    }

    #[test]
    fn html_posts_become_plain_text() {
        assert_eq!(
            plain_text("<p class=\"x\">The <em>1.1</em> update &amp; more</p><img src=\"a.jpg\" />"),
            "The 1.1 update & more"
        );
    }

    #[test]
    fn unclosed_tags_are_searched_once() {
        // HTML <img> is void: the text after it stays.
        assert_eq!(
            plain_text("<img src=\"a.jpg\">Hello<img src=\"b.jpg\"> world"),
            "Hello world"
        );
        // A BBCode one never closed leaves out nothing after it.
        assert_eq!(plain_text("[img]a [img]b [b]c[/b]"), "a b c");
        // Closed ones further on are still found, after an unclosed one.
        assert_eq!(plain_text("[video]x[img]a[/img] y [img]b[/img] z"), "x y z");
        let mut closings = Closings::default();
        let text = "a[/img]b[/IMG]";
        assert_eq!(closings.next(text, 0, "[/img]".into()), Some(7));
        assert_eq!(closings.next(text, 1, "[/img]".into()), Some(7));
        assert_eq!(closings.next(text, 2, "[/img]".into()), Some(14));
        assert_eq!(closings.next(text, 8, "[/img]".into()), Some(14));
        assert_eq!(closings.next(text, 14, "[/img]".into()), None);
        assert_eq!(closings.next(text, 14, "[/video]".into()), None);
    }

    #[test]
    fn a_part_steam_does_not_answer_comes_from_the_saved_page() {
        let shots = vec![Screenshot {
            thumbnail: "a".into(),
            full: "b".into(),
        }];
        const NOW: u64 = 1_800_000_000;
        let failed = || Err::<Vec<NewsItem>, _>("down".to_owned());
        // First visit: the screenshots show though the news didn't load,
        // and the page is old so the next visit asks again.
        let first = combine(failed(), Ok(shots.clone()), None, NOW).unwrap();
        assert_eq!(first.page.news, None);
        assert_eq!(first.page.screenshots.as_ref(), Some(&shots));
        assert!(!first.fresh(NOW));
        // With a saved page, its news stands in.
        let saved = Cached {
            version: CACHE_VERSION,
            fetched: 1,
            page: StorePage {
                news: Some(Vec::new()),
                screenshots: None,
            },
        };
        let later = combine(failed(), Ok(shots.clone()), Some(saved), NOW).unwrap();
        assert_eq!(later.page.news, Some(Vec::new()));
        // Both answered: fresh.
        assert!(combine(Ok(Vec::new()), Ok(shots), None, NOW).unwrap().fresh(NOW));
        // Neither, and nothing saved: an error to show.
        assert!(combine(failed(), Err("down".into()), None, NOW).is_err());
    }

    #[test]
    fn brackets_in_prose_stay() {
        assert_eq!(
            plain_text("[beta] Release 0.11.3 for 1 < 2"),
            "[beta] Release 0.11.3 for 1 < 2"
        );
        assert_eq!(plain_text("Fixed [x"), "Fixed [x");
        assert_eq!(plain_text("&amp;lt;"), "&lt;");
    }

    #[test]
    fn lone_bracket_before_a_long_run_of_emoji() {
        // A `[` with no `]` in reach used to cut the text at byte 512,
        // which here falls inside a 4-byte emoji.
        let post = format!("[{}", "🥈".repeat(200));
        assert_eq!(plain_text(&post), post);
    }

    #[test]
    fn emoticons_are_left_out() {
        assert_eq!(plain_text("Heya Scouts! ːPEAKsaluteː We're"), "Heya Scouts! We're");
        assert_eq!(plain_text("ːaː ː bː ːː"), "ː bː ːː");
    }

    #[test]
    fn excerpts_end_at_a_word() {
        assert_eq!(shorten("short", 10), "short");
        assert_eq!(shorten("one two three four", 10), "one two…");
        assert_eq!(shorten("one, two three", 5), "one…");
        assert_eq!(shorten("ééééé", 3), "ééé…");
    }

    #[test]
    fn news_from_the_events_list() {
        // Shaped like Balatro's (2379780), trimmed.
        let body = br#"{"success":1,"events":[
            {"gid":"668364177007446794","clan_steamid":"103582791473671733","event_name":"Fest",
             "event_type":20,"hidden":0,"unlisted":0,"published":1,"rtime32_start_time":1777992900,
             "announcement_body":{"gid":"668364177007446795","clanid":"44150325","headline":"Fest &amp; Figures",
              "body":"[h1]Deckbuilders Fest![/h1][p]Enjoy 20% off.[/p]","posttime":1777992932,"hidden":0}},
            {"gid":"1","clan_steamid":"103582791473671733","hidden":1,
             "announcement_body":{"headline":"hidden","body":"","posttime":1}},
            {"gid":"2","clan_steamid":"103582791473671733","hidden":0},
            {"gid":"../3","clan_steamid":"103582791473671733",
             "announcement_body":{"headline":"bad id","body":"","posttime":1}}
        ]}"#;
        assert_eq!(
            parse_news(2379780, body).unwrap(),
            [NewsItem {
                title: "Fest & Figures".into(),
                date: 1777992932,
                excerpt: "Deckbuilders Fest! Enjoy 20% off.".into(),
                url:
                    "https://store.steampowered.com/news/app/2379780?emclan=103582791473671733&emgid=668364177007446794"
                        .into(),
            }]
        );
    }

    #[test]
    fn screenshots_from_the_store() {
        let body = br#"{"2379780":{"success":true,"data":{"screenshots":[
            {"id":0,"path_thumbnail":"https:\/\/shared.akamai.steamstatic.com\/store_item_assets\/steam\/apps\/2379780\/9620\/ss_a.600x338.jpg?t=1","path_full":"https:\/\/shared.akamai.steamstatic.com\/store_item_assets\/steam\/apps\/2379780\/9620\/ss_a.1920x1080.jpg?t=1"},
            {"id":1,"path_thumbnail":"https:\/\/elsewhere.example\/ss_b.jpg","path_full":"https:\/\/elsewhere.example\/ss_b.jpg"}
        ]}}}"#;
        assert_eq!(
            parse_screenshots(2379780, body).unwrap(),
            [Screenshot {
                thumbnail: "9620/ss_a.600x338.jpg".into(),
                full: "9620/ss_a.1920x1080.jpg".into(),
            }]
        );
        assert_eq!(parse_screenshots(1, br#"{"1":{"success":false}}"#).unwrap(), []);
        // With a filter that matches nothing, Steam sends `"data": []`.
        assert_eq!(
            parse_screenshots(1, br#"{"1":{"success":true,"data":[]}}"#).unwrap(),
            []
        );
    }

    #[test]
    fn sources_stay_inside_the_app_folder() {
        let base = "https://cdn/store_item_assets/steam/apps/7/";
        assert_eq!(source(7, &format!("{base}ss_a.jpg?t=1")).as_deref(), Some("ss_a.jpg"));
        assert_eq!(source(7, &format!("{base}../8/ss_a.jpg")), None);
        assert_eq!(source(7, &format!("{base}a//b.jpg")), None);
        assert_eq!(source(7, "https://cdn/store_item_assets/steam/apps/8/ss_a.jpg"), None);
    }

    /// Endless Sky (404410) has both, and is free.
    /// `cargo test -p steam-core --lib store -- --ignored`
    #[tokio::test]
    #[ignore = "talks to Steam's web API and store"]
    async fn loads_a_live_store_page() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("404410.json");
        let http = HttpClient::new();
        let cached = load(&http, 404410, Some(file.clone())).await.unwrap();
        let page = &cached.page;
        let (news, screenshots) = (page.news.as_ref().unwrap(), page.screenshots.as_ref().unwrap());
        assert!(!news.is_empty() && news.len() <= NEWS_COUNT);
        for item in news {
            assert!(!item.title.is_empty() && item.date > 0);
            assert!(
                item.url.contains("?emclan=1") && item.url.contains("&emgid="),
                "{}",
                item.url
            );
            assert!(
                !item.excerpt.contains('[') || !item.excerpt.contains("[/"),
                "{}",
                item.excerpt
            );
        }
        assert!(!screenshots.is_empty() && screenshots.len() <= SCREENSHOT_COUNT);
        let thumbnail = &screenshots[0].thumbnail;
        let shot = crate::art::url(404410, crate::art::ArtKind::screenshot(0, false, thumbnail), thumbnail);
        let response = http.get(&shot).send().await.unwrap();
        assert!(response.status().is_success(), "{shot}: {}", response.status());
        // Saved, so the next visit reads the disk.
        assert_eq!(read_cache(&file).unwrap().page, *page);
        // An app the store doesn't know has neither, and that isn't an error.
        let none = load(&http, 1, None).await.unwrap();
        assert_eq!(none.page.news, Some(Vec::new()));
        assert_eq!(none.page.screenshots, Some(Vec::new()));
    }

    #[test]
    fn cache_round_trip_and_age() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("store").join("7.json");
        let cached = Cached {
            version: CACHE_VERSION,
            fetched: 1000,
            page: StorePage {
                news: Some(Vec::new()),
                screenshots: Some(vec![Screenshot {
                    thumbnail: "a".into(),
                    full: "b".into(),
                }]),
            },
        };
        write_file(&file, &serde_json::to_vec(&cached).unwrap()).unwrap();
        let read = read_cache(&file).unwrap();
        assert_eq!(read.page, cached.page);
        assert!(read.fresh(1000 + MAX_AGE.as_secs() - 1));
        assert!(!read.fresh(1000 + MAX_AGE.as_secs()));
        // A file from version 1, which had no version, is fetched again.
        std::fs::write(&file, br#"{"fetched":1000,"page":{"news":[],"screenshots":[]}}"#).unwrap();
        assert!(read_cache(&file).is_none());
    }
}
