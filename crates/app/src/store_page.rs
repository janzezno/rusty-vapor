//! A game's news and screenshots on its page, and the screenshot viewer.

use iced::widget::{button, column, container, image, row, space, stack, text};
use iced::{Center, ContentFit, Element, Fill};
use steam_core::art::ArtKind;
use steam_core::store::{Screenshot, StorePage};

use crate::context_menu::context_menu;
use crate::library::note;
use crate::ui::{ago, caps, hint, icon, icon_button};
use crate::{App, Message, icons, theme};

/// A thumbnail's size on the page: 16:9, like the store's.
const THUMB_WIDTH: f32 = 192.0;
const THUMB_HEIGHT: f32 = 108.0;
/// Room the viewer leaves around itself, and takes for its top line.
const VIEWER_MARGIN: f32 = 48.0;
const VIEWER_BAR: f32 = 40.0;

/// The picture of the screenshot at `index`: its thumbnail, or the full one.
pub(crate) fn shot(appid: u32, index: usize, screenshot: &Screenshot, full: bool) -> (u32, ArtKind) {
    // The store sends at most a dozen; see `steam_core::store`.
    let index = u8::try_from(index).unwrap_or(u8::MAX);
    let source = if full { &screenshot.full } else { &screenshot.thumbnail };
    (appid, ArtKind::screenshot(index, full, source))
}

impl App {
    /// The game's page from the store, once it has loaded.
    fn store_page(&self, appid: u32) -> Option<&StorePage> {
        self.store_pages.get(&appid)?.as_deref().ok()
    }

    /// The game's screenshots, once loaded; none until then.
    pub(crate) fn screenshots(&self, appid: u32) -> &[Screenshot] {
        self.store_page(appid)
            .and_then(|page| page.screenshots.as_deref())
            .unwrap_or_default()
    }

    /// The picture of the screenshot at `index`, if the page has one there.
    fn shot_at(&self, appid: u32, index: usize, full: bool) -> Option<(u32, ArtKind)> {
        Some(shot(appid, index, self.screenshots(appid).get(index)?, full))
    }

    /// The pictures the store part of a game's page draws: every thumbnail,
    /// and the screenshot the viewer shows.
    pub(crate) fn store_art(&self, appid: u32) -> Vec<(u32, ArtKind)> {
        let mut keys: Vec<_> = self
            .screenshots(appid)
            .iter()
            .enumerate()
            .map(|(i, screenshot)| shot(appid, i, screenshot, false))
            .collect();
        if let Some((shown, index)) = self.screenshot
            && shown == appid
        {
            keys.extend(self.shot_at(appid, index, true));
        }
        keys
    }

    /// The source of a screenshot picture, from the store page. `None` when
    /// the page no longer has that picture there.
    pub(crate) fn shot_source(&self, appid: u32, kind: ArtKind) -> Option<String> {
        let ArtKind::Screenshot { index, full, .. } = kind else {
            return None;
        };
        let screenshot = self.screenshots(appid).get(usize::from(index))?;
        (shot(appid, index.into(), screenshot, full).1 == kind)
            .then(|| if full { &screenshot.full } else { &screenshot.thumbnail }.clone())
    }

    /// The developer's latest announcements, each opening in the browser.
    pub(crate) fn news_view(&self, appid: u32) -> Element<'_, Message> {
        let mut items = column![header(icons::NEWS, "News")].spacing(6);
        match self
            .store_pages
            .get(&appid)
            .map(|page| page.as_ref().map(|page| &page.news))
        {
            None => items = items.push(note("Loading news…")),
            Some(Err(error)) => items = items.push(note(error)),
            Some(Ok(None)) => items = items.push(note("Couldn't load the news. Open the game again to retry.")),
            Some(Ok(Some(news))) if news.is_empty() => {
                items = items.push(note("The developer hasn't posted any announcements."));
            }
            Some(Ok(Some(news))) => {
                let now = steam_core::played::now();
                for (n, item) in news.iter().enumerate() {
                    let mut lines = column![
                        row![
                            text(&item.title).size(theme::BODY_SIZE).font(theme::MEDIUM).width(Fill),
                            icon(icons::EXTERNAL_LINK, 14).style(theme::faint),
                        ]
                        .spacing(10)
                        .align_y(Center),
                        text(ago(now, item.date)).size(12).style(theme::faint),
                    ]
                    .spacing(4);
                    if !item.excerpt.is_empty() {
                        lines = lines.push(text(&item.excerpt).size(theme::META).style(theme::muted));
                    }
                    let line = hint(
                        button(lines)
                            .width(Fill)
                            .padding([10, 10])
                            .style(theme::card_row)
                            .on_press(Message::OpenLink(item.url.clone())),
                        "Read it on the Steam store",
                    );
                    items = items.push(context_menu(n as u64, line, || crate::menus::news(&item.url)));
                }
            }
        }
        container(items).padding(16).width(Fill).style(theme::card).into()
    }

    /// The store page's screenshots as thumbnails; one opens the viewer.
    pub(crate) fn screenshots_view(&self, appid: u32) -> Element<'_, Message> {
        let mut items = column![header(icons::IMAGE, "Screenshots")].spacing(12);
        match self
            .store_pages
            .get(&appid)
            .map(|page| page.as_ref().map(|page| &page.screenshots))
        {
            None => items = items.push(note("Loading screenshots…")),
            Some(Err(error)) => items = items.push(note(error)),
            Some(Ok(None)) => {
                items = items.push(note("Couldn't load the screenshots. Open the game again to retry."));
            }
            Some(Ok(Some(screenshots))) if screenshots.is_empty() => {
                items = items.push(note("The store page has no screenshots."));
            }
            Some(Ok(Some(screenshots))) => {
                let thumbs = screenshots.iter().enumerate().map(|(index, screenshot)| {
                    let picture: Element<'_, Message> = match self.art.get(&shot(appid, index, screenshot, false)) {
                        Some(handle) => image(handle)
                            .width(THUMB_WIDTH)
                            .height(THUMB_HEIGHT)
                            .content_fit(ContentFit::Cover)
                            .border_radius(theme::RADIUS)
                            .into(),
                        None => space().width(THUMB_WIDTH).height(THUMB_HEIGHT).into(),
                    };
                    let thumb = button(container(picture).style(theme::tile(theme::RAISED_HOVER)))
                        .padding(2)
                        .style(theme::thumbnail)
                        .on_press(Message::ShowScreenshot(Some((appid, index))));
                    context_menu(shot_key(appid, index), thumb, move || {
                        self.screenshot_menu(appid, index, false)
                    })
                });
                items = items.push(row(thumbs).spacing(8).wrap().vertical_spacing(8));
            }
        }
        container(items).padding(16).width(Fill).style(theme::card).into()
    }

    /// The open screenshot, as large as the window allows, with the
    /// thumbnail standing in until the full picture is decoded.
    pub(crate) fn screenshot_viewer(&self, appid: u32, index: usize) -> Element<'_, Message> {
        let count = self.screenshots(appid).len();
        // 16:9 inside the window, less the margin and the top line.
        let room_w = (self.window_size.width - 2.0 * VIEWER_MARGIN).max(320.0);
        let room_h = (self.window_size.height - 2.0 * VIEWER_MARGIN - VIEWER_BAR).max(180.0);
        let (width, height) = if room_w * 9.0 <= room_h * 16.0 {
            (room_w, room_w * 9.0 / 16.0)
        } else {
            (room_h * 16.0 / 9.0, room_h)
        };
        let picture = |full| -> Option<Element<'_, Message>> {
            self.art.get(&self.shot_at(appid, index, full)?).map(|handle| {
                image(handle)
                    .width(width)
                    .height(height)
                    .content_fit(ContentFit::Contain)
                    .border_radius(theme::RADIUS)
                    .into()
            })
        };
        // The full picture draws as nothing while it decodes, so the
        // thumbnail under it shows through.
        let pictures = stack![space().width(width).height(height)]
            .extend(picture(false))
            .extend(picture(true));

        let step = |code, tip, to: Option<usize>| {
            icon_button(code, tip, to.map(|i| Message::ShowScreenshot(Some((appid, i)))))
        };
        let bar = row![
            step(icons::CHEVRON_LEFT, "Previous", index.checked_sub(1)),
            text(format!("{} of {count}", index + 1))
                .size(theme::META)
                .style(theme::muted),
            step(icons::CHEVRON_RIGHT, "Next", Some(index + 1).filter(|&i| i < count)),
            space().width(Fill),
            icon_button(icons::X, "Close", Some(Message::ShowScreenshot(None))),
        ]
        .spacing(8)
        .align_y(Center)
        .height(VIEWER_BAR);

        let pictures = context_menu(shot_key(appid, index), pictures, move || {
            self.screenshot_menu(appid, index, true)
        });
        container(column![bar, pictures].spacing(0))
            .padding([4, 12])
            .width(width + 24.0)
            .style(theme::card)
            .into()
    }
}

/// A screenshot's [`context_menu`] key: the game and its place.
fn shot_key(appid: u32, index: usize) -> u64 {
    (u64::from(appid) << 32) | index as u64
}

fn header<'a>(code: char, title: &'a str) -> Element<'a, Message> {
    row![icon(code, 16).style(theme::muted), caps(title)]
        .spacing(8)
        .align_y(Center)
        .into()
}
