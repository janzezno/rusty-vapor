//! The library as a grid of covers, with a shelf of installed games above it.

use std::ops::Range;

use iced::widget::{column, container, image, mouse_area, progress_bar, row, scrollable, space, stack, text};
use iced::{Center, Color, ContentFit, Element, Fill};
use steam_core::art::ArtKind;
use steam_core::depots::Platform;
use steam_core::games::GameState;
use steam_core::installer::InstallState;
use steam_core::launch;
use steam_core::{AppKind, OwnedApp};

use crate::library::{RowState, Spot, human_size, list_id, note, small};
use crate::ui::{caps, icon_button, icon_label, seeded_color};
use crate::{App, Message, icons, theme};

/// Space between covers, across and down.
const GAP: f32 = 16.0;
/// The cover width the grid aims for; the real width stretches to fill the row.
const TARGET_WIDTH: f32 = 180.0;
/// Room kept for the scrollbar.
const SCROLLBAR: f32 = 12.0;
/// Height of a section heading.
const HEADING: f32 = 36.0;
/// Space under the shelf.
const SHELF_GAP: f32 = 24.0;
/// Extra rows built above and below the viewport.
const OVERSCAN: usize = 1;

/// How many covers fit across, and how big each is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Metrics {
    pub cols: usize,
    pub width: f32,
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

    /// A row of covers and the gap under it.
    fn row_height(&self) -> f32 {
        self.height + GAP
    }
}

/// What is on screen in the grid, apart from the rows themselves.
pub struct Layout {
    pub metrics: Metrics,
    /// Installed games on the shelf, as indices into the library.
    pub shelf: Vec<usize>,
}

impl Layout {
    /// Where the first row of the main grid starts, in the scrollable.
    fn grid_top(&self) -> f32 {
        let shelf = if self.shelf.is_empty() {
            0.0
        } else {
            HEADING + self.metrics.height + SHELF_GAP
        };
        shelf + HEADING
    }
}

impl App {
    pub(crate) fn grid_layout(&self) -> Layout {
        let metrics = Metrics::new(self.viewport_width);
        // The shelf is for browsing; a search or a filter has its own results,
        // and with installed games sorted first the grid already opens on them.
        let plain = self.filter.trim().is_empty()
            && self.show == crate::library::Show::All
            && self.sort != crate::library::Sort::InstalledFirst;
        let shelf = match (&self.library, plain) {
            (Some(apps), true) => self
                .visible
                .iter()
                .copied()
                .filter(|&i| self.installed.contains(&apps[i].appid))
                .take(metrics.cols)
                .collect(),
            _ => Vec::new(),
        };
        Layout { metrics, shelf }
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
        let Metrics { cols, .. } = layout.metrics;
        let row_height = layout.metrics.row_height();
        let rows = self.grid_rows(&layout);
        let total_rows = self.visible.len().div_ceil(cols);

        let card = |i: usize, spot: Spot| {
            let app = &apps[i];
            card(app, &layout.metrics, &self.row_state(app.appid, spot))
        };

        let mut content = column![].width(Fill).padding(iced::Padding::default().right(SCROLLBAR));
        if !layout.shelf.is_empty() {
            content = content.push(heading("Installed")).push(
                container(row(layout.shelf.iter().map(|&i| card(i, Spot::Shelf))).spacing(GAP))
                    .height(layout.metrics.height + SHELF_GAP),
            );
        }
        content = content
            .push(heading(&format!("All games · {}", self.visible.len())))
            .push(space().height(rows.start as f32 * row_height));
        for r in rows.clone() {
            let cards = self.visible[r * cols..((r + 1) * cols).min(self.visible.len())]
                .iter()
                .map(|&i| card(i, Spot::Grid));
            content = content.push(container(row(cards).spacing(GAP)).height(row_height));
        }
        content = content.push(space().height((total_rows - rows.end) as f32 * row_height));

        scrollable(content)
            .id(list_id())
            .on_scroll(Message::Scrolled)
            .height(Fill)
            .into()
    }
}

fn heading<'a>(label: &str) -> Element<'a, Message> {
    container(caps(label)).height(HEADING).align_y(Center).into()
}

/// One game: its cover, with its state on top and the main action on hover.
fn card<'a>(app: &'a OwnedApp, metrics: &Metrics, state: &RowState<'a>) -> Element<'a, Message> {
    let (width, height) = (metrics.width, metrics.height);
    let installed = crate::library::is_installed(state.install);
    let working = matches!(
        state.install,
        Some(InstallState::Queued | InstallState::Preparing | InstallState::Downloading { .. })
    );

    let cover: Element<'a, Message> = match state.art.get(&(app.appid, ArtKind::Cover)) {
        Some(path) => image(image::Handle::from_path(path))
            .width(width)
            .height(height)
            .content_fit(ContentFit::Cover)
            .border_radius(theme::RADIUS)
            .opacity(if installed || state.hovered { 1.0_f32 } else { 0.8 })
            .into(),
        None => tile(app, width, height),
    };

    let mut layers = stack![cover];

    let badges = badges(app, state);
    if let Some(badges) = badges {
        layers = layers.push(container(badges).padding(8));
    }
    if state.hovered || working {
        layers = layers.push(
            container(
                container(
                    column![
                        container(
                            text(&app.name)
                                .size(theme::META)
                                .font(theme::SEMIBOLD)
                                .wrapping(text::Wrapping::WordOrGlyph)
                        )
                        .max_height(36)
                        .clip(true),
                        action(app, state),
                    ]
                    .spacing(8),
                )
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

    let id = app.appid;
    mouse_area(container(layers).width(width).height(height))
        .on_press(Message::OpenGame(id))
        .on_enter(Message::Hover(id, state.spot, true))
        .on_exit(Message::Hover(id, state.spot, false))
        .into()
}

/// A stand-in for a cover Steam doesn't have: a gradient picked from the app
/// id, with the name on it.
fn tile<'a>(app: &'a OwnedApp, width: f32, height: f32) -> Element<'a, Message> {
    container(
        text(&app.name)
            .size(15)
            .font(theme::BOLD)
            .align_x(Center)
            .wrapping(text::Wrapping::WordOrGlyph),
    )
    .center_x(width)
    .center_y(height)
    .padding(14)
    .style(theme::tile(seeded_color(u64::from(app.appid))))
    .into()
}

/// What to flag on a cover: a running game, an update, a kind that isn't a
/// game. Which build is installed is told on the game page, not on every cover.
fn badges<'a>(app: &OwnedApp, state: &RowState<'a>) -> Option<Element<'a, Message>> {
    let mut labels: Vec<(&'static str, Color)> = Vec::new();
    let mut add = |label, color| labels.push((label, color));
    if matches!(state.game, Some(GameState::Running)) {
        add("Running", theme::IN_GAME);
    }
    if matches!(state.game, Some(GameState::Failed { .. })) {
        add("Didn't start", theme::DANGER);
    }
    if let Some(InstallState::Installed {
        update_available: true, ..
    }) = state.install
    {
        add("Update", theme::ACCENT_HOVER);
    }
    if app.kind != AppKind::Game {
        add(
            match app.kind {
                AppKind::Application => "App",
                AppKind::Tool => "Tool",
                AppKind::Demo => "Demo",
                AppKind::Dlc => "DLC",
                _ => "Other",
            },
            theme::MUTED,
        );
    }
    if labels.is_empty() {
        return None;
    }
    Some(
        row(labels.into_iter().map(|(label, color)| {
            container(text(label).size(theme::CAPS).font(theme::SEMIBOLD))
                .padding([2, 7])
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
        Some(InstallState::Downloading { done, total, rate }) => {
            let percent = *done as f64 * 100.0 / (*total).max(1) as f64;
            column![
                progress_bar(0.0..=100.0, percent as f32)
                    .girth(5)
                    .style(theme::progress),
                line(vec![
                    note(format!("{percent:.0}% · {}/s", human_size(*rate)))
                        .width(Fill)
                        .into(),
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
            _ => {
                let platform = if *windows_build {
                    Platform::Windows
                } else {
                    Platform::current()
                };
                match launch::for_platform(&app.launch, platform).first() {
                    Some(option) => small(
                        icon_label(icons::PLAY, "Play", 13),
                        Message::Launch(id, (*option).clone()),
                    )
                    .style(theme::play)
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
    fn covers_stay_near_the_target_width() {
        for width in (400..2400).step_by(50) {
            let m = Metrics::new(width as f32);
            assert!((140.0..=240.0).contains(&m.width), "{width}: {}", m.width);
        }
    }
}
