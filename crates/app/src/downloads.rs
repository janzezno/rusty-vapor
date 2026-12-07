//! The downloads page: what is downloading, what waits, and what finished.

use iced::widget::{column, container, image, progress_bar, row, scrollable, space, stack, text};
use iced::{Center, ContentFit, Element, Fill};
use steam_core::art::ArtKind;
use steam_core::installer::{InstallState, VerifyResult};

use crate::library::{human_size, note, small};
use crate::ui::{caps, icon, icon_button, icon_label, page_title, placeholder, seeded_color};
use crate::{App, Message, icons, theme};

const HERO_HEIGHT: f32 = 170.0;
const ICON_SIZE: f32 = 40.0;

impl App {
    /// The name of an app in the library.
    fn app_name(&self, appid: u32) -> &str {
        self.library
            .as_deref()
            .and_then(|apps| apps.iter().find(|a| a.appid == appid))
            .map_or("Unknown game", |a| a.name.as_str())
    }

    /// Apps in the install map whose state matches, by name.
    fn installs_where(&self, keep: impl Fn(&InstallState) -> bool) -> Vec<(u32, &InstallState)> {
        let mut found: Vec<_> = self
            .installs
            .iter()
            .filter(|(_, state)| keep(state))
            .map(|(&appid, state)| (appid, state))
            .collect();
        found.sort_by_key(|&(appid, _)| (self.app_name(appid).to_lowercase(), appid));
        found
    }

    /// Installed apps whose file check ended as `keep` says, sorted by name.
    fn checks_where(&self, keep: impl Fn(&VerifyResult) -> bool) -> Vec<(u32, &VerifyResult)> {
        let mut found: Vec<_> = self
            .verified
            .iter()
            .filter(|(_, result)| keep(result))
            .map(|(&appid, result)| (appid, result))
            .collect();
        found.sort_by_key(|&(appid, _)| (self.app_name(appid).to_lowercase(), appid));
        found
    }

    /// The pictures this page draws, for `WantArt`.
    pub(crate) fn downloads_art(&self) -> Vec<(u32, ArtKind)> {
        let mut wanted = Vec::new();
        for (&appid, state) in self.installs.iter() {
            match state {
                InstallState::Downloading { .. } | InstallState::Verifying { .. } | InstallState::Preparing => {
                    wanted.push((appid, ArtKind::Hero));
                    wanted.push((appid, ArtKind::Cover));
                }
                InstallState::Installed { .. } => {}
                _ => wanted.push((appid, ArtKind::Icon)),
            }
        }
        wanted.extend(self.finished.iter().map(|&appid| (appid, ArtKind::Icon)));
        wanted.extend(self.verified.keys().map(|&appid| (appid, ArtKind::Icon)));
        wanted
    }

    pub(crate) fn downloads_view(&self) -> Element<'_, Message> {
        let active = self.installs_where(|s| {
            matches!(
                s,
                InstallState::Downloading { .. } | InstallState::Verifying { .. } | InstallState::Preparing
            )
        });
        let queued = self.installs_where(|s| matches!(s, InstallState::Queued));
        let paused = self.installs_where(|s| matches!(s, InstallState::Paused(_)));
        let failed = self.installs_where(|s| matches!(s, InstallState::Failed(_)));
        let paused_checks = self.checks_where(|r| matches!(r, VerifyResult::Paused));
        let failed_checks = self.checks_where(|r| matches!(r, VerifyResult::Failed(_)));

        let nothing = active.is_empty()
            && queued.is_empty()
            && paused.is_empty()
            && failed.is_empty()
            && paused_checks.is_empty()
            && failed_checks.is_empty();
        let mut page = column![page_title(
            "Downloads",
            (!nothing).then(|| match (active.len(), queued.len()) {
                (0, 0) => "Nothing is downloading".to_owned(),
                (_, 0) => "Downloading now".to_owned(),
                (_, n) => format!("Downloading now · {n} waiting"),
            })
        )]
        .spacing(24);

        for &(appid, state) in &active {
            page = page.push(self.active_card(appid, state));
        }
        if nothing {
            page = page.push(
                container(
                    column![
                        icon(icons::DOWNLOAD, 28).style(theme::faint),
                        text("Nothing to download").size(theme::BODY_SIZE).font(theme::MEDIUM),
                        note("Install a game from the library and it shows up here."),
                    ]
                    .spacing(8)
                    .align_x(Center),
                )
                .center_x(Fill)
                .padding([36, 0])
                .style(theme::card),
            );
        }
        page = page.push(placeholder(
            icons::GAUGE,
            "Speed",
            "A graph of the download speed over time.",
        ));

        for (title, items, checks) in [
            ("Queued", queued, Vec::new()),
            ("Paused", paused, paused_checks),
            ("Failed", failed, failed_checks),
        ] {
            if !items.is_empty() || !checks.is_empty() {
                page = page.push(
                    self.section(
                        title,
                        items.len() + checks.len(),
                        items
                            .into_iter()
                            .map(|(id, s)| self.queue_row(id, s))
                            .chain(checks.into_iter().map(|(id, r)| self.check_row(id, r))),
                    ),
                );
            }
        }
        if !self.finished.is_empty() {
            // Newest first.
            let rows = self.finished.iter().rev().map(|&appid| self.finished_row(appid));
            page = page.push(self.section("Completed this session", self.finished.len(), rows));
        }

        scrollable(page.padding([28, 32]).max_width(900)).height(Fill).into()
    }

    /// A caps header with a count, above a card of rows.
    fn section<'a>(
        &self,
        title: &str,
        count: usize,
        rows: impl Iterator<Item = Element<'a, Message>>,
    ) -> Element<'a, Message> {
        column![
            row![caps(title), text(count).size(theme::CAPS).style(theme::faint)].spacing(8),
            container(column(rows).spacing(2))
                .padding(6)
                .width(Fill)
                .style(theme::card),
        ]
        .spacing(10)
        .into()
    }

    /// The download in progress, as a large card over its hero picture.
    fn active_card<'a>(&'a self, appid: u32, state: &'a InstallState) -> Element<'a, Message> {
        let art = |kind| self.art.get(&(appid, kind));
        let backdrop: Element<'a, Message> = match art(ArtKind::Hero).or(art(ArtKind::Cover)) {
            Some(path) => image(image::Handle::from_path(path))
                .width(Fill)
                .height(HERO_HEIGHT)
                .content_fit(ContentFit::Cover)
                .into(),
            None => container(space())
                .width(Fill)
                .height(HERO_HEIGHT)
                .style(theme::tile(seeded_color(u64::from(appid))))
                .into(),
        };

        let (percent, line): (f32, String) = match state {
            InstallState::Downloading { done, total, rate, .. } | InstallState::Verifying { done, total, rate, .. } => {
                let percent = crate::library::percent(*done, *total);
                let left = total.saturating_sub(*done);
                let eta = if *rate > 0 {
                    format!(" · {} left", duration(left / rate))
                } else {
                    String::new()
                };
                let (what, found) = match state {
                    InstallState::Verifying { damaged: 0, .. } => ("Checking files: ".to_owned(), String::new()),
                    InstallState::Verifying { damaged, .. } => (
                        "Checking files: ".to_owned(),
                        format!(" · {} so far", crate::library::damaged_files(*damaged)),
                    ),
                    InstallState::Downloading {
                        repairing: Some(count), ..
                    } => (
                        format!("Repairing {}: ", crate::library::damaged_files(*count)),
                        String::new(),
                    ),
                    _ => (String::new(), String::new()),
                };
                (
                    percent,
                    format!(
                        "{what}{} of {} · {}/s{eta}{found}",
                        human_size(*done),
                        human_size(*total),
                        human_size(*rate)
                    ),
                )
            }
            _ => (0.0, "Preparing: fetching the file list and keys…".to_owned()),
        };

        let overlay = column![
            space().height(Fill),
            row![
                column![
                    text(self.app_name(appid)).size(theme::SECTION).font(theme::BOLD),
                    text(line).size(theme::META).style(theme::muted),
                ]
                .spacing(2)
                .width(Fill),
                if matches!(state, InstallState::Downloading { .. } | InstallState::Verifying { .. }) {
                    text(format!("{percent:.0}%")).size(theme::TITLE).font(theme::BOLD)
                } else {
                    text("")
                },
                icon_button(icons::PAUSE, "Pause", Some(Message::Pause(appid))),
            ]
            .spacing(16)
            .align_y(Center),
            progress_bar(0.0..=100.0, percent).girth(6).style(theme::progress),
        ]
        .spacing(10)
        .padding(16);

        container(
            stack![
                backdrop,
                container(space())
                    .width(Fill)
                    .height(HERO_HEIGHT)
                    .style(theme::hero_fade),
                container(overlay).width(Fill).height(HERO_HEIGHT),
            ]
            .width(Fill)
            .height(HERO_HEIGHT),
        )
        .clip(true)
        .style(theme::card)
        .into()
    }

    /// The small icon of a game, or a tile in its colour.
    fn small_icon<'a>(&'a self, appid: u32) -> Element<'a, Message> {
        match self.art.get(&(appid, ArtKind::Icon)) {
            Some(path) => image(image::Handle::from_path(path))
                .width(ICON_SIZE)
                .height(ICON_SIZE)
                .border_radius(theme::RADIUS)
                .into(),
            None => container(space())
                .width(ICON_SIZE)
                .height(ICON_SIZE)
                .style(theme::tile(seeded_color(u64::from(appid))))
                .into(),
        }
    }

    /// A game that waits, stopped, or failed, with what to do about it.
    fn queue_row<'a>(&'a self, appid: u32, state: &'a InstallState) -> Element<'a, Message> {
        let (status, actions): (Element<'a, Message>, Element<'a, Message>) = match state {
            InstallState::Paused(reason) => (
                note(reason.as_str()).into(),
                small(icon_label(icons::PLAY, "Resume", 13), Message::Install(appid))
                    .style(theme::primary)
                    .into(),
            ),
            InstallState::Failed(reason) => (
                text(reason.as_str())
                    .size(12)
                    .style(theme::colored(theme::DANGER))
                    .into(),
                small(icon_label(icons::REFRESH, "Retry", 13), Message::Install(appid))
                    .style(theme::primary)
                    .into(),
            ),
            _ => (
                note("Waiting for its turn").into(),
                icon_button(icons::X, "Remove from the queue", Some(Message::Pause(appid))),
            ),
        };
        self.game_row(appid, status, actions)
    }

    /// A file check that was paused or failed. The game is installed, so
    /// carrying on is another check.
    fn check_row<'a>(&'a self, appid: u32, result: &'a VerifyResult) -> Element<'a, Message> {
        let (status, action): (Element<'a, Message>, _) = match result {
            VerifyResult::Failed(reason) => (
                text(format!("File check: {reason}"))
                    .size(12)
                    .style(theme::colored(theme::DANGER))
                    .into(),
                icon_label(icons::REFRESH, "Retry", 13),
            ),
            _ => (note("File check paused").into(), icon_label(icons::PLAY, "Resume", 13)),
        };
        let action = small(action, Message::Verify(appid)).style(theme::primary).into();
        self.game_row(appid, status, action)
    }

    fn finished_row<'a>(&'a self, appid: u32) -> Element<'a, Message> {
        let status = match self.verified.get(&appid) {
            Some(VerifyResult::Done { repaired: 0 }) => "Files checked: all intact".to_owned(),
            Some(&VerifyResult::Done { repaired }) => {
                format!("Files checked: {} repaired", crate::library::damaged_files(repaired))
            }
            // Paused and failed checks show in their own sections.
            _ => "Installed".to_owned(),
        };
        self.game_row(
            appid,
            note(status).into(),
            small(icon_label(icons::LIBRARY, "Open", 13), Message::OpenGame(appid))
                .style(theme::quiet)
                .into(),
        )
    }

    fn game_row<'a>(
        &'a self,
        appid: u32,
        status: Element<'a, Message>,
        actions: Element<'a, Message>,
    ) -> Element<'a, Message> {
        container(
            row![
                self.small_icon(appid),
                column![
                    text(self.app_name(appid)).size(theme::BODY_SIZE).font(theme::MEDIUM),
                    status
                ]
                .spacing(2)
                .width(Fill),
                actions,
            ]
            .spacing(12)
            .align_y(Center),
        )
        .padding([6, 8])
        .into()
    }
}

/// "2 d 4 h", "3 h 05 min", "12 min", "40 s". A crawling download would
/// promise years; past a month it only says that it will take a long time.
fn duration(seconds: u64) -> String {
    match seconds {
        0..=59 => format!("{seconds} s"),
        60..=3599 => format!("{} min", seconds / 60),
        3600..=86_399 => format!("{} h {:02} min", seconds / 3600, seconds % 3600 / 60),
        86_400..=2_591_999 => format!("{} d {} h", seconds / 86_400, seconds % 86_400 / 3600),
        _ => "more than a month".to_owned(),
    }
}

/// Whether a state is one a download passes through before it is installed.
pub fn in_progress(state: &InstallState) -> bool {
    matches!(
        state,
        InstallState::Queued
            | InstallState::Preparing
            | InstallState::Verifying { .. }
            | InstallState::Downloading { .. }
    )
}

#[cfg(test)]
mod tests {
    use super::duration;

    #[test]
    fn durations_read_naturally() {
        assert_eq!(duration(40), "40 s");
        assert_eq!(duration(720), "12 min");
        assert_eq!(duration(11_100), "3 h 05 min");
        assert_eq!(duration(187_200), "2 d 4 h");
        assert_eq!(duration(u64::MAX), "more than a month");
    }
}
