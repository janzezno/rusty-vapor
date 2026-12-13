//! The library as a grid of covers, with the games played last, a shelf of
//! favourites and a shelf of installed games above it.

use std::borrow::Cow;
use std::ops::Range;

use iced::widget::{
    button, column, container, image, mouse_area, progress_bar, row, rule, scrollable, space, stack, text,
};
use iced::{Center, Color, ContentFit, Element, Fill};
use steam_core::art::ArtKind;
use steam_core::depots::Platform;
use steam_core::games::GameState;
use steam_core::installer::InstallState;
use steam_core::{AppKind, OwnedApp};

use crate::context_menu::context_menu;
use crate::library::{RowState, SCROLLBAR, Show, Spot, demo_of, list_id, note, small};
use crate::ui::{ago, caps, icon_button, icon_label, seeded_color};
use crate::{App, Message, icons, theme};

/// Space between covers, across and down.
const GAP: f32 = 20.0;
/// The cover width the grid aims for; the real width stretches to fill the row.
const TARGET_WIDTH: f32 = 190.0;
/// Height of a section heading.
const HEADING: f32 = 36.0;
/// Space between a cover and its title.
const TITLE_GAP: f32 = 8.0;
/// Two lines of title; a longer one is cut there.
const TITLE_LINES: f32 = 34.0;
/// What a card adds under its cover.
const CAPTION: f32 = TITLE_GAP + TITLE_LINES;
/// Covers on the shelf: one size at every window width, smaller than the grid's.
const SHELF_WIDTH: f32 = 140.0;
const SHELF_HEIGHT: f32 = 210.0;
/// Fewer installed games than this get no shelf: the "Installed" chip
/// shows them without a half-empty row.
const MIN_SHELF: usize = 4;
/// Space between the shelf and the line under it.
const SHELF_GAP: f32 = 20.0;
/// The line under the shelf.
const DIVIDER: f32 = 1.0;
/// Between two shelves on one line: a gap, a line and a gap.
const BESIDE: f32 = GAP + DIVIDER + GAP;
/// The fade under the pinned "All games" heading.
const PINNED_FADE: f32 = 12.0;
/// Extra rows built above and below the viewport.
const OVERSCAN: usize = 1;
/// The widest the big "Recently played" card gets; it is as tall as a
/// shelf cover with its title. It narrows, down to `HERO_MIN_WIDTH`, to make
/// room for covers beside it.
const HERO_WIDTH: f32 = 600.0;
const HERO_MIN_WIDTH: f32 = 440.0;
/// Covers after the big card, at most.
const MAX_RECENT_COVERS: usize = 6;
/// The logo on the big card, at most this tall and this share of its width.
const HERO_LOGO: f32 = 72.0;
const HERO_LOGO_SHARE: f32 = 0.55;
/// The big card's Play (or Install) button.
const HERO_ACTION: f32 = 150.0;

/// How many covers fit across, and how big each is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Metrics {
    pub cols: usize,
    pub width: f32,
    /// Of the cover; the title goes under it.
    pub height: f32,
}

impl Metrics {
    /// For a scrollable `viewport_width` wide.
    pub fn new(viewport_width: f32) -> Self {
        let available = (viewport_width - SCROLLBAR).max(TARGET_WIDTH);
        let cols = (((available + GAP) / (TARGET_WIDTH + GAP)).round() as usize).max(1);
        let width = ((available - GAP * (cols - 1) as f32) / cols as f32).floor();
        Metrics {
            cols,
            width,
            height: (width * 1.5).floor(),
        }
    }

    /// A row of cards, titles included, and the gap under it.
    fn row_height(&self) -> f32 {
        self.height + CAPTION + GAP
    }
}

/// How many shelf covers fit in a scrollable `viewport_width` wide.
fn shelf_fits(viewport_width: f32) -> usize {
    let available = viewport_width - SCROLLBAR;
    (((available + GAP) / (SHELF_WIDTH + GAP)).floor() as usize).max(1)
}

/// How wide a shelf of `n` covers is.
fn shelf_width(n: usize) -> f32 {
    n as f32 * SHELF_WIDTH + n.saturating_sub(1) as f32 * GAP
}

/// Whether a shelf of `n` covers fits beside a line of shelves `used` wide,
/// in a scrollable `viewport_width` wide. Only a whole shelf moves up: one
/// cut short to fit would hide games that its own line would show.
fn fits_beside(viewport_width: f32, used: Option<f32>, n: usize) -> bool {
    used.is_some_and(|used| n > 0 && used + BESIDE + shelf_width(n) <= viewport_width - SCROLLBAR)
}

/// How wide the big "Recently played" card is, and how many of `others`
/// played before it fit after it as covers, in a scrollable `viewport_width`
/// wide.
fn recent_fits(viewport_width: f32, others: usize) -> (f32, usize) {
    let available = (viewport_width - SCROLLBAR).max(SHELF_WIDTH);
    let step = GAP + SHELF_WIDTH;
    let covers = ((available - HERO_MIN_WIDTH).max(0.0) / step).floor() as usize;
    let covers = covers.min(others).min(MAX_RECENT_COVERS);
    let hero = (available - covers as f32 * step).min(HERO_WIDTH).floor();
    (hero, covers)
}

/// The games played last, as indices into the library.
pub struct Recent {
    /// The one played last, on the big card.
    pub hero: usize,
    pub hero_width: f32,
    /// The ones before it, newest first.
    pub covers: Vec<usize>,
}

impl Recent {
    /// How wide the row is, big card and covers.
    fn width(&self) -> f32 {
        self.hero_width + self.covers.len() as f32 * (GAP + SHELF_WIDTH)
    }
}

/// What is on screen in the grid, apart from the rows themselves.
pub struct Layout {
    pub metrics: Metrics,
    /// Games played last; `None` when nothing shown was ever started here.
    pub recent: Option<Recent>,
    /// Favourites on their shelf, as indices into the library. They stay in
    /// the grid below too.
    pub favourites: Vec<usize>,
    /// How many shown games are favourites, on the shelf or not.
    pub favourite_count: usize,
    /// Installed games on the shelf, as indices into the library.
    pub shelf: Vec<usize>,
    /// How many shown games are installed, on the shelf or not.
    pub installed: usize,
    /// The favourites shelf shares the "Recently played" line, since it
    /// fits whole in the room left there.
    pub favourites_beside: bool,
    /// The installed shelf shares the line above it, for the same reason.
    pub shelf_beside: bool,
}

impl Layout {
    /// Where the first row of the main grid starts, in the scrollable.
    fn grid_top(&self) -> f32 {
        let section = HEADING + SHELF_HEIGHT + CAPTION + SHELF_GAP + DIVIDER;
        let lines = usize::from(self.recent.is_some())
            + usize::from(!self.favourites.is_empty() && !self.favourites_beside)
            + usize::from(!self.shelf.is_empty() && !self.shelf_beside);
        lines as f32 * section + HEADING
    }
}

impl App {
    pub(crate) fn grid_layout(&self) -> Layout {
        let metrics = Metrics::new(self.viewport_width);
        // The shelf is for browsing; a search or a filter has its own results,
        // and with installed games sorted first the grid already opens on them.
        let plain = self.filter.trim().is_empty()
            && self.show == Show::All
            && self.sort != crate::library::Sort::InstalledFirst;
        let Some(apps) = self.library.as_deref().filter(|_| plain) else {
            return Layout {
                metrics,
                recent: None,
                favourites: Vec::new(),
                favourite_count: 0,
                shelf: Vec::new(),
                installed: 0,
                favourites_beside: false,
                shelf_beside: false,
            };
        };

        let mut played: Vec<(u64, usize)> = self
            .visible
            .iter()
            .filter_map(|&i| Some((*self.last_played.get(&apps[i].appid)?, i)))
            .collect();
        played.sort_unstable_by(|a, b| b.cmp(a));
        let (hero_width, fit) = recent_fits(self.viewport_width, played.len().saturating_sub(1));
        let recent = played.split_first().map(|(&(_, hero), rest)| Recent {
            hero,
            hero_width,
            covers: rest.iter().take(fit).map(|&(_, i)| i).collect(),
        });

        // A favourite is on its shelf even when it was played last: that
        // shelf is the one place to find them all.
        let favourite: Vec<usize> = self
            .visible
            .iter()
            .copied()
            .filter(|&i| self.favourites.contains(&apps[i].appid))
            .collect();
        let favourite_count = favourite.len();
        // How wide the line the next shelf could join already is.
        let mut used = recent.as_ref().map(Recent::width);
        let favourites_beside = fits_beside(self.viewport_width, used, favourite_count);
        let favourites: Vec<usize> = if favourites_beside {
            favourite
        } else {
            favourite.into_iter().take(shelf_fits(self.viewport_width)).collect()
        };
        if favourites_beside {
            used = used.map(|used| used + BESIDE + shelf_width(favourite_count));
        } else if !favourites.is_empty() {
            used = Some(shelf_width(favourites.len()));
        }

        // A game in the recent row or on the favourites shelf isn't shown
        // again on the installed shelf.
        let in_recent =
            |i: &usize| favourites.contains(i) || recent.as_ref().is_some_and(|r| r.hero == *i || r.covers.contains(i));
        let installed: Vec<usize> = self
            .visible
            .iter()
            .copied()
            .filter(|&i| self.installed.contains(&apps[i].appid))
            .collect();
        let count = installed.len();
        let rest: Vec<usize> = installed.into_iter().filter(|i| !in_recent(i)).collect();
        let shelf_beside = rest.len() >= MIN_SHELF && fits_beside(self.viewport_width, used, rest.len());
        let shelf = if shelf_beside {
            rest
        } else if rest.len() >= MIN_SHELF {
            rest.into_iter().take(shelf_fits(self.viewport_width)).collect()
        } else {
            Vec::new()
        };
        Layout {
            metrics,
            recent,
            favourites,
            favourite_count,
            shelf,
            installed: count,
            favourites_beside,
            shelf_beside,
        }
    }

    /// The rows of the main grid to build: those in view, and one more on
    /// each side.
    pub(crate) fn grid_rows(&self, layout: &Layout) -> Range<usize> {
        let rows = self.visible.len().div_ceil(layout.metrics.cols);
        let row_height = layout.metrics.row_height();
        let first = (((self.scroll_y - layout.grid_top()).max(0.0) / row_height) as usize)
            .saturating_sub(OVERSCAN)
            .min(rows);
        let shown = (self.viewport_height / row_height).ceil() as usize + 1 + 2 * OVERSCAN;
        first..(first + shown).min(rows)
    }

    pub(crate) fn grid<'a>(&'a self, apps: &'a [OwnedApp]) -> Element<'a, Message> {
        let layout = self.grid_layout();
        let Metrics { cols, width, height } = layout.metrics;
        let row_height = layout.metrics.row_height();
        let rows = self.grid_rows(&layout);
        let total_rows = self.visible.len().div_ceil(cols);

        let card = |i: usize, spot: Spot, width: f32, height: f32| {
            let app = &apps[i];
            let id = app.appid;
            context_menu(
                u64::from(id),
                card(app, demo_of(apps, app), width, height, &self.row_state(id, spot)),
                move || self.game_menu(id, false),
            )
        };

        // The shelves, a line each, or side by side where one fits whole
        // beside the one before it.
        let mut lines: Vec<Vec<(Element<'a, Message>, Option<f32>)>> = Vec::new();
        let mut place = |section, width, beside: bool| match lines.last_mut() {
            Some(line) if beside => line.push((section, Some(width))),
            _ => lines.push(vec![(section, Some(width))]),
        };
        let see_all = |label: &str, count: usize, shown: usize, show: Show| {
            let mut title = row![caps(label), space().width(Fill)].align_y(Center);
            if count > shown {
                title = title.push(
                    button(text(format!("See all {count}")).size(theme::META))
                        .padding([4, 10])
                        .style(theme::ghost)
                        .on_press(Message::SetShow(show)),
                );
            }
            title
        };
        if let Some(recent) = &layout.recent {
            let hero = &apps[recent.hero];
            let hero_id = hero.appid;
            let big = context_menu(
                u64::from(hero_id),
                hero_card(
                    hero,
                    self.last_played.get(&hero_id).copied(),
                    recent.hero_width,
                    &self.row_state(hero_id, Spot::Recent),
                ),
                move || self.game_menu(hero_id, false),
            );
            let covers = recent
                .covers
                .iter()
                .map(|&i| card(i, Spot::Recent, SHELF_WIDTH, SHELF_HEIGHT));
            let title = row![caps("Recently played")];
            place(shelf(title, row![big].extend(covers)), recent.width(), false);
        }
        if !layout.favourites.is_empty() {
            let title = see_all(
                "Favourites",
                layout.favourite_count,
                layout.favourites.len(),
                Show::Favourites,
            );
            let covers = layout
                .favourites
                .iter()
                .map(|&i| card(i, Spot::Favourites, SHELF_WIDTH, SHELF_HEIGHT));
            let width = shelf_width(layout.favourites.len());
            place(shelf(title, row(covers)), width, layout.favourites_beside);
        }
        if !layout.shelf.is_empty() {
            let title = see_all("Installed", layout.installed, layout.shelf.len(), Show::Installed);
            let covers = layout
                .shelf
                .iter()
                .map(|&i| card(i, Spot::Shelf, SHELF_WIDTH, SHELF_HEIGHT));
            let width = shelf_width(layout.shelf.len());
            place(shelf(title, row(covers)), width, layout.shelf_beside);
        }

        let mut content = column![].width(Fill).padding(iced::Padding::default().right(SCROLLBAR));
        for mut line in lines {
            // A shelf alone on its line spans it, so "See all" sits at the
            // page's edge; side by side, each is as wide as its covers.
            if let [only] = line.as_mut_slice() {
                only.1 = None;
            }
            let mut sections = row![].spacing(GAP).height(Fill);
            for (n, (section, width)) in line.into_iter().enumerate() {
                if n > 0 {
                    sections = sections.push(rule::vertical(DIVIDER));
                }
                sections = sections.push(container(section).width(width.map_or(Fill, iced::Length::Fixed)));
            }
            content = content
                .push(container(sections).height(HEADING + SHELF_HEIGHT + CAPTION))
                .push(space().height(SHELF_GAP))
                .push(rule::horizontal(DIVIDER));
        }
        let all_games = format!("All games · {}", self.visible.len());
        // Once the heading has scrolled up to the top, a copy stays there
        // while the covers go under it.
        let pinned = (self.scroll_y > layout.grid_top() - HEADING).then(|| {
            mouse_area(
                container(heading(&all_games))
                    .width(Fill)
                    .padding(iced::Padding::default().bottom(PINNED_FADE))
                    .style(theme::pinned_heading),
            )
            // Keeps the pointer off the covers under it, but not the wheel.
            .interaction(iced::mouse::Interaction::Idle)
            .on_scroll(Message::ScrollLibrary)
            .into()
        });
        content = content
            .push(heading(&all_games))
            .push(space().height(rows.start as f32 * row_height));
        for r in rows.clone() {
            let cards = self.visible[r * cols..((r + 1) * cols).min(self.visible.len())]
                .iter()
                .map(|&i| card(i, Spot::Grid, width, height));
            content = content.push(container(row(cards).spacing(GAP)).height(row_height));
        }
        content = content.push(space().height((total_rows - rows.end) as f32 * row_height));

        let grid = scrollable(content)
            .id(list_id())
            .on_scroll(Message::Scrolled)
            .height(Fill);
        self.framed(grid.into(), pinned)
    }
}

fn heading<'a>(label: &str) -> Element<'a, Message> {
    container(caps(label)).height(HEADING).align_y(Center).into()
}

/// A shelf: its title line over its covers.
fn shelf<'a>(title: iced::widget::Row<'a, Message>, covers: iced::widget::Row<'a, Message>) -> Element<'a, Message> {
    column![
        container(title.width(Fill)).height(HEADING).align_y(Center),
        covers.spacing(GAP).height(SHELF_HEIGHT + CAPTION),
    ]
    .into()
}

/// One game: its cover, with its state on top and the main action on hover,
/// and its title underneath.
fn card<'a>(
    app: &'a OwnedApp,
    demo_of: Option<&'a OwnedApp>,
    width: f32,
    height: f32,
    state: &RowState<'a>,
) -> Element<'a, Message> {
    let installed = crate::library::is_installed(state.install);
    let working = matches!(
        state.install,
        Some(
            InstallState::Queued
                | InstallState::Preparing
                | InstallState::Verifying { .. }
                | InstallState::Downloading { .. }
        )
    );
    let opacity = if installed || state.hovered { 1.0_f32 } else { 0.8 };

    let art = |kind| state.art.get(&(app.appid, kind));
    let cover: Element<'a, Message> = match (art(ArtKind::Cover), art(ArtKind::Hero)) {
        (Some(handle), _) => image(handle)
            .width(width)
            .height(height)
            .content_fit(ContentFit::Cover)
            .border_radius(theme::RADIUS)
            .opacity(opacity)
            .into(),
        (None, Some(hero)) => stack![
            image(hero)
                .width(width)
                .height(height)
                .content_fit(ContentFit::Cover)
                .border_radius(theme::RADIUS)
                .opacity(opacity),
            container(name_on_art(app))
                .center_x(width)
                .center_y(height)
                .padding(14)
                .style(theme::cover_tint),
        ]
        .into(),
        (None, None) => tile(app, width, height),
    };

    let mut layers = stack![cover];

    if let Some(badges) = badges(app, demo_of, width, state) {
        layers = layers.push(container(badges).padding(8).width(Fill).clip(true));
    }
    if state.hovered || working {
        layers = layers.push(
            container(
                container(action(app, state))
                    .padding(10)
                    .width(Fill)
                    .style(theme::scrim),
            )
            .width(Fill)
            .align_bottom(Fill),
        );
    }
    layers = layers.push(
        container(space())
            .width(Fill)
            .height(Fill)
            .style(theme::card_frame(state.hovered)),
    );

    let lit = installed || state.hovered;
    let title = container(
        text(&app.name)
            .size(theme::META)
            .font(if installed { theme::MEDIUM } else { theme::BODY })
            .style(theme::colored(if lit { theme::TEXT } else { theme::MUTED }))
            .wrapping(text::Wrapping::WordOrGlyph),
    )
    .width(width)
    .height(TITLE_LINES)
    .clip(true);

    let id = app.appid;
    mouse_area(
        column![container(layers).width(width).height(height), title]
            .spacing(TITLE_GAP)
            .width(width),
    )
    .on_press(Message::OpenGame(id))
    .on_enter(Message::Hover(id, state.spot, true))
    .on_exit(Message::Hover(id, state.spot, false))
    .into()
}

/// The game played last, as a wide card: its hero picture, its logo, when
/// it was played and the button to play it again.
fn hero_card<'a>(
    app: &'a OwnedApp,
    last_played: Option<u64>,
    width: f32,
    state: &RowState<'a>,
) -> Element<'a, Message> {
    let height = SHELF_HEIGHT + CAPTION;
    let art = |kind| state.art.get(&(app.appid, kind));
    let backdrop: Element<'a, Message> = match art(ArtKind::Hero).or(art(ArtKind::Cover)) {
        Some(handle) => image(handle)
            .width(width)
            .height(height)
            .content_fit(ContentFit::Cover)
            .border_radius(theme::RADIUS)
            .into(),
        None => container(space())
            .width(width)
            .height(height)
            .style(theme::tile(seeded_color(u64::from(app.appid))))
            .into(),
    };
    let title: Element<'a, Message> = match art(ArtKind::Logo) {
        Some(handle) => image(handle)
            .height(HERO_LOGO)
            .content_fit(ContentFit::ScaleDown)
            .into(),
        None => text(&app.name)
            .size(theme::SECTION)
            .font(theme::BOLD)
            .wrapping(text::Wrapping::WordOrGlyph)
            .into(),
    };
    let mut foot = row![container(action(app, state)).width(HERO_ACTION)]
        .spacing(14)
        .align_y(Center);
    if let Some(when) = last_played {
        foot = foot.push(note(format!(
            "Last played {}",
            ago(steam_core::played::now(), when).to_lowercase()
        )));
    }
    let info = container(column![container(title).max_width(width * HERO_LOGO_SHARE), foot].spacing(14))
        .width(width)
        .height(height)
        .padding(20)
        .align_bottom(Fill)
        .style(theme::hero_shade);

    let id = app.appid;
    mouse_area(
        stack![
            backdrop,
            info,
            container(space())
                .width(Fill)
                .height(Fill)
                .style(theme::card_frame(state.hovered)),
        ]
        .width(width)
        .height(height),
    )
    .on_press(Message::OpenGame(id))
    .on_enter(Message::Hover(id, state.spot, true))
    .on_exit(Message::Hover(id, state.spot, false))
    .into()
}

/// The name, large, on a cover made from other art.
fn name_on_art(app: &OwnedApp) -> text::Text<'_> {
    text(&app.name)
        .size(15)
        .font(theme::BOLD)
        .align_x(Center)
        .wrapping(text::Wrapping::WordOrGlyph)
}

/// A stand-in for a cover when Steam has neither a cover nor a hero: a
/// gradient picked from the app id, with the name on it.
fn tile<'a>(app: &'a OwnedApp, width: f32, height: f32) -> Element<'a, Message> {
    container(name_on_art(app))
        .center_x(width)
        .center_y(height)
        .padding(14)
        .style(theme::tile(seeded_color(u64::from(app.appid))))
        .into()
}

/// What to flag on a cover: a running game, an update, a kind that isn't a
/// game (and, for a demo, which game). Which build is installed is told on
/// the game page, not on every cover.
fn badges<'a>(
    app: &OwnedApp,
    demo_of: Option<&OwnedApp>,
    width: f32,
    state: &RowState<'a>,
) -> Option<Element<'a, Message>> {
    let mut labels: Vec<(Cow<'static, str>, Color)> = Vec::new();
    let mut add = |label: Cow<'static, str>, color| labels.push((label, color));
    if matches!(state.game, Some(GameState::Running)) {
        add("Running".into(), theme::IN_GAME);
    }
    if matches!(state.game, Some(GameState::Failed { .. })) {
        add("Didn't start".into(), theme::DANGER);
    }
    if let Some(InstallState::Installed {
        update_available: true, ..
    }) = state.install
    {
        add("Update".into(), theme::ACCENT_HOVER);
    }
    if app.kind != AppKind::Game {
        let kind = match app.kind {
            AppKind::Application => "App",
            AppKind::Tool => "Tool",
            AppKind::Demo => "Demo",
            AppKind::Dlc => "DLC",
            _ => "Other",
        };
        let label = match demo_of {
            Some(game) => format!("{kind} · {}", game.name).into(),
            None => kind.into(),
        };
        add(label, theme::MUTED);
    }
    if labels.is_empty() {
        return None;
    }
    // A long label (a demo's game) is cut inside its pill, not at the cover's edge.
    let widest = width - 16.0;
    Some(
        row(labels.into_iter().map(|(label, color)| {
            container(
                text(label)
                    .size(theme::CAPS)
                    .font(theme::SEMIBOLD)
                    .wrapping(text::Wrapping::None),
            )
            .padding([2, 7])
            .max_width(widest)
            .clip(true)
            .style(theme::badge(color))
            .into()
        }))
        .spacing(4)
        .into(),
    )
}

/// The one thing to do with a game, shown at the foot of its cover.
fn action<'a>(app: &'a OwnedApp, state: &RowState<'a>) -> Element<'a, Message> {
    let id = app.appid;
    let line =
        |items: Vec<Element<'a, Message>>| -> Element<'a, Message> { row(items).spacing(8).align_y(Center).into() };
    match state.install {
        None if app.kind == AppKind::Dlc => space().into(),
        None => small(icon_label(icons::DOWNLOAD, "Install", 13), Message::Install(id))
            .style(theme::primary)
            .width(Fill)
            .into(),
        Some(InstallState::Queued) => line(vec![
            note("Queued").width(Fill).into(),
            icon_button(icons::X, "Cancel", Some(Message::Pause(id))),
        ]),
        Some(InstallState::Preparing) => line(vec![
            note("Preparing…").width(Fill).into(),
            icon_button(icons::PAUSE, "Pause", Some(Message::Pause(id))),
        ]),
        Some(state @ (InstallState::Downloading { done, total, .. } | InstallState::Verifying { done, total, .. })) => {
            let percent = crate::library::percent(*done, *total);
            column![
                progress_bar(0.0..=100.0, percent).girth(5).style(theme::progress),
                line(vec![
                    note(crate::library::progress_note(state, percent)).width(Fill).into(),
                    icon_button(icons::PAUSE, "Pause", Some(Message::Pause(id))),
                ]),
            ]
            .spacing(6)
            .into()
        }
        Some(InstallState::Paused(_)) => small(icon_label(icons::DOWNLOAD, "Resume", 13), Message::Install(id))
            .style(theme::primary)
            .width(Fill)
            .into(),
        Some(InstallState::Failed(_)) => small(icon_label(icons::REFRESH, "Retry", 13), Message::Install(id))
            .style(theme::primary)
            .width(Fill)
            .into(),
        Some(InstallState::Installed {
            update_available,
            windows_build,
        }) => match state.game {
            Some(GameState::Running) => small(icon_label(icons::STOP, "Stop", 13), Message::Stop(id))
                .style(theme::quiet)
                .width(Fill)
                .into(),
            Some(GameState::Stopping) => note("Stopping…").into(),
            _ if state.syncing => note("Syncing saves…").into(),
            _ => {
                let platform = if *windows_build {
                    Platform::Windows
                } else {
                    Platform::current()
                };
                match crate::library::play_option(app, platform, state.info) {
                    Some(option) => small(icon_label(icons::PLAY, "Play", 13), Message::Launch(id, option.clone()))
                        .style(theme::primary)
                        .width(Fill)
                        .into(),
                    None if *update_available => small(icon_label(icons::REFRESH, "Update", 13), Message::Install(id))
                        .style(theme::primary)
                        .width(Fill)
                        .into(),
                    None => note("Can't start").into(),
                }
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn narrow_viewports_get_one_column() {
        let m = Metrics::new(100.0);
        assert_eq!(m.cols, 1);
        assert!(m.width >= TARGET_WIDTH);
    }

    #[test]
    fn covers_fill_the_row() {
        for width in [412.0, 700.0, 1000.0, 1600.0] {
            let m = Metrics::new(width);
            let used = m.cols as f32 * m.width + (m.cols - 1) as f32 * GAP;
            let available = width - SCROLLBAR;
            assert!(used <= available, "{width}: {used} > {available}");
            assert!(
                available - used < m.cols as f32 + 1.0,
                "{width}: wasted {}",
                available - used
            );
            assert_eq!(m.height, (m.width * 1.5).floor());
        }
    }

    #[test]
    fn rows_leave_room_for_titles() {
        let m = Metrics::new(1000.0);
        assert_eq!(m.row_height(), m.height + CAPTION + GAP);
    }

    #[test]
    fn the_shelf_fits_the_page() {
        assert_eq!(shelf_fits(100.0), 1);
        for width in [412.0, 960.0, 2560.0] {
            let n = shelf_fits(width) as f32;
            assert!(n * SHELF_WIDTH + (n - 1.0) * GAP <= width - SCROLLBAR, "{width}");
            assert!((n + 1.0) * SHELF_WIDTH + n * GAP > width - SCROLLBAR, "{width}");
        }
    }

    #[test]
    fn the_recent_row_fits_the_page() {
        let step = GAP + SHELF_WIDTH;
        // Narrow: the big card alone, as wide as there is room.
        assert_eq!(recent_fits(412.0, 6), (400.0, 0));
        // One game played: the big card at full width, nothing beside it.
        assert_eq!(recent_fits(2560.0, 0), (HERO_WIDTH, 0));
        for width in [600.0, 715.0, 960.0, 1400.0, 2560.0] {
            let available = width - SCROLLBAR;
            let (hero, covers) = recent_fits(width, 6);
            assert!((HERO_MIN_WIDTH..=HERO_WIDTH).contains(&hero), "{width}: {hero}");
            assert!(hero + covers as f32 * step <= available, "{width}");
            // A narrower card would not have made room for one more cover.
            assert!(
                covers == MAX_RECENT_COVERS || HERO_MIN_WIDTH + (covers + 1) as f32 * step > available,
                "{width}"
            );
        }
        // At the page width of a 1280 px window with friends open, one cover fits.
        assert_eq!(recent_fits(715.0, 6), (543.0, 1));
        assert_eq!(recent_fits(2560.0, 6).1, MAX_RECENT_COVERS);
        // Never more covers than games played.
        assert_eq!(recent_fits(2560.0, 2), (HERO_WIDTH, 2));
    }

    #[test]
    fn short_shelves_join_the_line_above() {
        // A 1920 px window with friends docked: the big card and three
        // covers leave room for one favourite beside them.
        let (hero, covers) = recent_fits(1344.0, 3);
        let used = hero + covers as f32 * (GAP + SHELF_WIDTH);
        assert!(fits_beside(1344.0, Some(used), 1));
        assert!(!fits_beside(1344.0, Some(used), 2));
        // Nothing to join, or nothing to move.
        assert!(!fits_beside(1344.0, None, 1));
        assert!(!fits_beside(1344.0, Some(used), 0));
        // A line that is already full.
        let (hero, covers) = recent_fits(1344.0, 6);
        assert!(!fits_beside(
            1344.0,
            Some(hero + covers as f32 * (GAP + SHELF_WIDTH)),
            1
        ));
    }

    #[test]
    fn covers_stay_near_the_target_width() {
        for width in (400..2400).step_by(50) {
            let m = Metrics::new(width as f32);
            assert!((140.0..=240.0).contains(&m.width), "{width}: {}", m.width);
        }
    }
}
