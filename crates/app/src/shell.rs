//! The frame around every page once signed in: the nav rail on the left and
//! the status bar along the bottom.

use std::path::Path;

use iced::widget::{button, column, container, pick_list, progress_bar, row, space, text};
use iced::{Center, Element, Fill};
use steam_core::friends::Status;
use steam_core::installer::InstallState;

use crate::ui::{avatar, count_badge, hint, icon, icon_button, one_line, status_color};
use crate::{Message, icons, theme};

pub const RAIL_WIDTH: f32 = 208.0;

/// The pages the nav rail switches between.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Library,
    /// One game's page.
    Game(u32),
    Downloads,
    Settings,
}

/// Who is signed in, for the account chip at the bottom of the rail, where
/// the status is also set.
pub struct Account<'a> {
    pub name: &'a str,
    pub avatar: Option<&'a Path>,
    pub status: Status,
}

pub fn rail<'a>(current: Page, account: Account<'a>, downloads: usize) -> Element<'a, Message> {
    // Just the name: purple is kept for what is selected and what to do.
    let logo = container(text("rusty-vapor").size(17).font(theme::BOLD)).padding([7, 12]);

    let entry = |code: char, label: &'a str, page: Page, badge: Option<usize>| {
        let mut line = row![icon(code, 18), text(label).size(theme::BODY_SIZE).font(theme::MEDIUM)]
            .spacing(12)
            .align_y(Center);
        if let Some(count) = badge.filter(|&n| n > 0) {
            line = line.push(space().width(Fill)).push(count_badge(count));
        }
        button(line)
            .width(Fill)
            .padding([9, 12])
            .style(theme::nav(current == page))
            .on_press(Message::Navigate(page))
    };

    let nav = column![
        entry(icons::LIBRARY, "Library", Page::Library, None),
        entry(icons::DOWNLOAD, "Downloads", Page::Downloads, Some(downloads)),
        entry(icons::SETTINGS, "Settings", Page::Settings, None),
    ]
    .spacing(4);

    // The one place the player's own account shows: who, and how others see them.
    let chip = row![
        avatar(
            account.avatar,
            account.name,
            34.0,
            Some(status_color(account.status)),
            false
        ),
        column![
            hint(
                one_line(text(account.name).size(14).font(theme::SEMIBOLD)),
                account.name
            ),
            pick_list(Status::ALL, Some(account.status), Message::SetStatus)
                .text_size(12)
                .padding([2, 8])
                .style(theme::select),
        ]
        .spacing(3)
        .width(Fill),
    ]
    .spacing(10)
    .padding(6)
    .align_y(Center);

    let bottom = row![chip, icon_button(icons::LOG_OUT, "Sign out", Some(Message::Logout))]
        .spacing(4)
        .align_y(Center);

    container(column![logo, space().height(20), nav, space().height(Fill), bottom].spacing(4))
        .width(RAIL_WIDTH)
        .height(Fill)
        .padding([20, 14])
        .style(theme::chrome)
        .into()
}

/// What the status bar says about downloads.
pub struct DownloadSummary<'a> {
    /// The download in progress: its name and state.
    pub active: Option<(&'a str, &'a InstallState)>,
    /// Others waiting their turn.
    pub queued: usize,
}

pub fn status_bar<'a>(downloads: DownloadSummary<'a>, unread: u32, friends_open: bool) -> Element<'a, Message> {
    let summary: Element<'a, Message> = match downloads.active {
        Some((
            name,
            state @ (InstallState::Downloading { done, total, rate, .. }
            | InstallState::Verifying { done, total, rate, .. }),
        )) => {
            let percent = crate::library::percent(*done, *total);
            let glyph = if matches!(state, InstallState::Verifying { .. }) {
                icons::SHIELD_CHECK
            } else {
                icons::DOWNLOAD
            };
            row![
                icon(glyph, 15).style(theme::colored(theme::ACCENT_HOVER)),
                container(one_line(text(name).size(theme::META).font(theme::MEDIUM))).max_width(260),
                progress_bar(0.0..=100.0, percent)
                    .length(140)
                    .girth(4)
                    .style(theme::progress),
                text(crate::library::progress_note(state, percent, *rate))
                    .size(12)
                    .style(theme::muted),
            ]
            .spacing(10)
            .align_y(Center)
            .into()
        }
        Some((name, _)) => row![
            icon(icons::LOADER, 15).style(theme::muted),
            container(one_line(
                text(format!("Preparing {name}…")).size(theme::META).style(theme::muted)
            ))
            .max_width(320),
        ]
        .spacing(10)
        .align_y(Center)
        .into(),
        None if downloads.queued > 0 => text(format!("{} queued", downloads.queued))
            .size(theme::META)
            .style(theme::muted)
            .into(),
        None => row![
            icon(icons::DOWNLOAD, 15).style(theme::faint),
            text("No downloads").size(theme::META).style(theme::faint),
        ]
        .spacing(10)
        .align_y(Center)
        .into(),
    };
    let summary = button(summary)
        .padding([6, 10])
        .style(theme::ghost)
        .on_press(Message::Navigate(Page::Downloads));

    let mut friends = row![
        icon(icons::USERS, 16),
        text("Friends & chat").size(theme::META).font(theme::MEDIUM)
    ]
    .spacing(8)
    .align_y(Center);
    if unread > 0 {
        friends = friends.push(count_badge(unread as usize));
    }
    let friends = button(friends)
        .padding([6, 10])
        .style(theme::toggle(friends_open))
        .on_press(Message::ToggleFriends);

    container(row![summary, space().width(Fill), friends].align_y(Center))
        .width(Fill)
        .padding([4, 12])
        .style(|_| container::Style {
            background: Some(theme::BG.into()),
            border: iced::border::width(0),
            text_color: Some(theme::TEXT),
            ..container::Style::default()
        })
        .into()
}
