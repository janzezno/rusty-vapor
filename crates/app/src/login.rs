//! The screens before the library: signing in, Steam Guard, the QR code.

use iced::widget::{button, center, column, container, qr_code, row, space, text, text_input};
use iced::{Center, Color, Element, Fill};
use steam_core::client::Secret;

use crate::ui::{icon, icon_label};
use crate::{App, Message, icons, theme};

impl App {
    pub(crate) fn login_view<'a>(&'a self, error: Option<&'a str>) -> Element<'a, Message> {
        let can_submit = !self.account.trim().is_empty() && !self.password.expose().is_empty();
        let mut form = column![
            heading("Sign in", "Use your Steam account"),
            field("Account name", &self.account)
                .on_input(Message::AccountChanged)
                .on_submit(Message::SubmitLogin),
            field("Password", self.password.expose())
                .secure(true)
                .on_input(|text| Message::PasswordChanged(Secret::new(text)))
                .on_submit(Message::SubmitLogin),
            button(text("Sign in").font(theme::SEMIBOLD).width(Fill).center())
                .width(Fill)
                .padding(12)
                .style(theme::primary)
                .on_press_maybe(can_submit.then_some(Message::SubmitLogin)),
            divider(),
            button(container(icon_label(icons::QR_CODE, "Sign in with a QR code", 14)).center_x(Fill))
                .width(Fill)
                .padding(12)
                .style(theme::quiet)
                .on_press(Message::UseQr),
        ];
        if let Some(error) = error {
            form = form.push(error_line(error));
        }
        card(form)
    }

    pub(crate) fn code_view<'a>(
        &'a self,
        prompt: &'a str,
        mobile_approval: bool,
        error: Option<&'a str>,
    ) -> Element<'a, Message> {
        let mut form = column![
            heading("Steam Guard", prompt),
            field("Code", self.code.expose())
                .on_input(|text| Message::CodeChanged(Secret::new(text)))
                .on_submit(Message::SubmitCode)
                .size(20),
            row![
                button(text("Cancel").font(theme::MEDIUM))
                    .padding([10, 16])
                    .style(theme::quiet)
                    .on_press(Message::CancelLogin),
                space().width(Fill),
                button(text("Continue").font(theme::SEMIBOLD))
                    .padding([10, 20])
                    .style(theme::primary)
                    .on_press_maybe((!self.code.expose().trim().is_empty()).then_some(Message::SubmitCode)),
            ],
        ];
        if mobile_approval {
            form = form.push(
                text("Or approve the sign-in in the Steam mobile app.")
                    .size(theme::META)
                    .style(theme::muted),
            );
        }
        if let Some(error) = error {
            form = form.push(error_line(error));
        }
        card(form)
    }
}

pub fn waiting<'a>(status: &'a str) -> Element<'a, Message> {
    card(column![
        icon(icons::SHIELD_CHECK, 40).style(theme::colored(theme::ACCENT_HOVER)),
        text(status).size(17).font(theme::MEDIUM).center(),
        button(text("Cancel").font(theme::MEDIUM))
            .padding([10, 16])
            .style(theme::quiet)
            .on_press(Message::CancelLogin),
    ])
}

pub fn qr(data: Option<&qr_code::Data>) -> Element<'_, Message> {
    let code: Element<'_, Message> = match data {
        // iced colours the code from the theme, which on our dark theme gives
        // light cells on dark: an inverted code the Steam app can't read. Draw
        // it black on white, with the white frame as its quiet zone.
        Some(data) => container(qr_code(data).cell_size(6).style(|_| qr_code::Style {
            cell: Color::BLACK,
            background: Color::WHITE,
        }))
        .padding(12)
        .style(|_| container::Style {
            background: Some(Color::WHITE.into()),
            border: iced::border::rounded(theme::PANEL_RADIUS),
            ..container::Style::default()
        })
        .into(),
        None => text("Could not draw the QR code.").style(theme::muted).into(),
    };
    card(column![
        heading("Scan to sign in", "Open the Steam mobile app and scan this code."),
        code,
        button(text("Use a password instead").font(theme::MEDIUM))
            .padding([10, 16])
            .style(theme::quiet)
            .on_press(Message::CancelLogin),
    ])
}

/// A centred status line while starting up or loading.
pub fn busy<'a>(status: &'a str) -> Element<'a, Message> {
    backdrop(
        column![
            logo(),
            row![
                icon(icons::LOADER, 16).style(theme::muted),
                text(status).size(theme::BODY_SIZE).style(theme::muted),
            ]
            .spacing(10)
            .align_y(Center),
        ]
        .spacing(28)
        .align_x(Center)
        .into(),
    )
}

fn heading<'a>(title: &'a str, line: &'a str) -> Element<'a, Message> {
    column![
        text(title).size(24).font(theme::BOLD),
        text(line).size(theme::META).style(theme::muted).center(),
    ]
    .spacing(4)
    .align_x(Center)
    .into()
}

fn field<'a>(placeholder: &str, value: &str) -> text_input::TextInput<'a, Message> {
    text_input(placeholder, value)
        .padding(12)
        .size(theme::BODY_SIZE)
        .style(theme::input)
}

fn divider<'a>() -> Element<'a, Message> {
    let line = || {
        container(space())
            .height(1)
            .width(Fill)
            .style(|_| container::Style::default().background(theme::BORDER))
    };
    row![line(), text("or").size(12).style(theme::faint), line()]
        .spacing(10)
        .align_y(Center)
        .into()
}

fn error_line(error: &str) -> Element<'_, Message> {
    row![
        icon(icons::ALERT, 14).style(theme::colored(theme::DANGER)),
        text(error).size(theme::META).style(theme::colored(theme::DANGER)),
    ]
    .spacing(8)
    .align_y(Center)
    .into()
}

fn logo<'a>() -> Element<'a, Message> {
    row![
        container(icon(icons::GAMEPAD, 26))
            .center(48)
            .style(|_| container::Style {
                background: Some(theme::ACCENT.into()),
                border: iced::border::rounded(13),
                text_color: Some(theme::ON_ACCENT),
                ..container::Style::default()
            }),
        text("rusty-vapor").size(28).font(theme::BOLD),
    ]
    .spacing(14)
    .align_y(Center)
    .into()
}

/// The purple backdrop behind everything on these screens.
fn backdrop<'a>(content: Element<'a, Message>) -> Element<'a, Message> {
    container(center(content))
        .width(Fill)
        .height(Fill)
        .style(theme::login_backdrop)
        .into()
}

/// The logo above a centred, fixed-width card.
fn card<'a>(content: iced::widget::Column<'a, Message>) -> Element<'a, Message> {
    backdrop(
        column![
            logo(),
            // Fill, so short content is centred in the card, not on its left.
            container(content.spacing(16).width(Fill).align_x(Center))
                .width(400)
                .padding(28)
                .style(theme::login_card),
        ]
        .spacing(28)
        .align_x(Center)
        .into(),
    )
}
