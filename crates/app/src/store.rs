//! The store page: only a frame for now. It makes no network calls.

use iced::widget::{column, container, row, scrollable, space, text};
use iced::{Center, Element, Fill};

use crate::ui::{caps, icon, page_title, soon};
use crate::{Message, icons, theme};

const CAPSULE_WIDTH: f32 = 184.0;
const CAPSULE_HEIGHT: f32 = 86.0;

pub fn view<'a>() -> Element<'a, Message> {
    let banner = container(
        row![
            icon(icons::SPARKLES, 18).style(theme::colored(theme::ACCENT_HOVER)),
            column![
                text("The store is coming later").size(theme::BODY_SIZE).font(theme::SEMIBOLD),
                text("Browsing, wishlists and buying will live here. For now, buy games on the Steam website; they show up in your library on their own.")
                    .size(theme::META)
                    .style(theme::muted),
            ]
            .spacing(2)
            .width(Fill),
            soon(),
        ]
        .spacing(14)
        .align_y(Center),
    )
    .padding(16)
    .width(Fill)
    .style(theme::card);

    // The featured carousel: a big frame with arrows and page dots.
    let arrow = |code| {
        container(icon(code, 18).style(theme::faint))
            .center(36)
            .style(theme::dot(theme::RAISED))
    };
    let dots = row((0..5).map(|i| {
        container(space())
            .width(if i == 0 { 18 } else { 6 })
            .height(6)
            .style(theme::dot(if i == 0 { theme::ACCENT } else { theme::BORDER }))
            .into()
    }))
    .spacing(6);
    let carousel = column![
        container(
            row![
                arrow(icons::CHEVRON_LEFT),
                space().width(Fill),
                arrow(icons::CHEVRON_RIGHT)
            ]
            .align_y(Center)
            .padding([0, 12])
        )
        .width(Fill)
        .height(260)
        .center_y(260)
        .style(theme::placeholder),
        container(dots).center_x(Fill),
    ]
    .spacing(12);

    scrollable(
        column![
            page_title("Store", Some("Browsing and buying games".to_owned())),
            banner,
            carousel,
            shelf("New & trending"),
            shelf("Specials"),
        ]
        .spacing(24)
        .padding([28, 32])
        .max_width(1100),
    )
    .height(Fill)
    .into()
}

/// A caps title over a row of grey capsules.
fn shelf<'a>(title: &str) -> Element<'a, Message> {
    let capsule = || {
        column![
            container(space())
                .width(CAPSULE_WIDTH)
                .height(CAPSULE_HEIGHT)
                .style(theme::placeholder),
            container(space())
                .width(CAPSULE_WIDTH * 0.7)
                .height(10)
                .style(theme::placeholder),
            container(space()).width(48).height(10).style(theme::placeholder),
        ]
        .spacing(8)
        .into()
    };
    column![caps(title), row((0..4).map(|_| capsule())).spacing(16)]
        .spacing(12)
        .into()
}
