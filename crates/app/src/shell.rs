//! The frame around every page once signed in: the nav rail on the left and
//! the status bar along the bottom. Also the pages that aren't built yet.

use std::path::Path;

use iced::widget::{button, column, container, progress_bar, row, scrollable, space, text};
use iced::{Center, Color, Element, Fill};
use steam_core::friends::Status;
use steam_core::installer::InstallState;

use crate::ui::{avatar, icon, icon_button, page_title, placeholder, status_color};
use crate::{Message, icons, theme};

const RAIL_WIDTH: f32 = 208.0;

/// The pages the nav rail switches between.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Library,
    /// One game's page.
    Game(u32),
    Store,
    Downloads,
    Settings,
}

/// Who is signed in, for the account chip at the bottom of the rail.
pub struct Account<'a> {
    pub name: &'a str,
    pub avatar: Option<&'a Path>,
    pub status: Status,
}

pub fn rail<'a>(current: Page, account: Account<'a>, downloads: usize) -> Element<'a, Message> {
    let logo = row![
        container(icon(icons::GAMEPAD, 18))
            .center(34)
            .style(|_| container::Style {
                background: Some(theme::ACCENT.into()),
                border: iced::border::rounded(9),
                text_color: Some(Color::WHITE),
                ..container::Style::default()
            }),
        text("rusty-vapor").size(17).font(theme::BOLD),
    ]
    .spacing(10)
    .align_y(Center);

    let entry = |code: char, label: &'a str, page: Page, badge: Option<usize>| {
        let mut line = row![icon(code, 18), text(label).size(theme::BODY_SIZE).font(theme::MEDIUM)]
            .spacing(12)
            .align_y(Center);
        if let Some(count) = badge.filter(|&n| n > 0) {
            line = line.push(space().width(Fill)).push(
                container(text(count).size(theme::CAPS).font(theme::SEMIBOLD))
                    .padding([1, 7])
                    .style(theme::dot(theme::ACCENT)),
            );
        }
        button(line)
            .width(Fill)
            .padding([9, 12])
            .style(theme::nav(current == page))
            .on_press(Message::Navigate(page))
    };

    let nav = column![
        entry(icons::LIBRARY, "Library", Page::Library, None),
        entry(icons::STORE, "Store", Page::Store, None),
        entry(icons::DOWNLOAD, "Downloads", Page::Downloads, Some(downloads)),
        entry(icons::SETTINGS, "Settings", Page::Settings, None),
    ]
    .spacing(4);

    let chip = button(
        row![
            avatar(
                account.avatar,
                account.name,
                34.0,
                Some(status_color(account.status)),
                false
            ),
            column![
                text(account.name)
                    .size(14)
                    .font(theme::SEMIBOLD)
                    .wrapping(text::Wrapping::None),
                text(account.status.to_string()).size(12).style(theme::muted),
            ]
            .spacing(1)
            .width(Fill),
        ]
        .spacing(10)
        .align_y(Center),
    )
    .padding(6)
    .width(Fill)
    .style(theme::list_row)
    .on_press(Message::Navigate(Page::Settings));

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
        Some((name, InstallState::Downloading { done, total, rate })) => {
            let percent = *done as f64 * 100.0 / (*total).max(1) as f64;
            row![
                icon(icons::DOWNLOAD, 15).style(theme::colored(theme::ACCENT_HOVER)),
                text(name)
                    .size(theme::META)
                    .font(theme::MEDIUM)
                    .wrapping(text::Wrapping::None),
                progress_bar(0.0..=100.0, percent as f32)
                    .length(140)
                    .girth(4)
                    .style(theme::progress),
                text(format!("{percent:.0}% · {}/s", crate::library::human_size(*rate)))
                    .size(12)
                    .style(theme::muted),
            ]
            .spacing(10)
            .align_y(Center)
            .into()
        }
        Some((name, _)) => row![
            icon(icons::LOADER, 15).style(theme::muted),
            text(format!("Preparing {name}…")).size(theme::META).style(theme::muted),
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
        friends = friends.push(
            container(text(unread).size(theme::CAPS).font(theme::SEMIBOLD))
                .padding([1, 7])
                .style(theme::dot(theme::ACCENT)),
        );
    }
    let friends = button(friends)
        .padding([6, 10])
        .style(theme::nav(friends_open))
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

/// A page that is all placeholders for now.
pub fn stub<'a>(title: &'a str, subtitle: &'a str, blocks: Vec<(char, &'a str, &'a str)>) -> Element<'a, Message> {
    let blocks = column(
        blocks
            .into_iter()
            .map(|(code, title, blurb)| placeholder(code, title, blurb)),
    )
    .spacing(12);
    scrollable(
        column![page_title(title, Some(subtitle.to_owned())), blocks]
            .spacing(24)
            .padding([28, 32])
            .max_width(900),
    )
    .height(Fill)
    .into()
}

pub fn store<'a>() -> Element<'a, Message> {
    stub(
        "Store",
        "Browsing and buying games",
        vec![
            (icons::SPARKLES, "Featured", "A banner of featured games and sales."),
            (icons::STORE, "Browse", "Shelves of new, popular and recommended games."),
            (icons::HEART, "Wishlist", "Games you've saved for later."),
        ],
    )
}

pub fn downloads<'a>() -> Element<'a, Message> {
    stub(
        "Downloads",
        "What's downloading and what's next",
        vec![
            (icons::GAUGE, "Speed", "A graph of the download speed."),
            (
                icons::DOWNLOAD,
                "Queue",
                "Every queued, paused and finished download, with controls.",
            ),
        ],
    )
}

pub fn settings<'a>() -> Element<'a, Message> {
    stub(
        "Settings",
        "How rusty-vapor works on this computer",
        vec![
            (icons::HARD_DRIVE, "Library folders", "Where games are installed."),
            (
                icons::CPU,
                "Compatibility",
                "The Proton version Windows games start with.",
            ),
            (icons::DOWNLOAD, "Downloads", "Bandwidth limits and download times."),
            (icons::SPARKLES, "Appearance", "Accent colour and the library's look."),
        ],
    )
}
