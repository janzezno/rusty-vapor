//! Colours, fonts and widget styles. Other modules use these instead of
//! naming colours themselves, so the look stays in one place.

use std::f32::consts::PI;
use std::sync::LazyLock;

use iced::theme::{Palette, palette};
use iced::widget::checkbox as check;
use iced::widget::{button, container, pick_list, progress_bar, text, text_input};
use iced::{Background, Color, Font, Gradient, Shadow, Theme, Vector, border, font, gradient};

const fn hex(rgb: u32) -> Color {
    Color::from_rgb8((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

/// The window and the nav rail.
pub const BG: Color = hex(0x0f0d17);
/// The top of a page; it fades into `SURFACE_LOW`.
pub const SURFACE: Color = hex(0x1b1726);
pub const SURFACE_LOW: Color = hex(0x15121e);
/// Cards, inputs and anything that sits on a page.
pub const RAISED: Color = hex(0x262137);
pub const RAISED_HOVER: Color = hex(0x312a47);
pub const BORDER: Color = hex(0x352f4d);
pub const TEXT: Color = hex(0xeceaf3);
pub const MUTED: Color = hex(0x9c97b3);
/// Hints and disabled text; still 4.5:1 on every surface but `RAISED`.
pub const FAINT: Color = hex(0x86819f);
pub const ACCENT: Color = hex(0x8b5cf6);
pub const ACCENT_HOVER: Color = hex(0xa78bfa);
pub const ACCENT_PRESSED: Color = hex(0x6d28d9);
/// The fill of a primary button: dark enough for white text at 5.7:1
/// (`ACCENT` only manages 4.2:1).
const ACCENT_FILL: Color = hex(0x7c3aed);
const PLAY_FROM: Color = hex(0x7c3aed);
const PLAY_TO: Color = hex(0x9333ea);
// Purple is the call to action: the main buttons, the current page and counts
// that want attention. What is selected or hovered stays neutral, so the
// accent keeps its meaning. The colours below each mean one thing, everywhere
// they appear.

/// Playing: friends in a game, a game that is running, a check that passed.
pub const IN_GAME: Color = hex(0x86efac);
/// Online friends and the player's own online status; nothing else.
pub const ONLINE: Color = hex(0x7dd3fc);
/// Facts about a build, such as "Windows": worth seeing, not a state.
pub const PLATFORM: Color = hex(0xd4cfe6);
pub const WARNING: Color = hex(0xfbbf24);
pub const DANGER: Color = hex(0xf87171);

pub const RADIUS: f32 = 6.0;
pub const PANEL_RADIUS: f32 = 10.0;
/// The gap between the window's panels (page, friends) and around them.
pub const GUTTER: f32 = 8.0;

/// Type scale.
pub const TITLE: f32 = 28.0;
pub const SECTION: f32 = 20.0;
pub const BODY_SIZE: f32 = 15.0;
pub const META: f32 = 13.0;
pub const CAPS: f32 = 11.0;

/// The fonts to load at start-up: Inter in four weights, and the icons.
pub const FONTS: [&[u8]; 5] = [
    include_bytes!("../assets/fonts/Inter-Regular.ttf"),
    include_bytes!("../assets/fonts/Inter-Medium.ttf"),
    include_bytes!("../assets/fonts/Inter-SemiBold.ttf"),
    include_bytes!("../assets/fonts/Inter-Bold.ttf"),
    include_bytes!("../assets/fonts/lucide.ttf"),
];

pub const BODY: Font = Font::with_name("Inter");
pub const MEDIUM: Font = Font {
    weight: font::Weight::Medium,
    ..BODY
};
pub const SEMIBOLD: Font = Font {
    weight: font::Weight::Semibold,
    ..BODY
};
pub const BOLD: Font = Font {
    weight: font::Weight::Bold,
    ..BODY
};
pub const ICONS: Font = Font::with_name("lucide");

static THEME: LazyLock<Theme> = LazyLock::new(|| {
    let palette = Palette {
        background: SURFACE,
        text: TEXT,
        primary: ACCENT,
        success: IN_GAME,
        warning: WARNING,
        danger: DANGER,
    };
    Theme::custom_with_fn("rusty-vapor", palette, |palette| {
        let mut extended = palette::Extended::generate(palette);
        // Built-in styles (scrollbars, checkboxes, menus) read these.
        extended.background.weak = palette::Pair::new(RAISED, TEXT);
        extended.background.strong = palette::Pair::new(BORDER, TEXT);
        extended.primary.base = palette::Pair::new(ACCENT, Color::WHITE);
        extended.primary.strong = palette::Pair::new(ACCENT_HOVER, Color::WHITE);
        extended.primary.weak = palette::Pair::new(ACCENT_PRESSED, Color::WHITE);
        extended
    })
});

pub fn theme() -> Theme {
    THEME.clone()
}

/// The window behind everything.
pub fn app_style(_theme: &Theme) -> iced::theme::Style {
    iced::theme::Style {
        background_color: BG,
        text_color: TEXT,
    }
}

fn vertical(from: Color, to: Color) -> Background {
    // In iced an angle of π runs top to bottom.
    Background::Gradient(Gradient::Linear(
        gradient::Linear::new(PI).add_stop(0.0, from).add_stop(1.0, to),
    ))
}

// Containers.

/// A page: a rounded panel lifted off the window, fading slightly from top
/// to bottom.
pub fn page(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(vertical(SURFACE, SURFACE_LOW)),
        border: border::rounded(PANEL_RADIUS),
        text_color: Some(TEXT),
        ..container::Style::default()
    }
}

/// A side panel (friends): a step below the page, so the page leads.
pub fn side_panel(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(SURFACE_LOW.into()),
        border: border::rounded(PANEL_RADIUS),
        text_color: Some(TEXT),
        ..container::Style::default()
    }
}

/// The nav rail and the status bar: the window itself.
pub fn chrome(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(BG.into()),
        text_color: Some(TEXT),
        ..container::Style::default()
    }
}

/// Something raised off the page: a card or a panel.
pub fn card(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(RAISED.into()),
        border: border::rounded(PANEL_RADIUS).color(BORDER).width(1),
        text_color: Some(TEXT),
        ..container::Style::default()
    }
}

/// The sign-in card: raised.
pub fn login_card(theme: &Theme) -> container::Style {
    container::Style { ..card(theme) }
}

/// Behind the sign-in screens: deep purple fading into the window colour.
pub fn login_backdrop(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Gradient(Gradient::Linear(
            gradient::Linear::new(PI * 0.75)
                .add_stop(0.0, hex(0x2a1650))
                .add_stop(0.55, SURFACE_LOW)
                .add_stop(1.0, BG),
        ))),
        text_color: Some(TEXT),
        ..container::Style::default()
    }
}

/// A box for things that aren't built yet: dashed in spirit, quiet in colour.
pub fn placeholder(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Color { a: 0.4, ..RAISED }.into()),
        border: border::rounded(PANEL_RADIUS).color(BORDER).width(1),
        text_color: Some(MUTED),
        ..container::Style::default()
    }
}

/// A small rounded label, such as "Coming later" or "Windows".
pub fn pill(color: Color) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Color { a: 0.16, ..color }.into()),
        border: border::rounded(999),
        text_color: Some(color),
        ..container::Style::default()
    }
}

/// A filled circle, for status dots and unread counts.
pub fn dot(color: Color) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(color.into()),
        border: border::rounded(999).color(BG).width(2),
        text_color: Some(Color::WHITE),
        ..container::Style::default()
    }
}

/// The danger banner at the top of the window.
pub fn banner(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(hex(0x4c1d2a).into()),
        text_color: Some(hex(0xfecdd3)),
        ..container::Style::default()
    }
}

/// A row that is hovered.
pub fn row_hover(hovered: bool) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: hovered.then(|| Color { a: 0.6, ..RAISED }.into()),
        border: border::rounded(RADIUS),
        ..container::Style::default()
    }
}

/// A chat bubble.
pub fn bubble(from_me: bool) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(if from_me { ACCENT_PRESSED } else { RAISED }.into()),
        border: border::rounded(12),
        text_color: Some(TEXT),
        ..container::Style::default()
    }
}

/// A tooltip.
pub fn tooltip(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(hex(0x0b0a12).into()),
        border: border::rounded(RADIUS).color(BORDER).width(1),
        text_color: Some(TEXT),
        shadow: Shadow {
            color: Color::from_rgba(0.0, 0.0, 0.0, 0.5),
            offset: Vector::new(0.0, 4.0),
            blur_radius: 12.0,
        },
        ..container::Style::default()
    }
}

/// A cover standing in for art Steam doesn't have: `color` fading to dark.
pub fn tile(color: Color) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(vertical(
            color,
            Color {
                r: color.r * 0.4,
                g: color.g * 0.4,
                b: color.b * 0.4,
                a: 1.0,
            },
        )),
        border: border::rounded(RADIUS),
        text_color: Some(Color::WHITE),
        ..container::Style::default()
    }
}

/// The foot of a cover: fades from clear to dark so text and buttons read on any art.
pub fn scrim(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(vertical(
            Color::from_rgba(0.04, 0.03, 0.08, 0.0),
            Color::from_rgba(0.04, 0.03, 0.08, 0.94),
        )),
        border: border::Border {
            radius: border::Radius {
                top_left: 0.0,
                top_right: 0.0,
                bottom_right: RADIUS,
                bottom_left: RADIUS,
            },
            ..border::Border::default()
        },
        text_color: Some(TEXT),
        ..container::Style::default()
    }
}

/// Darkens art standing in for a missing cover, so the name on it reads.
pub fn cover_tint(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(vertical(Color { a: 0.35, ..BG }, Color { a: 0.8, ..BG })),
        border: border::rounded(RADIUS),
        text_color: Some(Color::WHITE),
        ..container::Style::default()
    }
}

/// The outline over a cover while the pointer is on it: light, not accent,
/// so the Play button stays the only purple on the card.
pub fn card_frame(hovered: bool) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        border: border::rounded(RADIUS)
            .color(if hovered {
                Color { a: 0.55, ..TEXT }
            } else {
                Color::TRANSPARENT
            })
            .width(2),
        ..container::Style::default()
    }
}

/// Over the art of the big "Recently played" card: darker towards the foot,
/// where the logo and the Play button sit.
pub fn hero_shade(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(vertical(Color { a: 0.05, ..BG }, Color { a: 0.85, ..BG })),
        border: border::rounded(RADIUS),
        text_color: Some(TEXT),
        ..container::Style::default()
    }
}

/// The foot of a hero banner, fading into the page.
pub fn hero_fade(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(vertical(Color { a: 0.0, ..SURFACE }, SURFACE)),
        ..container::Style::default()
    }
}

/// The foot of the library's scrolling area: covers fade into the bottom of
/// the page instead of being cut off at its edge.
pub fn page_foot_fade(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(vertical(Color { a: 0.0, ..SURFACE_LOW }, SURFACE_LOW)),
        ..container::Style::default()
    }
}

/// A heading pinned to the top of the library while covers scroll under it:
/// solid in the page's colour at that height, then a short fade.
pub fn pinned_heading(_theme: &Theme) -> container::Style {
    // The page fades from `SURFACE` to `SURFACE_LOW` top to bottom; the
    // heading sits about a fifth of the way down.
    let at = 0.2;
    let page = Color::from_rgb(
        SURFACE.r + (SURFACE_LOW.r - SURFACE.r) * at,
        SURFACE.g + (SURFACE_LOW.g - SURFACE.g) * at,
        SURFACE.b + (SURFACE_LOW.b - SURFACE.b) * at,
    );
    container::Style {
        background: Some(Background::Gradient(Gradient::Linear(
            gradient::Linear::new(PI)
                .add_stop(0.0, page)
                .add_stop(0.75, page)
                .add_stop(1.0, Color { a: 0.0, ..page }),
        ))),
        text_color: Some(TEXT),
        ..container::Style::default()
    }
}

/// A label on a cover: dark, so it reads on any art.
pub fn badge(color: Color) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Color { a: 0.88, ..BG }.into()),
        border: border::rounded(999),
        text_color: Some(color),
        ..container::Style::default()
    }
}

// Buttons.

/// A filter chip or a view toggle, highlighted while it is the choice.
pub fn chip(selected: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        let (background, text_color, border_color) = if selected {
            (TEXT, BG, TEXT)
        } else if hovered {
            (RAISED_HOVER, TEXT, BORDER)
        } else {
            (RAISED, MUTED, BORDER)
        };
        button::Style {
            background: Some(background.into()),
            text_color,
            border: border::rounded(999).color(border_color).width(1),
            ..button::Style::default()
        }
    }
}

fn filled(background: Background, text_color: Color, status: button::Status) -> button::Style {
    let mut style = button::Style {
        background: Some(background),
        text_color,
        border: border::rounded(RADIUS),
        ..button::Style::default()
    };
    if status == button::Status::Disabled {
        style.background = Some(Color { a: 0.5, ..RAISED }.into());
        style.text_color = FAINT;
    }
    style
}

/// The main action: accent purple.
pub fn primary(_theme: &Theme, status: button::Status) -> button::Style {
    let color = match status {
        button::Status::Hovered => ACCENT,
        button::Status::Pressed => ACCENT_PRESSED,
        _ => ACCENT_FILL,
    };
    filled(color.into(), Color::WHITE, status)
}

/// Play: the one button that stands out most, with a gradient.
pub fn play(_theme: &Theme, status: button::Status) -> button::Style {
    let (from, to) = match status {
        button::Status::Hovered => (ACCENT, hex(0xa855f7)),
        button::Status::Pressed => (ACCENT_PRESSED, PLAY_FROM),
        _ => (PLAY_FROM, PLAY_TO),
    };
    let background = Background::Gradient(Gradient::Linear(
        gradient::Linear::new(PI / 2.0).add_stop(0.0, from).add_stop(1.0, to),
    ));
    filled(background, Color::WHITE, status)
}

/// A secondary action on a raised background.
pub fn quiet(_theme: &Theme, status: button::Status) -> button::Style {
    let color = match status {
        button::Status::Hovered | button::Status::Pressed => RAISED_HOVER,
        _ => RAISED,
    };
    filled(color.into(), TEXT, status)
}

/// [`quiet`] on a card: a step lighter, so it doesn't vanish into the card.
pub fn quiet_on_card(_theme: &Theme, status: button::Status) -> button::Style {
    let color = match status {
        button::Status::Hovered | button::Status::Pressed => hex(0x3d355a),
        _ => RAISED_HOVER,
    };
    filled(color.into(), TEXT, status)
}

/// No background until hovered: icon buttons and links.
pub fn ghost(_theme: &Theme, status: button::Status) -> button::Style {
    let (background, text_color) = match status {
        button::Status::Hovered => (Some(RAISED.into()), TEXT),
        button::Status::Pressed => (Some(RAISED_HOVER.into()), TEXT),
        button::Status::Disabled => (None, FAINT),
        button::Status::Active => (None, MUTED),
    };
    button::Style {
        background,
        text_color,
        border: border::rounded(RADIUS),
        ..button::Style::default()
    }
}

/// Something that can't be undone.
pub fn danger(_theme: &Theme, status: button::Status) -> button::Style {
    let color = match status {
        button::Status::Hovered | button::Status::Pressed => hex(0xef4444),
        _ => hex(0xdc2626),
    };
    filled(color.into(), Color::WHITE, status)
}

/// An entry in the nav rail.
pub fn nav(selected: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        let background = if selected {
            Some(Color { a: 0.18, ..ACCENT }.into())
        } else if hovered {
            Some(RAISED.into())
        } else {
            None
        };
        button::Style {
            background,
            text_color: if selected {
                ACCENT_HOVER
            } else if hovered {
                TEXT
            } else {
                MUTED
            },
            border: border::rounded(RADIUS),
            ..button::Style::default()
        }
    }
}

/// A clickable list row (friends): shows it can be clicked.
pub fn list_row(_theme: &Theme, status: button::Status) -> button::Style {
    let background = match status {
        button::Status::Hovered | button::Status::Pressed => Some(RAISED.into()),
        _ => None,
    };
    button::Style {
        background,
        text_color: TEXT,
        border: border::rounded(RADIUS),
        ..button::Style::default()
    }
}

/// An on/off filter: neutral like a selected chip, as it isn't an action.
pub fn checkbox(_theme: &Theme, status: check::Status) -> check::Style {
    let (checked, hovered) = match status {
        check::Status::Active { is_checked } | check::Status::Disabled { is_checked } => (is_checked, false),
        check::Status::Hovered { is_checked } => (is_checked, true),
    };
    let (background, border_color) = match (checked, hovered) {
        (true, _) => (TEXT, TEXT),
        (false, true) => (RAISED_HOVER, MUTED),
        (false, false) => (RAISED, BORDER),
    };
    check::Style {
        background: background.into(),
        icon_color: BG,
        border: border::rounded(4).color(border_color).width(1),
        text_color: Some(if checked || hovered { TEXT } else { MUTED }),
    }
}

// Inputs.

pub fn input(_theme: &Theme, status: text_input::Status) -> text_input::Style {
    let border_color = match status {
        text_input::Status::Focused { .. } => ACCENT,
        text_input::Status::Hovered => hex(0x4a4366),
        _ => BORDER,
    };
    text_input::Style {
        background: RAISED.into(),
        border: border::rounded(RADIUS).color(border_color).width(1),
        icon: MUTED,
        placeholder: FAINT,
        value: TEXT,
        selection: Color { a: 0.4, ..ACCENT },
    }
}

pub fn select(_theme: &Theme, status: pick_list::Status) -> pick_list::Style {
    let border_color = match status {
        pick_list::Status::Opened { .. } => ACCENT,
        pick_list::Status::Hovered => hex(0x4a4366),
        pick_list::Status::Active => BORDER,
    };
    pick_list::Style {
        text_color: TEXT,
        placeholder_color: MUTED,
        handle_color: MUTED,
        background: RAISED.into(),
        border: border::rounded(RADIUS).color(border_color).width(1),
    }
}

/// A progress bar in the accent colour.
pub fn progress(_theme: &Theme) -> progress_bar::Style {
    progress_bar::Style {
        background: BORDER.into(),
        bar: ACCENT.into(),
        border: border::rounded(999),
    }
}

// Text.

pub fn muted(_theme: &Theme) -> text::Style {
    text::Style { color: Some(MUTED) }
}

pub fn faint(_theme: &Theme) -> text::Style {
    text::Style { color: Some(FAINT) }
}

pub fn colored(color: Color) -> impl Fn(&Theme) -> text::Style {
    move |_| text::Style { color: Some(color) }
}
