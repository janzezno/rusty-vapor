//! Small widgets that every page uses.

use std::path::Path;

use iced::widget::{Text, button, column, container, image, row, space, stack, text, tooltip};
use iced::{Center, Color, Element, Fill};
use steam_core::friends::{Presence, Status};

use crate::{Message, theme};

/// An icon from the icon font.
pub fn icon<'a>(code: char, size: impl Into<iced::Pixels>) -> Text<'a> {
    text(code.to_string()).font(theme::ICONS).size(size).line_height(1.0)
}

/// A small section label in capitals, like the official client's "TIME PLAYED".
pub fn caps<'a>(label: &str) -> Text<'a> {
    text(label.to_uppercase())
        .size(theme::CAPS)
        .font(theme::SEMIBOLD)
        .style(theme::muted)
}

/// An icon and a label side by side, for buttons.
pub fn icon_label<'a>(
    code: char,
    label: impl text::IntoFragment<'a>,
    size: impl Into<iced::Pixels> + Copy,
) -> Element<'a, Message> {
    row![icon(code, size), text(label).size(size).font(theme::MEDIUM)]
        .spacing(8)
        .align_y(Center)
        .into()
}

/// A button that is only an icon, with a tooltip naming what it does.
pub fn icon_button<'a>(code: char, tip: &'a str, message: Option<Message>) -> Element<'a, Message> {
    hint(
        button(icon(code, 16))
            .padding(8)
            .style(theme::ghost)
            .on_press_maybe(message),
        tip,
    )
}

/// `content`, with `details` shown on hover.
pub fn hint<'a>(content: impl Into<Element<'a, Message>>, details: &'a str) -> Element<'a, Message> {
    tooltip(
        content,
        container(text(details).size(theme::META))
            .padding([6, 10])
            .max_width(360)
            .style(theme::tooltip),
        tooltip::Position::Top,
    )
    .gap(6)
    .into()
}

/// A small coloured label, such as "Windows" or "Running".
pub fn tag<'a>(label: &'a str, color: Color) -> Element<'a, Message> {
    container(text(label).size(theme::CAPS).font(theme::SEMIBOLD))
        .padding([2, 8])
        .style(theme::pill(color))
        .into()
}

/// A count in a purple pill, for unread messages and waiting downloads.
/// Past 99 it says "99+", so the pill keeps its size.
pub fn count_badge<'a>(count: usize) -> Element<'a, Message> {
    let label = if count > 99 {
        "99+".to_owned()
    } else {
        count.to_string()
    };
    container(text(label).size(theme::CAPS).font(theme::SEMIBOLD))
        .padding([1, 7])
        .style(theme::dot(theme::ACCENT))
        .into()
}

/// Text kept to one line and cut at the edge of the space it gets, for
/// names that can be any length. iced draws no ellipsis, so put the full
/// text in a tooltip where it matters.
pub fn one_line<'a>(content: Text<'a>) -> Element<'a, Message> {
    container(content.wrapping(text::Wrapping::None))
        .width(Fill)
        .clip(true)
        .into()
}

/// The letter on an avatar or icon stand-in: the first letter or digit of
/// the name, so `[TAG] Name` gets `T` rather than `[`.
pub fn initial(name: &str) -> String {
    name.chars()
        .find(|c| c.is_alphanumeric())
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_default()
}

/// The "Coming later" pill on placeholders.
pub fn soon<'a>() -> Element<'a, Message> {
    tag("Coming later", theme::MUTED)
}

/// A block standing in for a feature that isn't built yet.
pub fn placeholder<'a>(code: char, title: &'a str, blurb: &'a str) -> Element<'a, Message> {
    container(
        column![
            row![
                icon(code, 18).style(theme::muted),
                text(title).size(theme::BODY_SIZE).font(theme::SEMIBOLD),
                space().width(Fill),
                soon(),
            ]
            .spacing(10)
            .align_y(Center),
            text(blurb).size(theme::META).style(theme::muted),
        ]
        .spacing(8),
    )
    .padding(16)
    .width(Fill)
    .style(theme::placeholder)
    .into()
}

/// A page's title, with an optional line under it.
pub fn page_title<'a>(title: &'a str, subtitle: Option<String>) -> Element<'a, Message> {
    let mut header = column![text(title).size(theme::TITLE).font(theme::BOLD)].spacing(2);
    if let Some(subtitle) = subtitle {
        header = header.push(text(subtitle).size(theme::META).style(theme::muted));
    }
    header.into()
}

/// The colour of a friend's status dot.
pub fn presence_color(presence: Presence) -> Color {
    match presence {
        Presence::InGame => theme::IN_GAME,
        Presence::Online => theme::ONLINE,
        Presence::Away | Presence::Busy => theme::WARNING,
        Presence::Offline => theme::FAINT,
    }
}

/// The colour of the player's own status dot.
pub fn status_color(status: Status) -> Color {
    match status {
        Status::Online => theme::ONLINE,
        Status::Away => theme::WARNING,
        Status::Invisible | Status::Offline => theme::FAINT,
    }
}

/// A round avatar, or the first letter of the name until it is downloaded,
/// with a status dot at its corner when `dot` is given.
pub fn avatar<'a>(path: Option<&Path>, name: &str, size: f32, dot: Option<Color>, dim: bool) -> Element<'a, Message> {
    let picture: Element<'a, Message> = match path {
        Some(path) => image(image::Handle::from_path(path))
            .width(size)
            .height(size)
            .border_radius(size / 2.0)
            .opacity(if dim { 0.45_f32 } else { 1.0 })
            .into(),
        None => {
            let letter = initial(name);
            let color = seeded_color(
                name.bytes()
                    .fold(0u64, |h, b| h.wrapping_mul(31).wrapping_add(u64::from(b))),
            );
            container(text(letter).size(size * 0.45).font(theme::SEMIBOLD))
                .center(size)
                .style(move |_| container::Style {
                    background: Some(color.into()),
                    border: iced::border::rounded(size / 2.0),
                    text_color: Some(Color::WHITE),
                    ..container::Style::default()
                })
                .into()
        }
    };
    let Some(color) = dot else { return picture };
    let d = (size * 0.34).max(10.0);
    stack![
        picture,
        container(container(space()).width(d).height(d).style(theme::dot(color)))
            .width(Fill)
            .height(Fill)
            .align_x(iced::Right)
            .align_y(iced::Bottom),
    ]
    .into()
}

/// A colour picked from `seed`, in the purple–blue–pink range of the theme,
/// for letter tiles and art placeholders.
pub fn seeded_color(seed: u64) -> Color {
    // Spread the seed so neighbouring ids get different hues.
    let mixed = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 40;
    let hue = 220.0 + (mixed % 120) as f32; // blue → purple → pink
    hsl(hue, 0.45, 0.38)
}

/// How long ago `then` was, for "Last played": "Just now", "3 hours ago",
/// "Yesterday", "5 days ago", "2 months ago". Both are Unix seconds.
pub fn ago(now: u64, then: u64) -> String {
    let ago = now.saturating_sub(then);
    let (count, unit) = match ago {
        0..3600 => return "Just now".into(),
        3600..86_400 => (ago / 3600, "hour"),
        86_400..172_800 => return "Yesterday".into(),
        172_800..2_592_000 => (ago / 86_400, "day"),
        2_592_000..31_536_000 => (ago / 2_592_000, "month"),
        _ => (ago / 31_536_000, "year"),
    };
    let s = if count == 1 { "" } else { "s" };
    format!("{count} {unit}{s} ago")
}

fn hsl(hue: f32, saturation: f32, lightness: f32) -> Color {
    let c = (1.0 - (2.0 * lightness - 1.0).abs()) * saturation;
    let h = (hue % 360.0) / 60.0;
    let x = c * (1.0 - (h % 2.0 - 1.0).abs());
    let (r, g, b) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = lightness - c / 2.0;
    Color::from_rgb(r + m, g + m, b + m)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hsl_matches_known_colours() {
        let red = hsl(0.0, 1.0, 0.5);
        assert!((red.r - 1.0).abs() < 1e-5 && red.g.abs() < 1e-5 && red.b.abs() < 1e-5);
        let blue = hsl(240.0, 1.0, 0.5);
        assert!(blue.r.abs() < 1e-5 && blue.g.abs() < 1e-5 && (blue.b - 1.0).abs() < 1e-5);
    }

    #[test]
    fn initials_skip_punctuation() {
        assert_eq!(initial("[TAG] name"), "T");
        assert_eq!(initial("élan"), "É");
        assert_eq!(initial("—"), "");
        assert_eq!(initial(""), "");
    }

    #[test]
    fn ago_text() {
        let now = 1_800_000_000;
        assert_eq!(ago(now, now), "Just now");
        assert_eq!(ago(now, now + 60), "Just now");
        assert_eq!(ago(now, now - 3600), "1 hour ago");
        assert_eq!(ago(now, now - 5 * 3600), "5 hours ago");
        assert_eq!(ago(now, now - 30 * 3600), "Yesterday");
        assert_eq!(ago(now, now - 3 * 86_400), "3 days ago");
        assert_eq!(ago(now, now - 40 * 86_400), "1 month ago");
        assert_eq!(ago(now, now - 800 * 86_400), "2 years ago");
    }

    #[test]
    fn seeded_colours_differ_for_neighbours() {
        assert_ne!(seeded_color(10), seeded_color(11));
    }
}
