//! Colours, fonts and widget styles. Other modules use these instead of
//! naming colours themselves, so the look stays in one place.

use std::f32::consts::PI;
use std::sync::LazyLock;

use iced::theme::{Palette, palette};
use iced::widget::{button, container, pick_list, progress_bar, text, text_input};
use iced::{Background, Color, Font, Gradient, Shadow, Theme, Vector, border, font, gradient};

const fn hex(rgb: u32) -> Color {
    Color::from_rgb8((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

// The palette is Catppuccin Mocha with Mauve as the accent:
// https://catppuccin.com/palette. Colours that aren't in it are named by
// how they are mixed from it.

/// The window and the nav rail (Crust).
pub const BG: Color = hex(0x11111b);
/// The top of a page (Base); it fades into `SURFACE_LOW`.
pub const SURFACE: Color = hex(0x1e1e2e);
/// Mantle.
pub const SURFACE_LOW: Color = hex(0x181825);
/// Cards, inputs and anything that sits on a page (Surface 0).
pub const RAISED: Color = hex(0x313244);
/// Surface 1.
pub const RAISED_HOVER: Color = hex(0x45475a);
/// Surface 1.
pub const BORDER: Color = hex(0x45475a);
/// Surface 2: a hover a step above `RAISED_HOVER`.
const RAISED_HIGH: Color = hex(0x585b70);
pub const TEXT: Color = hex(0xcdd6f4);
/// Subtext 0.
pub const MUTED: Color = hex(0xa6adc8);
/// Hints and disabled text (Overlay 2); still 4.5:1 on every surface but
/// `RAISED`.
pub const FAINT: Color = hex(0x9399b2);
/// Mauve.
pub const ACCENT: Color = hex(0xcba6f7);
/// Mauve, a fifth of the way to white.
pub const ACCENT_HOVER: Color = hex(0xd5b8f9);
/// Mauve, a fifth of the way to Crust.
pub const ACCENT_PRESSED: Color = hex(0xa688cb);
/// Text and icons on a Mauve or Red fill: Crust, at 8:1 or better. The
/// accents are pastel, so white would not read on them.
pub const ON_ACCENT: Color = BG;
// Purple is the call to action: the main buttons, the current page and counts
// that want attention. What is selected or hovered stays neutral, so the
// accent keeps its meaning. The colours below each mean one thing, everywhere
// they appear.

/// Playing: friends in a game, a game that is running, a check that passed.
pub const IN_GAME: Color = hex(0xa6e3a1);
/// Online friends and the player's own online status; nothing else.
pub const ONLINE: Color = hex(0x89dceb);
/// Facts about a build, such as "Windows": worth seeing, not a state.
pub const PLATFORM: Color = hex(0xbac2de);
pub const WARNING: Color = hex(0xf9e2af);
pub const DANGER: Color = hex(0xf38ba8);
/// `DANGER` a fifth of the way to white.
const DANGER_HOVER: Color = hex(0xf5a2b9);

/// Catppuccin Mocha's fourteen accents, Rosewater to Lavender, for colours
/// picked per game or friend. Too light to put text on as they are.
pub const SWATCHES: [Color; 14] = [
    hex(0xf5e0dc),
    hex(0xf2cdcd),
    hex(0xf5c2e7),
    hex(0xcba6f7),
    hex(0xf38ba8),
    hex(0xeba0ac),
    hex(0xfab387),
    hex(0xf9e2af),
    hex(0xa6e3a1),
    hex(0x94e2d5),
    hex(0x89dceb),
    hex(0x74c7ec),
    hex(0x89b4fa),
    hex(0xb4befe),
];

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
        extended.primary.base = palette::Pair::new(ACCENT, ON_ACCENT);
        extended.primary.strong = palette::Pair::new(ACCENT_HOVER, ON_ACCENT);
        extended.primary.weak = palette::Pair::new(ACCENT_PRESSED, ON_ACCENT);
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

fn horizontal(from: Color, to: Color) -> Background {
    // In iced an angle of π/2 runs left to right.
    Background::Gradient(Gradient::Linear(
        gradient::Linear::new(PI / 2.0).add_stop(0.0, from).add_stop(1.0, to),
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

/// The friends panel opened over the page on a narrow window: the side
/// panel with a drop shadow toward the page it covers.
pub fn floating_panel(theme: &Theme) -> container::Style {
    container::Style {
        border: border::rounded(PANEL_RADIUS).color(BORDER).width(1),
        shadow: Shadow {
            color: Color::from_rgba(0.0, 0.0, 0.0, 0.45),
            offset: Vector::new(-6.0, 0.0),
            blur_radius: 24.0,
        },
        ..side_panel(theme)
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

/// Behind the sign-in screens: Mauve over Mantle fading into the window colour.
pub fn login_backdrop(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Gradient(Gradient::Linear(
            gradient::Linear::new(PI * 0.75)
                // Mauve at 15% over Mantle.
                .add_stop(0.0, hex(0x332d44))
                .add_stop(0.55, SURFACE_LOW)
                .add_stop(1.0, BG),
        ))),
        text_color: Some(TEXT),
        ..container::Style::default()
    }
}

/// A small rounded label, such as "Windows".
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
        text_color: Some(ON_ACCENT),
        ..container::Style::default()
    }
}

/// A small round key in a graph's legend: the colour of its line.
pub fn swatch(color: Color) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(color.into()),
        border: border::rounded(999),
        ..container::Style::default()
    }
}

/// The danger banner at the top of the window.
pub fn banner(_theme: &Theme) -> container::Style {
    container::Style {
        // Red at 20% over Crust.
        background: Some(hex(0x3e2937).into()),
        text_color: Some(DANGER),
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

/// A chat bubble. The player's own are tinted with the accent rather than
/// filled with it, so muted and danger text inside still read.
pub fn bubble(from_me: bool) -> impl Fn(&Theme) -> container::Style {
    // Mauve at 18% over Base.
    const MINE: Color = hex(0x3d3752);
    move |_| container::Style {
        background: Some(if from_me { MINE } else { RAISED }.into()),
        border: border::rounded(12),
        text_color: Some(TEXT),
        ..container::Style::default()
    }
}

/// A tooltip.
pub fn tooltip(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(BG.into()),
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

/// A right-click menu: a dark card with the tooltip's drop shadow, so it
/// reads as floating over whatever is under it.
pub fn menu(theme: &Theme) -> container::Style {
    container::Style {
        background: Some(SURFACE_LOW.into()),
        ..tooltip(theme)
    }
}

/// One item in a right-click menu: [`list_row`], in red for `danger` and
/// muted while it can't be picked.
pub fn menu_item(danger: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |theme, status| {
        let text_color = match status {
            button::Status::Disabled => FAINT,
            _ if danger => DANGER,
            _ => TEXT,
        };
        button::Style {
            text_color,
            ..list_row(theme, status)
        }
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
        text_color: Some(TEXT),
        ..container::Style::default()
    }
}

/// Dims the window behind a dialog.
pub fn backdrop(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Color { a: 0.6, ..BG }.into()),
        ..container::Style::default()
    }
}

/// The foot of a cover: fades from clear to dark so text and buttons read on any art.
pub fn scrim(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(vertical(Color { a: 0.0, ..BG }, Color { a: 0.94, ..BG })),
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
        text_color: Some(TEXT),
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

/// The right edge of a hero banner, fading into the panel beside it.
pub fn hero_side_fade(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(horizontal(Color { a: 0.0, ..SURFACE }, SURFACE)),
        ..container::Style::default()
    }
}

/// A panel beside or under a hero banner, in the colour the banner fades to.
pub fn hero_panel(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(SURFACE.into()),
        text_color: Some(TEXT),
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

/// The track of a one-of-several control, such as the library's
/// All / Installed / Not installed: the segments sit inside it.
pub fn segmented(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(SURFACE_LOW.into()),
        border: border::rounded(999).color(BORDER).width(1),
        ..container::Style::default()
    }
}

/// A segment of a [`segmented`] control: filled while it is the choice,
/// bare otherwise, so the track reads as one control.
pub fn segment(selected: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        let (background, text_color) = match (selected, hovered) {
            (true, _) => (Some(TEXT.into()), BG),
            (false, true) => (Some(RAISED.into()), TEXT),
            (false, false) => (None, MUTED),
        };
        button::Style {
            background,
            text_color,
            border: border::rounded(999),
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

/// The main action, Play among them: accent purple.
pub fn primary(_theme: &Theme, status: button::Status) -> button::Style {
    let color = match status {
        button::Status::Hovered => ACCENT_HOVER,
        button::Status::Pressed => ACCENT_PRESSED,
        _ => ACCENT,
    };
    filled(color.into(), ON_ACCENT, status)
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
        button::Status::Hovered | button::Status::Pressed => RAISED_HIGH,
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

/// [`ghost`], in the accent colour while `on`: a toggle that stays lit.
pub fn ghost_toggle(on: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |theme, status| {
        let mut style = ghost(theme, status);
        if on && status != button::Status::Disabled {
            style.text_color = ACCENT;
        }
        style
    }
}

/// Something that can't be undone.
pub fn danger(_theme: &Theme, status: button::Status) -> button::Style {
    let color = match status {
        button::Status::Hovered | button::Status::Pressed => DANGER_HOVER,
        _ => DANGER,
    };
    filled(color.into(), ON_ACCENT, status)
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
                ACCENT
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

/// A button that shows or hides a panel, such as "Friends & chat": neutral
/// while open, like a selected chip, so the accent is left to what it holds.
pub fn toggle(open: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        let (background, text_color) = match (open, hovered) {
            (true, true) => (Some(RAISED_HOVER.into()), TEXT),
            (true, false) => (Some(RAISED.into()), TEXT),
            (false, true) => (Some(RAISED.into()), TEXT),
            (false, false) => (None, MUTED),
        };
        button::Style {
            background,
            text_color,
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

/// A clickable row on a card (news): [`list_row`] a step lighter, so the
/// hover shows on the card's colour.
pub fn card_row(_theme: &Theme, status: button::Status) -> button::Style {
    let background = match status {
        button::Status::Hovered | button::Status::Pressed => Some(RAISED_HOVER.into()),
        _ => None,
    };
    button::Style {
        background,
        text_color: TEXT,
        border: border::rounded(RADIUS),
        ..button::Style::default()
    }
}

/// A picture to click (screenshots): outlined while the pointer is on it,
/// as covers are ([`card_frame`]).
pub fn thumbnail(_theme: &Theme, status: button::Status) -> button::Style {
    let color = match status {
        button::Status::Hovered | button::Status::Pressed => Color { a: 0.55, ..TEXT },
        _ => Color::TRANSPARENT,
    };
    button::Style {
        background: None,
        text_color: TEXT,
        border: border::rounded(RADIUS + 2.0).color(color).width(2),
        ..button::Style::default()
    }
}

// Inputs.

pub fn input(_theme: &Theme, status: text_input::Status) -> text_input::Style {
    let border_color = match status {
        text_input::Status::Focused { .. } => ACCENT,
        text_input::Status::Hovered => RAISED_HIGH,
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
        pick_list::Status::Hovered => RAISED_HIGH,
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
