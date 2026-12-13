//! The downloads page: what is downloading, what waits, and what finished.

use std::borrow::Cow;
use std::collections::HashMap;

use iced::widget::{button, canvas, column, container, image, progress_bar, row, scrollable, space, stack, text};
use iced::{Center, ContentFit, Element, Fill};
use steam_core::art::ArtKind;
use steam_core::installer::{InstallState, VerifyResult};

use crate::context_menu::context_menu;
use crate::library::{human_size, note, small};
use crate::ui::{caps, hint, icon, icon_button, icon_label, one_line, page_title, seeded_color};
use crate::{App, Message, icons, speed, theme};

const HERO_HEIGHT: f32 = 170.0;
const ICON_SIZE: f32 = 40.0;
/// The speed graph along the foot of the download's picture.
const GRAPH_HEIGHT: f32 = 90.0;
/// How far into the picture it starts fading into the panel beside it.
const SIDE_FADE: f32 = 160.0;
/// The panel beside the picture: speeds, progress and the pause button.
const INFO_WIDTH: f32 = 380.0;
/// Below this page width the panel goes under the picture, not beside it.
const SIDE_BY_SIDE_WIDTH: f32 = 700.0;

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
                    wanted.push((appid, ArtKind::Logo));
                    wanted.push((appid, ArtKind::Cover));
                }
                InstallState::Installed { .. } => {}
                _ => wanted.push((appid, ArtKind::Icon)),
            }
        }
        if let Some(banner) = self.download_banner {
            wanted.extend([ArtKind::Hero, ArtKind::Logo, ArtKind::Cover].map(|kind| (banner.appid, kind)));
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

        // The banner: the download in progress with its speeds, or the one
        // last paused until another starts. It isn't listed again below.
        let banner = self
            .download_banner
            .and_then(|b| self.installs.get(&b.appid).map(|state| (b.appid, state)));
        let off_banner = |&(appid, _): &(u32, &InstallState)| banner.is_none_or(|(id, _)| id != appid);
        if let Some((appid, state)) = banner {
            page = page.push(self.active_card(appid, state, true));
        }
        // One game downloads at a time, so this is only in case.
        for &(appid, state) in active.iter().filter(|a| off_banner(a)) {
            page = page.push(self.active_card(appid, state, false));
        }
        let queued: Vec<_> = queued.into_iter().filter(|a| off_banner(a)).collect();
        let paused: Vec<_> = paused.into_iter().filter(|a| off_banner(a)).collect();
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

    /// The download in progress, as a banner: its picture with the logo,
    /// fading into a panel with the progress and the pause button. With
    /// `with_speed`, the speed graph runs along the foot of the picture and
    /// the panel shows the speeds. The panel goes under the picture when the
    /// page is narrow.
    fn active_card<'a>(&'a self, appid: u32, state: &'a InstallState, with_speed: bool) -> Element<'a, Message> {
        let art = |kind| self.art.get(&(appid, kind));
        let backdrop: Element<'a, Message> = match art(ArtKind::Hero).or(art(ArtKind::Cover)) {
            Some(handle) => image(handle)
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
        let title: Element<'a, Message> = match art(ArtKind::Logo) {
            Some(handle) => image(handle).height(64).content_fit(ContentFit::ScaleDown).into(),
            None => text(self.app_name(appid)).size(theme::SECTION).font(theme::BOLD).into(),
        };

        let beside = self.page_width() >= SIDE_BY_SIDE_WIDTH;
        let mut over = column![container(title).max_width(260).padding([16, 16])].height(Fill);
        if with_speed {
            over = over.push(space().height(Fill)).push(
                canvas(speed::Graph {
                    history: &self.speed,
                    limit: self.bandwidth_limit,
                    cache: &self.speed_graph,
                })
                .width(Fill)
                .height(GRAPH_HEIGHT),
            );
        }
        let mut picture = stack![
            backdrop,
            container(space())
                .width(Fill)
                .height(HERO_HEIGHT)
                .style(theme::hero_fade),
        ]
        .width(Fill)
        .height(HERO_HEIGHT);
        if beside {
            picture = picture.push(row![
                space().width(Fill),
                container(space())
                    .width(SIDE_FADE)
                    .height(HERO_HEIGHT)
                    .style(theme::hero_side_fade),
            ]);
        }
        let picture = picture.push(over);

        let (done, total) = self
            .download_banner
            .filter(|b| b.appid == appid)
            .map_or((0, 0), |b| (b.done, b.total));
        let so_far = if total > 0 {
            format!("{} of {}", human_size(done), human_size(total))
        } else {
            String::new()
        };
        let (status, percent, detail): (Cow<'a, str>, f32, String) = match state {
            InstallState::Downloading { done, total, rate, .. } | InstallState::Verifying { done, total, rate, .. } => {
                let left = total.saturating_sub(*done);
                let eta = if *rate > 0 {
                    format!(" · {} left", duration(left / rate))
                } else {
                    String::new()
                };
                // A check reads files: its speed is a disk read, so it goes in
                // this line. A download's speed is in the speed figures, or
                // here when the card has none.
                let speed = match state {
                    InstallState::Verifying { .. } => format!(" · {}/s", human_size(*rate)),
                    InstallState::Downloading { network_rate, .. } if !with_speed => {
                        format!(" · {}/s", human_size(*network_rate))
                    }
                    _ => String::new(),
                };
                let (status, found): (Cow<'a, str>, String) = match state {
                    InstallState::Verifying { damaged: 0, .. } => ("Checking files".into(), String::new()),
                    InstallState::Verifying { damaged, .. } => (
                        "Checking files".into(),
                        format!(" · {} so far", crate::library::damaged_files(*damaged)),
                    ),
                    InstallState::Downloading {
                        repairing: Some(count), ..
                    } => (
                        format!("Repairing {}", crate::library::damaged_files(*count)).into(),
                        String::new(),
                    ),
                    _ => ("Downloading".into(), String::new()),
                };
                (
                    status,
                    crate::library::percent(*done, *total),
                    format!("{} of {}{speed}{eta}{found}", human_size(*done), human_size(*total)),
                )
            }
            InstallState::Preparing => ("Preparing".into(), 0.0, "Fetching the file list and keys…".to_owned()),
            // On the banner while paused or waiting to resume: as far as it got.
            // The reason can be a long error: it goes in a tooltip.
            InstallState::Paused(_) => ("Paused".into(), crate::library::percent(done, total), so_far),
            _ => ("Queued".into(), crate::library::percent(done, total), so_far),
        };
        let downloading = matches!(state, InstallState::Downloading { .. });

        let mut info = column![].spacing(8).padding(16).height(HERO_HEIGHT);
        info = if with_speed {
            info.push(self.speed_figures(downloading))
        } else {
            info.push(text(self.app_name(appid)).size(theme::BODY_SIZE).font(theme::SEMIBOLD))
        };
        let (action, tip, message) = if matches!(state, InstallState::Paused(_)) {
            (icons::PLAY, "Resume", Message::Install(appid))
        } else {
            (icons::PAUSE, "Pause", Message::Pause(appid))
        };
        let action = hint(
            button(icon(action, 16))
                .padding(10)
                .style(theme::primary)
                .on_press(message),
            tip,
        );
        // One line, whatever its length; a pause for a reason other than
        // the pause button says why in a tooltip.
        let status_text = text(status).size(theme::META).font(theme::MEDIUM).style(theme::muted);
        let status_row = match state {
            InstallState::Paused(reason) if reason != "Paused" => row![
                hint(
                    row![
                        icon(icons::ALERT, 12).style(theme::colored(theme::WARNING)),
                        status_text
                    ]
                    .spacing(6)
                    .align_y(Center),
                    reason.as_str(),
                ),
                space().width(Fill),
            ],
            _ => row![one_line(status_text)],
        };
        let info = info
            .push(space().height(Fill))
            .push(
                if !matches!(state, InstallState::Preparing) && percent > 0.0 {
                    status_row.push(text(format!("{percent:.0}%")).size(theme::META).font(theme::MEDIUM))
                } else {
                    status_row
                }
                .spacing(8)
                .align_y(Center),
            )
            .push(progress_bar(0.0..=100.0, percent).girth(4).style(theme::progress))
            .push(row![note(detail).width(Fill), action].spacing(12).align_y(Center));
        let info = container(info).style(theme::hero_panel);

        // The picture fades into the panel's colour at its foot and, beside
        // the panel, at its right edge, so the two read as one banner.
        let content: Element<'a, Message> = if beside {
            row![container(picture).width(Fill), info.width(INFO_WIDTH)].into()
        } else {
            column![picture, info.width(Fill)].into()
        };
        let card = container(content).clip(true).style(theme::card);
        context_menu(u64::from(appid), card, move || self.download_menu(appid))
    }

    /// The download speed now and at its peak, the disk write speed, and the
    /// bandwidth limit if one is set, each keyed to its part of the graph.
    /// Unless `live`, nothing is arriving now: the speeds read 0 while the
    /// graph and the peak keep the last minutes.
    fn speed_figures(&self, live: bool) -> Element<'_, Message> {
        let now = self.speed.current().filter(|_| live).unwrap_or_default();
        let bar = || key(4.0, 10.0, speed::DOWNLOAD_COLOR);
        let mut figures = row![
            figure(bar(), "Network", now.download),
            figure(bar(), "Peak", self.speed.peak().download),
            figure(key(12.0, 2.0, speed::DISK_COLOR), "Disk", now.disk),
        ]
        .spacing(20);
        if self.bandwidth_limit > 0 {
            figures = figures.push(figure(key(12.0, 1.0, theme::FAINT), "Limit", self.bandwidth_limit));
        }
        figures.wrap().vertical_spacing(8).into()
    }

    /// The small icon of a game, or a tile in its colour.
    fn small_icon<'a>(&'a self, appid: u32) -> Element<'a, Message> {
        match self.art.get(&(appid, ArtKind::Icon)) {
            Some(handle) => image(handle)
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
        let row = container(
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
        .padding([6, 8]);
        context_menu(u64::from(appid), row, move || self.download_menu(appid))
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

/// The download the banner shows, with its progress as last seen: the
/// client doesn't say how far a paused download got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Banner {
    /// The game it shows.
    pub appid: u32,
    /// How far its download or file check got, in bytes, when last seen in
    /// progress: shown while it is paused or waiting to resume.
    pub done: u64,
    pub total: u64,
}

/// Which download the banner shows once the installs have changed. A game
/// preparing, downloading or having its files checked takes it; with none,
/// the game it showed keeps it while paused or waiting to resume, until
/// another game starts. (A paused file check leaves the game installed, so
/// it leaves the banner for the Paused list.)
pub fn next_banner(previous: Option<Banner>, installs: &HashMap<u32, InstallState>) -> Option<Banner> {
    let running = |state: &InstallState| {
        matches!(
            state,
            InstallState::Downloading { .. } | InstallState::Verifying { .. } | InstallState::Preparing
        )
    };
    let first = |keep: fn(&InstallState) -> bool| {
        installs
            .iter()
            .filter(|(_, state)| keep(state))
            .map(|(&appid, _)| appid)
            .min()
    };
    let appid = previous
        .map(|b| b.appid)
        .filter(|appid| installs.get(appid).is_some_and(running))
        .or_else(|| first(|s| matches!(s, InstallState::Downloading { .. } | InstallState::Verifying { .. })))
        .or_else(|| first(|s| matches!(s, InstallState::Preparing)));
    let Some(appid) = appid else {
        return previous.filter(|b| {
            matches!(
                installs.get(&b.appid),
                Some(InstallState::Paused(_) | InstallState::Queued)
            )
        });
    };
    let (done, total) = match installs.get(&appid) {
        Some(&InstallState::Downloading { done, total, .. } | &InstallState::Verifying { done, total, .. }) => {
            (done, total)
        }
        _ => previous
            .filter(|b| b.appid == appid)
            .map_or((0, 0), |b| (b.done, b.total)),
    };
    Some(Banner { appid, done, total })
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

/// One speed: its key and name in caps above its value.
fn figure<'a>(key: Element<'a, Message>, label: &'a str, bytes_per_sec: u64) -> Element<'a, Message> {
    column![
        row![key, caps(label)].spacing(6).align_y(Center),
        text(format!("{}/s", human_size(bytes_per_sec)))
            .size(theme::BODY_SIZE)
            .font(theme::SEMIBOLD),
    ]
    .spacing(2)
    .into()
}

/// A small block in a graph's colour, standing for its bars or its line.
fn key<'a>(width: f32, height: f32, color: iced::Color) -> Element<'a, Message> {
    container(space())
        .width(width)
        .height(height)
        .style(theme::swatch(color))
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn downloading(done: u64) -> InstallState {
        InstallState::Downloading {
            done,
            total: 100,
            rate: 1,
            network_rate: 1,
            repairing: None,
        }
    }

    fn installs(states: impl IntoIterator<Item = (u32, InstallState)>) -> HashMap<u32, InstallState> {
        states.into_iter().collect()
    }

    fn banner(appid: u32, done: u64) -> Option<Banner> {
        Some(Banner {
            appid,
            done,
            total: 100,
        })
    }

    #[test]
    fn banner_follows_the_download() {
        assert_eq!(next_banner(None, &installs([(1, downloading(30))])), banner(1, 30));
        assert_eq!(
            next_banner(banner(1, 30), &installs([(1, downloading(40))])),
            banner(1, 40)
        );
    }

    #[test]
    fn paused_download_keeps_the_banner_and_its_progress() {
        let paused = installs([(1, InstallState::Paused("Paused".into()))]);
        assert_eq!(next_banner(banner(1, 40), &paused), banner(1, 40));
        // Resuming: queued, then preparing again, still at 40.
        assert_eq!(
            next_banner(banner(1, 40), &installs([(1, InstallState::Queued)])),
            banner(1, 40)
        );
        assert_eq!(
            next_banner(banner(1, 40), &installs([(1, InstallState::Preparing)])),
            banner(1, 40)
        );
    }

    #[test]
    fn another_download_takes_the_banner() {
        let states = installs([(1, InstallState::Paused("Paused".into())), (2, InstallState::Preparing)]);
        assert_eq!(
            next_banner(banner(1, 40), &states),
            Some(Banner {
                appid: 2,
                done: 0,
                total: 0
            })
        );
    }

    #[test]
    fn banner_goes_when_the_game_installs_or_fails() {
        let installed = installs([(
            1,
            InstallState::Installed {
                update_available: false,
                windows_build: false,
            },
        )]);
        assert_eq!(next_banner(banner(1, 100), &installed), None);
        let failed = installs([(1, InstallState::Failed("Disk full".into()))]);
        assert_eq!(next_banner(banner(1, 40), &failed), None);
    }

    #[test]
    fn a_file_check_takes_the_banner() {
        let checking = installs([(
            2,
            InstallState::Verifying {
                done: 10,
                total: 100,
                rate: 1,
                damaged: 0,
            },
        )]);
        assert_eq!(next_banner(None, &checking), banner(2, 10));
    }

    #[test]
    fn a_paused_game_alone_gets_no_banner() {
        // Paused before the app started: nothing has shown it yet.
        assert_eq!(
            next_banner(None, &installs([(1, InstallState::Paused("Paused".into()))])),
            None
        );
    }

    #[test]
    fn durations_read_naturally() {
        assert_eq!(duration(40), "40 s");
        assert_eq!(duration(720), "12 min");
        assert_eq!(duration(11_100), "3 h 05 min");
        assert_eq!(duration(187_200), "2 d 4 h");
        assert_eq!(duration(u64::MAX), "more than a month");
    }
}
