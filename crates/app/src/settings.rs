//! The settings page: what rusty-vapor found on this computer, and the
//! settings to come.

use iced::widget::{button, column, container, row, scrollable, space, text, text_input};
use iced::{Center, Color, Element, Fill};

use crate::library::note;
use crate::ui::{caps, icon, icon_label, page_title, soon, tag};
use crate::{App, Message, icons, theme};

impl App {
    pub(crate) fn settings_view(&self) -> Element<'_, Message> {
        let info = &self.launch_info;

        // Library
        let folder = steam_core::dirs::library_dir().map_or_else(
            || "No folder: the data directory couldn't be found".to_owned(),
            |p| p.display().to_string(),
        );
        let library = section(
            icons::HARD_DRIVE,
            "Library",
            column![
                setting(
                    "Library folder",
                    "Where games are installed. rusty-vapor never writes into the official client's folders.",
                    // A path has no spaces to break at, so it breaks anywhere.
                    text(folder)
                        .size(theme::META)
                        .font(theme::MEDIUM)
                        .wrapping(text::Wrapping::WordOrGlyph)
                        .into(),
                ),
                setting(
                    "More folders",
                    "Install games on another drive.",
                    row![
                        button(icon_label(icons::PLUS, "Add folder", 13))
                            .padding([5, 12])
                            .style(theme::quiet),
                        soon()
                    ]
                    .spacing(10)
                    .align_y(Center)
                    .into(),
                ),
            ],
        );

        // Compatibility
        let tools: Element<'_, Message> = if info.compat_tools.is_empty() {
            note(if cfg!(target_os = "linux") {
                "No Proton found. Install one with the official client (or into compatibilitytools.d) and restart."
            } else {
                "Only needed on Linux."
            })
            .into()
        } else {
            column(info.compat_tools.iter().enumerate().map(|(i, tool)| {
                let mut line = row![text(tool).size(theme::META).wrapping(text::Wrapping::WordOrGlyph)]
                    .spacing(8)
                    .align_y(Center);
                if i == 0 {
                    line = line.push(tag("Default", theme::ACCENT_HOVER));
                }
                line.into()
            }))
            .spacing(6)
            .into()
        };
        let compatibility = section(
            icons::CPU,
            "Compatibility",
            column![setting(
                "Proton builds",
                "Found on this computer. Windows games start with the default unless their page says otherwise.",
                tools,
            )],
        );

        // Steamworks shim
        let (shim_state, shim_color) = if info.has_shim {
            ("Found", theme::IN_GAME)
        } else {
            ("Not found", theme::WARNING)
        };
        let steamworks = info.steamworks.len();
        let shim = section(
            icons::SHIELD_CHECK,
            "Steamworks shim",
            column![
                setting(
                    "steamclient shim",
                    "Stands in for the Steam client inside games, for sign-in, achievements and stats.",
                    tag(shim_state, shim_color),
                ),
                setting(
                    "Games that use it",
                    "Installed games that ship the Steamworks API.",
                    text(steamworks).size(theme::META).font(theme::MEDIUM).into(),
                ),
            ],
        );

        // Downloads
        let downloads = section(
            icons::DOWNLOAD,
            "Downloads",
            column![setting(
                "Bandwidth limit",
                "Cap the download speed.",
                row![
                    text_input("No limit", "")
                        .width(120)
                        .size(theme::META)
                        .padding([6, 10])
                        .style(theme::input),
                    text("MB/s").size(theme::META).style(theme::muted),
                    soon(),
                ]
                .spacing(10)
                .align_y(Center)
                .into(),
            )],
        );

        // Appearance
        let swatch = |color: Color, selected: bool| -> Element<'_, Message> {
            container(space())
                .width(22)
                .height(22)
                .style(move |_: &iced::Theme| container::Style {
                    background: Some(color.into()),
                    border: iced::border::rounded(11)
                        .color(if selected { theme::TEXT } else { Color::TRANSPARENT })
                        .width(2),
                    ..container::Style::default()
                })
                .into()
        };
        let swatches = row![
            swatch(theme::ACCENT, true),
            swatch(Color::from_rgb8(0x3b, 0x82, 0xf6), false),
            swatch(Color::from_rgb8(0x10, 0xb9, 0x81), false),
            swatch(Color::from_rgb8(0xf9, 0x73, 0x16), false),
            swatch(Color::from_rgb8(0xec, 0x48, 0x99), false),
            soon(),
        ]
        .spacing(10)
        .align_y(Center)
        .wrap()
        .vertical_spacing(8);
        let appearance = section(
            icons::SPARKLES,
            "Appearance",
            column![setting(
                "Accent colour",
                "The colour of buttons and highlights.",
                swatches.into()
            )],
        );

        // Account
        let name = match &self.friends.me {
            Some((name, _)) if !name.is_empty() => name.as_str(),
            _ => self.signed_in_as.as_deref().unwrap_or_default(),
        };
        let account = section(
            icons::USER,
            "Account",
            column![setting(
                "Signed in as",
                "The Steam account this computer is signed in to.",
                row![
                    text(name)
                        .size(theme::META)
                        .font(theme::MEDIUM)
                        .wrapping(text::Wrapping::WordOrGlyph),
                    button(icon_label(icons::LOG_OUT, "Sign out", 13))
                        .padding([5, 12])
                        .style(theme::quiet)
                        .on_press(Message::Logout),
                ]
                .spacing(14)
                .align_y(Center)
                .wrap()
                .vertical_spacing(8)
                .into(),
            )],
        );

        scrollable(
            column![
                page_title("Settings", Some("How rusty-vapor works on this computer".to_owned())),
                library,
                compatibility,
                shim,
                downloads,
                appearance,
                account,
            ]
            .spacing(24)
            .padding([28, 32])
            .max_width(900),
        )
        .height(Fill)
        .into()
    }
}

/// A caps header with an icon, above a card of settings.
fn section<'a>(code: char, title: &str, settings: iced::widget::Column<'a, Message>) -> Element<'a, Message> {
    column![
        row![icon(code, 14).style(theme::muted), caps(title)]
            .spacing(8)
            .align_y(Center),
        container(settings.spacing(18))
            .padding(16)
            .width(Fill)
            .style(theme::card),
    ]
    .spacing(10)
    .into()
}

/// One setting: its name and what it does on the left, its value on the right.
fn setting<'a>(label: &'a str, blurb: &'a str, value: Element<'a, Message>) -> Element<'a, Message> {
    row![
        column![
            text(label).size(theme::BODY_SIZE).font(theme::MEDIUM),
            text(blurb).size(12).style(theme::muted),
        ]
        .spacing(2)
        .width(iced::FillPortion(1)),
        container(value).width(iced::FillPortion(1)),
    ]
    .spacing(24)
    .align_y(iced::Top)
    .into()
}
