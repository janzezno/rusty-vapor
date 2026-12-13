//! The library page: search, filters and the list or grid of owned apps.

use std::collections::{HashMap, HashSet};

use iced::widget::{
    Id, button, center, column, container, image, mouse_area, pick_list, progress_bar, row, scrollable, space, stack,
    text, text_input,
};
use iced::{Center, Element, Fill};
use steam_core::art::ArtKind;
use steam_core::depots::Platform;
use steam_core::games::{GameState, LaunchInfo};
use steam_core::installer::InstallState;
use steam_core::launch::{self, LaunchOption};
use steam_core::{AppKind, OwnedApp};

use crate::context_menu::context_menu;
use crate::pictures::Pictures;
use crate::shell::Page;
use crate::ui::{caps, hint, icon, icon_button, icon_label, one_line, page_title, seeded_color, tag};
use crate::{App, Message, icons, theme};

/// Fixed height of a library row, so only visible rows need to be built.
pub const ROW_HEIGHT: f32 = 48.0;
/// Extra rows built above and below the viewport.
const OVERSCAN: usize = 4;
const TILE: f32 = 32.0;
/// Room kept for the scrollbar, right of the rows and covers.
pub(crate) const SCROLLBAR: f32 = 12.0;
/// How tall the fade at the foot of the library is.
const FOOT_FADE: f32 = 40.0;
/// Side padding of a kind chip that is on; one that is off adds half the
/// check's room to each side instead.
const CHIP_SIDE: f32 = 12.0;
/// A kind chip's check, and the space between it and the label.
const CHECK: f32 = 12.0;
const CHECK_GAP: f32 = 6.0;
/// How much less padding a chip has before its check than after its
/// label: the glyph has room of its own on that side.
const CHECK_TUCK: f32 = 4.0;
/// Space between the parts of a list row, and at its ends.
const ROW_GAP: f32 = 14.0;
const ROW_PAD: f32 = 10.0;
/// The "Played 3 days ago" column of a list row.
const PLAYED_WIDTH: f32 = 150.0;
/// Room kept for a row's state and buttons when the row has columns: an
/// installed game's tags, Update, Play and its two icons.
const CONTROLS_WIDTH: f32 = 420.0;
/// The narrowest name column worth adding the "Played" column for; on a
/// narrower page the name takes the room instead.
const MIN_NAME_WIDTH: f32 = 280.0;
/// The widest the name column gets, so "Played" stays next to the name it
/// belongs to on a wide page; the room left goes before the buttons.
const MAX_NAME_WIDTH: f32 = 460.0;

pub fn list_id() -> Id {
    Id::new("library")
}

/// Where on the library page an app is drawn, so only the one under the
/// pointer is highlighted when it appears twice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Spot {
    List,
    Recent,
    Favourites,
    Shelf,
    Grid,
}

/// How the library is laid out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Grid,
    List,
}

/// Which apps the library shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Show {
    All,
    Installed,
    NotInstalled,
    Favourites,
}

impl Show {
    /// The chips that are always there; Favourites joins them once there is one.
    const ALWAYS: [(Show, &'static str); 3] = [
        (Show::All, "All"),
        (Show::Installed, "Installed"),
        (Show::NotInstalled, "Not installed"),
    ];
}

/// A kind of app the library can list or leave out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Games,
    Dlc,
    Demos,
    Software,
    Tools,
}

impl Kind {
    pub const ALL: [Kind; 5] = [Kind::Games, Kind::Dlc, Kind::Demos, Kind::Software, Kind::Tools];
    /// What is listed until the player chooses otherwise.
    pub const DEFAULT: [Kind; 3] = [Kind::Games, Kind::Dlc, Kind::Demos];

    fn of(kind: AppKind) -> Kind {
        match kind {
            AppKind::Game => Kind::Games,
            AppKind::Dlc => Kind::Dlc,
            AppKind::Demo => Kind::Demos,
            AppKind::Application => Kind::Software,
            AppKind::Tool | AppKind::Other => Kind::Tools,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Kind::Games => "Games",
            Kind::Dlc => "DLC",
            Kind::Demos => "Demos",
            Kind::Software => "Software",
            Kind::Tools => "Tools",
        }
    }
}

/// The order of the library.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sort {
    Name,
    InstalledFirst,
}

impl Sort {
    const ALL: [Sort; 2] = [Sort::Name, Sort::InstalledFirst];
}

impl std::fmt::Display for Sort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Sort::Name => "A–Z",
            Sort::InstalledFirst => "Installed first",
        })
    }
}

/// Whether the app is on disk, or on its way there.
pub fn is_installed(state: Option<&InstallState>) -> bool {
    matches!(
        state,
        Some(
            InstallState::Installed { .. }
                | InstallState::Queued
                | InstallState::Preparing
                | InstallState::Verifying { .. }
                | InstallState::Downloading { .. }
                | InstallState::Paused(_)
        )
    )
}

/// The short line under a progress bar: the percentage, and the download
/// speed (from the servers) or that files are being checked or repaired.
pub fn progress_note(state: &InstallState, percent: f32) -> String {
    match state {
        InstallState::Verifying { .. } => format!("Checking · {percent:.0}%"),
        InstallState::Downloading { repairing: Some(_), .. } => format!("Repairing · {percent:.0}%"),
        InstallState::Downloading { network_rate, .. } => format!("{percent:.0}% · {}/s", human_size(*network_rate)),
        _ => format!("{percent:.0}%"),
    }
}

/// "1 damaged file", "3 damaged files".
pub fn damaged_files(count: usize) -> String {
    match count {
        1 => "1 damaged file".to_owned(),
        n => format!("{n} damaged files"),
    }
}

impl App {
    pub(crate) fn library_view(&self) -> Element<'_, Message> {
        let apps = self.library.as_deref().map(Vec::as_slice).unwrap_or_default();

        let count = self.visible.len();
        let only_games = self.kinds.iter().all(|k| matches!(k, Kind::Games | Kind::Demos));
        let what = match (only_games, count) {
            (false, 1) => "item",
            (false, _) => "items",
            (true, 1) => "game",
            (true, _) => "games",
        };
        let mut header = row![page_title("Library", None), space().width(Fill)].align_y(Center);
        if self.view == View::List {
            header = header.push(caps(&format!("{count} {what}")));
        }

        let view_button = |code: char, tip: &'static str, view: View| {
            hint(
                button(icon(code, 16))
                    .padding(9)
                    .style(theme::chip(self.view == view))
                    .on_press(Message::SetView(view)),
                tip,
            )
        };
        let search = row![
            text_input("Search your library", &self.filter)
                .on_input(Message::FilterChanged)
                .icon(text_input::Icon {
                    font: theme::ICONS,
                    code_point: icons::SEARCH,
                    size: Some(15.into()),
                    spacing: 10.0,
                    side: text_input::Side::Left,
                })
                .padding([9, 12])
                .size(14)
                .style(theme::input),
            pick_list(Sort::ALL, Some(self.sort), Message::SetSort)
                .text_size(theme::META)
                .padding([9, 10])
                .style(theme::select),
            view_button(icons::GRID, "Covers", View::Grid),
            view_button(icons::LIST, "List", View::List),
        ]
        .spacing(8)
        .align_y(Center);

        // Which apps by state: one choice, so one joined control.
        let mut shows = row![].spacing(2).align_y(Center);
        let favourites = self.owns_favourite.then_some((Show::Favourites, "Favourites"));
        for (show, label) in Show::ALWAYS.into_iter().chain(favourites) {
            shows = shows.push(
                button(text(label).size(theme::META).font(theme::MEDIUM))
                    .padding([4, 12])
                    .style(theme::segment(self.show == show))
                    .on_press(Message::SetShow(show)),
            );
        }
        let shows = container(shows).padding(3).style(theme::segmented);
        // Which kinds of app are listed: each toggles on its own, so each is
        // its own chip, with a check while on.
        let mut kinds = row![].spacing(8).align_y(Center);
        for kind in Kind::ALL {
            let on = self.kinds.contains(&kind);
            let label = text(kind.label()).size(theme::META).font(theme::MEDIUM);
            // The check takes the room the wider side padding leaves when
            // off, so toggling a chip doesn't shift the chips after it.
            let (content, padding): (Element<'_, Message>, _) = if on {
                (
                    row![icon(icons::CHECK, CHECK), label]
                        .spacing(CHECK_GAP)
                        .align_y(Center)
                        .into(),
                    iced::Padding::from([7.0, CHIP_SIDE]).left(CHIP_SIDE - CHECK_TUCK),
                )
            } else {
                let side = CHIP_SIDE + (CHECK + CHECK_GAP - CHECK_TUCK) / 2.0;
                (label.into(), iced::Padding::from([7.0, side]))
            };
            kinds = kinds.push(
                button(content)
                    .padding(padding)
                    .style(theme::chip(on))
                    .on_press(Message::ToggleKind(kind)),
            );
        }
        // On a narrow page the kinds go on to a second line as a group,
        // instead of one chip breaking away from the rest.
        let chips = row![shows, kinds]
            .spacing(24)
            .align_y(Center)
            .width(Fill)
            .wrap()
            .vertical_spacing(10);

        let body: Element<'_, Message> = if self.visible.is_empty() {
            let mut empty = column![icon(icons::GAMEPAD, 40).style(theme::faint)]
                .spacing(12)
                .align_x(Center);
            if apps.is_empty() {
                empty = empty.push(text("This account owns no games yet.").style(theme::muted));
            } else {
                let why = if self.filter.trim().is_empty() {
                    match self.show {
                        Show::Installed => "Nothing is installed yet.".to_owned(),
                        Show::NotInstalled => "Everything you own is installed.".to_owned(),
                        Show::Favourites => "No favourites match these filters.".to_owned(),
                        Show::All => "No games match these filters.".to_owned(),
                    }
                } else {
                    format!(
                        "Nothing in your library matches \u{201c}{}\u{201d}.",
                        self.filter.trim()
                    )
                };
                empty = empty
                    .push(
                        text(why)
                            .style(theme::muted)
                            .align_x(Center)
                            .wrapping(text::Wrapping::WordOrGlyph),
                    )
                    .push(
                        button(icon_label(
                            icons::X,
                            if self.filter.trim().is_empty() {
                                "Show all games"
                            } else {
                                "Clear search"
                            },
                            13,
                        ))
                        .padding([6, 14])
                        .style(theme::quiet)
                        .on_press(Message::ClearFilters),
                    );
            }
            center(container(empty).max_width(420)).into()
        } else if self.view == View::Grid {
            self.grid(apps)
        } else {
            self.virtual_list(apps)
        };

        column![header, search, chips, body]
            .spacing(14)
            .padding(iced::Padding {
                top: 28.0,
                right: 20.0,
                bottom: 0.0,
                left: 32.0,
            })
            .into()
    }

    /// The positions in `visible` of the list rows to build: those in view,
    /// and a few more on each side.
    fn rows_in_view(&self) -> std::ops::Range<usize> {
        let total = self.visible.len();
        let first = ((self.scroll_y / ROW_HEIGHT) as usize)
            .saturating_sub(OVERSCAN)
            .min(total);
        let shown = (self.viewport_height / ROW_HEIGHT).ceil() as usize + 2 * OVERSCAN;
        first..(first + shown).min(total)
    }

    /// Asks for the pictures of the apps in view that aren't on disk or
    /// asked for yet: icons in the list, covers in the grid. While the
    /// library is the open page, those on disk are decoded too.
    pub(crate) fn want_art(&mut self) {
        let Some(apps) = self.library.clone() else { return };
        let ids: Vec<(u32, ArtKind)> = match self.view {
            View::List => self.visible[self.rows_in_view()]
                .iter()
                .map(|&i| (apps[i].appid, ArtKind::Icon))
                .collect(),
            View::Grid => {
                let layout = self.grid_layout();
                let rows = self.grid_rows(&layout);
                let end = (rows.end * layout.metrics.cols).min(self.visible.len());
                let start = (rows.start * layout.metrics.cols).min(end);
                let mut ids = Vec::new();
                if let Some(recent) = &layout.recent {
                    // The big card shows the hero and the logo; the cover
                    // stands in for a missing hero.
                    let app = &apps[recent.hero];
                    ids.extend([ArtKind::Hero, ArtKind::Logo].map(|kind| (app.appid, kind)));
                    if app.art.hero.is_none() {
                        ids.push((app.appid, ArtKind::Cover));
                    }
                }
                let covers = layout.recent.iter().flat_map(|r| &r.covers);
                for &i in covers
                    .chain(&layout.favourites)
                    .chain(&layout.shelf)
                    .chain(&self.visible[start..end])
                {
                    let app = &apps[i];
                    ids.push((app.appid, ArtKind::Cover));
                    // Without a cover, the card is made from the hero.
                    if app.art.cover.is_none() && app.art.hero.is_some() {
                        ids.push((app.appid, ArtKind::Hero));
                    }
                }
                ids
            }
        };
        if self.page == Page::Library {
            self.art.want(ids.iter().copied());
        }
        let mut wanted = Vec::new();
        for id in ids {
            if !self.art.on_disk(&id) && self.art_requested.insert(id) {
                wanted.push(id);
            }
        }
        if !wanted.is_empty() {
            self.send(steam_core::Command::WantArt(wanted));
        }
    }

    /// What the grid and list rows show about an app.
    pub(crate) fn row_state(&self, appid: u32, spot: Spot) -> RowState<'_> {
        RowState {
            install: self.installs.get(&appid),
            game: self.games.get(&appid),
            syncing: self.cloud_syncing(appid),
            info: &self.launch_info,
            confirming: self.confirm_uninstall == Some(appid),
            hovered: self.hovered == Some((appid, spot)),
            last_played: self.last_played.get(&appid).copied(),
            spot,
            art: &self.art,
        }
    }

    /// Recomputes which apps are shown, and in what order.
    pub(crate) fn update_visible(&mut self) {
        let needle = self.filter.trim().to_lowercase();
        let Some(apps) = &self.library else {
            self.visible = Vec::new();
            self.owns_favourite = false;
            return;
        };
        self.owns_favourite = apps.iter().any(|app| self.favourites.contains(&app.appid));
        // The chip is gone with the last favourite, or on an account that owns none.
        if !self.owns_favourite && self.show == Show::Favourites {
            self.show = Show::All;
        }
        let installed = &self.installed;
        let mut visible: Vec<usize> = apps
            .iter()
            .enumerate()
            .filter(|(_, app)| self.kinds.contains(&Kind::of(app.kind)))
            .filter(|(_, app)| match self.show {
                Show::All => true,
                Show::Favourites => self.favourites.contains(&app.appid),
                Show::Installed => installed.contains(&app.appid),
                Show::NotInstalled => !installed.contains(&app.appid),
            })
            .filter(|(_, app)| needle.is_empty() || app.name.to_lowercase().contains(&needle))
            .map(|(i, _)| i)
            .collect();
        let first = self.sort == Sort::InstalledFirst;
        let by_id: HashMap<u32, &OwnedApp> = apps.iter().map(|app| (app.appid, app)).collect();
        visible.sort_by_cached_key(|&i| {
            let app = &apps[i];
            // A demo or DLC of a game in the library goes right after that game.
            let parent = matches!(app.kind, AppKind::Demo | AppKind::Dlc)
                .then(|| app.parent.and_then(|p| by_id.get(&p)))
                .flatten();
            (
                first && !installed.contains(&app.appid),
                parent.map_or(&app.name, |p| &p.name).to_lowercase(),
                parent.is_some(),
                app.name.to_lowercase(),
            )
        });
        self.visible = visible;
    }

    /// Notes which apps are installed. Returns whether that changed what the
    /// library shows.
    pub(crate) fn set_installed(&mut self) -> bool {
        let installed: HashSet<u32> = self
            .installs
            .iter()
            .filter(|(_, state)| is_installed(Some(state)))
            .map(|(&appid, _)| appid)
            .collect();
        let changed = installed != self.installed;
        self.installed = installed;
        changed && (self.show != Show::All || self.sort == Sort::InstalledFirst)
    }

    /// Builds only the rows in view; spacers stand in for the rest so the
    /// scrollbar still matches the full list.
    fn virtual_list<'a>(&'a self, apps: &'a [OwnedApp]) -> Element<'a, Message> {
        let total = self.visible.len();
        let std::ops::Range { start: first, end } = self.rows_in_view();

        let name_width = name_column(self.viewport_width);
        let rows = self.visible[first..end].iter().map(|&i| {
            let id = apps[i].appid;
            context_menu(
                u64::from(id),
                app_row(&apps[i], &self.row_state(id, Spot::List), name_width),
                move || self.game_menu(id, false),
            )
        });
        let content = column![space().height(first as f32 * ROW_HEIGHT)]
            .extend(rows)
            .push(space().height((total - end) as f32 * ROW_HEIGHT))
            .padding(iced::Padding::default().right(SCROLLBAR))
            .width(Fill);

        let list = scrollable(content)
            .id(list_id())
            .on_scroll(Message::Scrolled)
            .height(Fill);
        self.framed(list.into(), None)
    }

    /// The library's scrolling area, with `pinned` held at its top and the
    /// foot fading into the page until the end is reached. Neither covers
    /// the scrollbar.
    pub(crate) fn framed<'a>(
        &self,
        scroll: Element<'a, Message>,
        pinned: Option<Element<'a, Message>>,
    ) -> Element<'a, Message> {
        let clear_of_scrollbar = iced::Padding::default().right(SCROLLBAR);
        let mut layers = stack![scroll].width(Fill).height(Fill);
        if let Some(pinned) = pinned {
            layers = layers.push(container(pinned).width(Fill).padding(clear_of_scrollbar));
        }
        if !self.scrolled_to_end {
            // Draws only: the pointer and the wheel reach the covers under it.
            layers = layers.push(
                container(
                    container(space())
                        .width(Fill)
                        .height(FOOT_FADE)
                        .style(theme::page_foot_fade),
                )
                .width(Fill)
                .height(Fill)
                .align_bottom(Fill)
                .padding(clear_of_scrollbar),
            );
        }
        layers.into()
    }
}

/// What a library row shows besides the app itself.
pub(crate) struct RowState<'a> {
    pub(crate) install: Option<&'a InstallState>,
    pub(crate) game: Option<&'a GameState>,
    /// Its Steam Cloud files are syncing, so it can't start now.
    pub(crate) syncing: bool,
    pub(crate) info: &'a LaunchInfo,
    /// The row asks "Uninstall?".
    pub(crate) confirming: bool,
    pub(crate) hovered: bool,
    /// When it was last started from rusty-vapor, in Unix seconds.
    pub(crate) last_played: Option<u64>,
    pub(crate) spot: Spot,
    pub(crate) art: &'a Pictures,
}

/// How wide a list row's name is when the row has room for the "Played"
/// column, in a scrollable `viewport_width` wide; `None` when it hasn't.
/// The name has a fixed width so the column lines up from row to row,
/// whatever the buttons after it.
fn name_column(viewport_width: f32) -> Option<f32> {
    // The row's own padding, the icon and the gaps between the four parts.
    let inside = viewport_width - SCROLLBAR - 2.0 * ROW_PAD - TILE - 3.0 * ROW_GAP;
    let name = (inside - PLAYED_WIDTH - CONTROLS_WIDTH).floor();
    (name >= MIN_NAME_WIDTH).then_some(name.min(MAX_NAME_WIDTH))
}

/// One app in the list. With a `name_width`, the name is that wide and a
/// column after it says when the app was last played.
fn app_row<'a>(app: &'a OwnedApp, state: &RowState<'a>, name_width: Option<f32>) -> Element<'a, Message> {
    let kind = match app.kind {
        AppKind::Game => None,
        AppKind::Application => Some("App"),
        AppKind::Tool => Some("Tool"),
        AppKind::Demo => Some("Demo"),
        AppKind::Dlc => Some("DLC"),
        AppKind::Other => Some("Other"),
    };
    let installed = matches!(state.install, Some(InstallState::Installed { .. }));
    let running = matches!(state.game, Some(GameState::Running));

    let mut name = row![
        text(&app.name)
            .size(theme::BODY_SIZE)
            .font(if installed { theme::MEDIUM } else { theme::BODY })
            .style(if installed {
                theme::colored(theme::TEXT)
            } else {
                theme::colored(theme::MUTED)
            })
            .wrapping(text::Wrapping::None)
    ]
    .spacing(8)
    .align_y(Center);
    if let Some(kind) = kind {
        name = name.push(tag(kind, theme::MUTED));
    }
    if running {
        name = name.push(tag("Running", theme::IN_GAME));
    }

    let mut parts = row![app_icon(app, state.art)].spacing(ROW_GAP).align_y(Center);
    parts = match name_width {
        Some(width) => {
            let played = state.last_played.map(|when| {
                let ago = crate::ui::ago(steam_core::played::now(), when).to_lowercase();
                note(format!("Played {ago}")).wrapping(text::Wrapping::None)
            });
            parts
                .push(container(name).width(width).clip(true))
                .push(container(played).width(PLAYED_WIDTH).clip(true))
                .push(container(install_controls(app, state)).width(Fill).align_right(Fill))
        }
        None => parts
            .push(container(name).width(Fill).clip(true))
            .push(install_controls(app, state)),
    };
    let line = container(parts)
        .height(ROW_HEIGHT)
        .padding([0.0, ROW_PAD])
        .align_y(Center)
        .style(theme::row_hover(state.hovered || state.confirming));

    let id = app.appid;
    mouse_area(line)
        .on_press(Message::OpenGame(id))
        .on_enter(Message::Hover(id, state.spot, true))
        .on_exit(Message::Hover(id, state.spot, false))
        .into()
}

/// The game's icon, or a stand-in until it's downloaded (or when Steam has none).
fn app_icon<'a>(app: &'a OwnedApp, art: &Pictures) -> Element<'a, Message> {
    match art.get(&(app.appid, ArtKind::Icon)) {
        Some(handle) => image(handle)
            .width(TILE)
            .height(TILE)
            .border_radius(theme::RADIUS)
            .into(),
        None => letter_tile(app),
    }
}

/// A small square standing in for the game's icon: its first letter on a
/// colour picked from its app id.
fn letter_tile(app: &OwnedApp) -> Element<'_, Message> {
    let color = seeded_color(u64::from(app.appid));
    let letter = crate::ui::initial(&app.name);
    container(text(letter).size(14).font(theme::BOLD))
        .center(TILE)
        .style(move |_| container::Style {
            background: Some(color.into()),
            border: iced::border::rounded(theme::RADIUS),
            text_color: Some(theme::TEXT),
            ..container::Style::default()
        })
        .into()
}

/// The game a demo belongs to, when it is in the library too.
pub(crate) fn demo_of<'a>(apps: &'a [OwnedApp], app: &OwnedApp) -> Option<&'a OwnedApp> {
    let parent = app.parent.filter(|_| app.kind == AppKind::Demo)?;
    apps.iter().find(|other| other.appid == parent)
}

pub(crate) fn small<'a>(content: impl Into<Element<'a, Message>>, message: Message) -> button::Button<'a, Message> {
    button(content).padding([5, 12]).on_press(message)
}

pub(crate) fn note<'a>(s: impl text::IntoFragment<'a>) -> text::Text<'a> {
    text(s).size(12).style(theme::muted)
}

/// Why a download stopped, kept to one short line so the row keeps its
/// height; the whole reason shows on hover.
fn reason_line<'a>(line: text::Text<'a>, reason: &'a str) -> Element<'a, Message> {
    hint(container(one_line(line)).max_width(220), reason)
}

/// The install state and buttons at the end of a library row.
fn install_controls<'a>(app: &'a OwnedApp, state: &RowState<'a>) -> Element<'a, Message> {
    let id = app.appid;
    let line =
        |items: Vec<Element<'a, Message>>| -> Element<'a, Message> { row(items).spacing(8).align_y(Center).into() };

    match state.install {
        _ if state.confirming => line(vec![
            note("Uninstall?").into(),
            small(text("Uninstall").size(13), Message::Uninstall(id))
                .style(theme::danger)
                .into(),
            small(text("Keep").size(13), Message::AskUninstall(None))
                .style(theme::quiet)
                .into(),
        ]),
        // DLC comes with its game.
        None if app.kind == AppKind::Dlc => space().into(),
        // Shown on hover only, so a long list of uninstalled games stays calm.
        None if state.hovered => small(icon_label(icons::DOWNLOAD, "Install", 13), Message::Install(id))
            .style(theme::primary)
            .into(),
        None => space().into(),
        Some(InstallState::Queued) => line(vec![
            note("Queued").into(),
            icon_button(icons::X, "Cancel", Some(Message::Pause(id))),
        ]),
        Some(InstallState::Preparing) => line(vec![
            note("Preparing…").into(),
            icon_button(icons::PAUSE, "Pause", Some(Message::Pause(id))),
        ]),
        Some(state @ (InstallState::Downloading { done, total, .. } | InstallState::Verifying { done, total, .. })) => {
            let percent = crate::library::percent(*done, *total);
            line(vec![
                progress_bar(0.0..=100.0, percent)
                    .length(120)
                    .girth(6)
                    .style(theme::progress)
                    .into(),
                note(progress_note(state, percent)).width(110).into(),
                icon_button(icons::PAUSE, "Pause", Some(Message::Pause(id))),
            ])
        }
        Some(InstallState::Paused(reason)) => line(vec![
            reason_line(note(reason.as_str()), reason),
            small(icon_label(icons::DOWNLOAD, "Resume", 13), Message::Install(id))
                .style(theme::primary)
                .into(),
            icon_button(icons::TRASH, "Uninstall", Some(Message::AskUninstall(Some(id)))),
        ]),
        Some(InstallState::Failed(reason)) => line(vec![
            reason_line(
                text(reason.as_str()).size(12).style(theme::colored(theme::DANGER)),
                reason,
            ),
            small(icon_label(icons::REFRESH, "Retry", 13), Message::Install(id))
                .style(theme::primary)
                .into(),
            icon_button(icons::TRASH, "Uninstall", Some(Message::AskUninstall(Some(id)))),
        ]),
        Some(InstallState::Installed {
            update_available,
            windows_build,
        }) => game_controls(app, *update_available, *windows_build, state),
    }
}

/// Controls for an installed game: play or stop, and what affects starting it.
fn game_controls<'a>(
    app: &'a OwnedApp,
    update_available: bool,
    windows_build: bool,
    state: &RowState<'a>,
) -> Element<'a, Message> {
    let id = app.appid;
    let mut r = row![].spacing(8).align_y(Center);

    match state.game {
        Some(GameState::Running) => {
            return r
                .push(small(icon_label(icons::STOP, "Stop", 13), Message::Stop(id)).style(theme::quiet))
                .into();
        }
        Some(GameState::Stopping) => return r.push(note("Stopping…")).into(),
        Some(GameState::Failed { note: short, details }) => {
            r = r.push(hint(
                row![
                    icon(icons::ALERT, 13).style(theme::colored(theme::DANGER)),
                    container(one_line(text(short).size(12).style(theme::colored(theme::DANGER)))).max_width(200),
                ]
                .spacing(6)
                .align_y(Center),
                details,
            ));
        }
        None => {}
    }
    if state.info.steamworks.contains(&id) && !state.info.has_shim {
        r = r.push(hint(
            tag("May need Steam", theme::WARNING),
            "This game uses the Steamworks API, which needs a Steam client. rusty-vapor's stand-in \
             (libsteamclient.so, built by `cargo build --release`) wasn't found next to the \
             program, so the game may only start while the official client is running.",
        ));
    }

    let platform = if windows_build {
        Platform::Windows
    } else {
        Platform::current()
    };
    if windows_build {
        r = r.push(tag("Windows", theme::PLATFORM));
    }
    if update_available {
        r = r.push(small(icon_label(icons::REFRESH, "Update", 13), Message::Install(id)).style(theme::primary));
    }

    match play_option(app, platform, state.info) {
        Some(_) if state.syncing => r = r.push(note("Syncing saves…")),
        Some(option) => {
            r = r.push(
                small(icon_label(icons::PLAY, "Play", 13), Message::Launch(id, option.clone())).style(theme::primary),
            );
        }
        None => r = r.push(hint(note("Can't start"), "Steam lists no way to start this build.")),
    }
    r = r.push(icon_button(
        icons::SETTINGS,
        "Properties",
        Some(Message::OpenProperties(id)),
    ));
    r.push(icon_button(
        icons::TRASH,
        "Uninstall",
        Some(Message::AskUninstall(Some(id))),
    ))
    .into()
}

/// A launch option in the "More…" list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Choice(pub(crate) LaunchOption);

impl std::fmt::Display for Choice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.0.description.is_empty() && !self.0.arguments.is_empty() {
            write!(f, "{} {}", self.0.executable, self.0.arguments)
        } else {
            f.write_str(self.0.label())
        }
    }
}

/// How far a download is, from 0 to 100. Rounded down, so "100%" only
/// shows once every byte is there, and never past 100 if the totals disagree.
pub fn percent(done: u64, total: u64) -> f32 {
    if total == 0 {
        return 0.0;
    }
    (done.min(total) as f64 * 100.0 / total as f64).floor() as f32
}

/// The way to start `app` that Play uses: the one chosen in its
/// Properties if it is still listed, else the first.
pub(crate) fn play_option<'a>(app: &'a OwnedApp, platform: Platform, info: &LaunchInfo) -> Option<&'a LaunchOption> {
    let options = launch::for_platform(&app.launch, platform);
    info.start_options
        .get(&app.appid)
        .and_then(|start| options.iter().copied().find(|o| start.matches(o)))
        .or_else(|| options.first().copied())
}

pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_NAME_WIDTH, MIN_NAME_WIDTH, human_size, name_column, percent};

    #[test]
    fn the_played_column_needs_a_wide_page() {
        // A 1280 px window with friends docked: no column.
        assert_eq!(name_column(715.0), None);
        // Just wide enough: the narrowest name column.
        let name = name_column(1000.0).unwrap();
        assert!((MIN_NAME_WIDTH..MAX_NAME_WIDTH).contains(&name), "{name}");
        // A 1920 px window with friends docked, or wider: the widest.
        assert_eq!(name_column(1344.0), Some(MAX_NAME_WIDTH));
        assert_eq!(name_column(2400.0), Some(MAX_NAME_WIDTH));
    }

    #[test]
    fn sizes_pick_a_unit() {
        assert_eq!(human_size(999), "999 B");
        assert_eq!(human_size(1_500), "1.5 KB");
        assert_eq!(human_size(45_200_000_000), "45.2 GB");
        assert_eq!(human_size(2_300_000_000_000), "2.3 TB");
    }

    #[test]
    fn percent_stays_in_range() {
        assert_eq!(percent(0, 0), 0.0);
        assert_eq!(percent(999, 1000), 99.0);
        assert_eq!(percent(1000, 1000), 100.0);
        assert_eq!(percent(1500, 1000), 100.0);
    }
}
