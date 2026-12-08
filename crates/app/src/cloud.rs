//! Steam Cloud around play: the dialog that asks the player about a sync,
//! and the notes that show one is running or failed.

use iced::widget::{button, column, container, row, space, text};
use iced::{Center, Element, Fill};
use steam_core::cloud::{Conflict, File, Side};
use steam_core::syncs::{CloudAnswer, CloudState};

use crate::library::{human_size, note, small};
use crate::ui::{ago, caps, hint, icon, icon_button, icon_label};
use crate::{App, Message, icons, theme};

/// Files listed in the conflict dialog; the rest are counted.
const LISTED: usize = 5;

impl App {
    /// The game whose Steam Cloud sync waits on the player, if any: the
    /// one with the lowest app id, so the same one stays up.
    pub(crate) fn cloud_question(&self) -> Option<(u32, &CloudState)> {
        self.cloud
            .iter()
            .filter(|(_, state)| state.asks())
            .min_by_key(|(appid, _)| **appid)
            .map(|(appid, state)| (*appid, state))
    }

    /// The dialog for `appid`'s question, to lay over the window.
    pub(crate) fn cloud_view<'a>(&'a self, appid: u32, state: &'a CloudState) -> Element<'a, Message> {
        let name = self
            .library
            .as_deref()
            .and_then(|apps| apps.iter().find(|a| a.appid == appid))
            .map_or("This game", |a| a.name.as_str());
        let answer = move |answer| Message::CloudAnswer(appid, answer);
        let choice = |label: &'a str, message: Message| small(text(label).size(13), message);
        let cancel = |launching: bool| {
            choice(
                if launching { "Cancel" } else { "Decide later" },
                answer(CloudAnswer::Dismiss),
            )
            .style(theme::quiet_on_card)
        };

        let (title, body, buttons): (String, Element<'a, Message>, Vec<Element<'a, Message>>) = match state {
            CloudState::Conflict { files, launching } => (
                "Your saves don't match the cloud's".into(),
                conflicts(name, files),
                vec![
                    choice("Keep this computer's", answer(CloudAnswer::Keep(Side::Local)))
                        .style(theme::primary)
                        .into(),
                    choice("Keep the cloud's", answer(CloudAnswer::Keep(Side::Cloud)))
                        .style(theme::primary)
                        .into(),
                    cancel(*launching).into(),
                ],
            ),
            CloudState::Failed { error, .. } => (
                format!("Couldn't sync {name}'s saves"),
                column![
                    text(error.as_str())
                        .size(theme::META)
                        .style(theme::colored(theme::DANGER))
                        .wrapping(text::Wrapping::WordOrGlyph),
                    note(
                        "If you play now, this computer's saves may be older than the cloud's. \
                         The next sync finds any difference and asks before it overwrites anything."
                    ),
                ]
                .spacing(8)
                .into(),
                vec![
                    choice("Try again", answer(CloudAnswer::Retry))
                        .style(theme::primary)
                        .into(),
                    choice("Play anyway", answer(CloudAnswer::PlayAnyway))
                        .style(theme::quiet_on_card)
                        .into(),
                    cancel(true).into(),
                ],
            ),
            CloudState::Syncing { .. } => return space().into(),
        };

        container(
            column![
                row![
                    text(title)
                        .size(theme::SECTION)
                        .font(theme::BOLD)
                        .width(Fill)
                        .wrapping(text::Wrapping::WordOrGlyph),
                    icon_button(icons::X, "Close", Some(answer(CloudAnswer::Dismiss))),
                ]
                .spacing(12)
                .align_y(Center),
                body,
                row(buttons).spacing(8).wrap().vertical_spacing(8),
            ]
            .spacing(16),
        )
        .padding(24)
        .width(560)
        .style(theme::card)
        .into()
    }

    /// What the game page says about `appid`'s sync, under the Play button:
    /// that it runs, or why the last one after playing failed.
    pub(crate) fn cloud_note(&self, appid: u32) -> Option<Element<'_, Message>> {
        match self.cloud.get(&appid)? {
            CloudState::Syncing { launching: true } => Some(note("Syncing saves, then starting…").into()),
            CloudState::Syncing { launching: false } => Some(note("Syncing saves…").into()),
            CloudState::Failed {
                error,
                launching: false,
            } => Some(
                row![
                    hint(
                        row![
                            icon(icons::ALERT, 13).style(theme::colored(theme::DANGER)),
                            text("Saves not synced").size(12).style(theme::colored(theme::DANGER)),
                        ]
                        .spacing(6)
                        .align_y(Center),
                        error,
                    ),
                    button(icon_label(icons::REFRESH, "Sync again", 12))
                        .padding([3, 10])
                        .style(theme::quiet_on_card)
                        .on_press(Message::CloudAnswer(appid, CloudAnswer::Retry)),
                ]
                .spacing(10)
                .align_y(Center)
                .into(),
            ),
            _ => None,
        }
    }

    /// Whether `appid` is syncing, so it can't be started now.
    pub(crate) fn cloud_syncing(&self, appid: u32) -> bool {
        matches!(self.cloud.get(&appid), Some(CloudState::Syncing { .. }))
    }
}

/// What changed on both sides, newest side marked.
fn conflicts<'a>(name: &str, files: &'a [Conflict]) -> Element<'a, Message> {
    let now = steam_core::played::now();
    let newest = |side: fn(&Conflict) -> Option<&File>| files.iter().filter_map(side).map(|f| f.time).max();
    let local_newest = newest(|c| c.local.as_ref());
    let cloud_newest = newest(|c| c.cloud.as_ref());
    let newer = match (local_newest, cloud_newest) {
        (Some(l), Some(c)) if l > c => Some(Side::Local),
        (Some(l), Some(c)) if c > l => Some(Side::Cloud),
        _ => None,
    };

    let mut list = column![
        note(format!(
            "Since {name} last synced, its Steam Cloud files changed both on this computer and in \
             the cloud, perhaps from playing on another computer. Pick the copy to keep; the other \
             is replaced."
        ))
        .wrapping(text::Wrapping::WordOrGlyph),
        row![
            text("").width(Fill),
            side_heading("This computer", newer == Some(Side::Local)),
            side_heading("Cloud", newer == Some(Side::Cloud)),
        ]
        .spacing(12),
    ]
    .spacing(10);
    for conflict in files.iter().take(LISTED) {
        let file_name = conflict
            .local
            .as_ref()
            .or(conflict.cloud.as_ref())
            .map_or("", |f| f.name.as_str());
        list = list.push(
            row![
                text(file_name)
                    .size(theme::META)
                    .width(Fill)
                    .wrapping(text::Wrapping::WordOrGlyph),
                copy(conflict.local.as_ref(), now),
                copy(conflict.cloud.as_ref(), now),
            ]
            .spacing(12)
            .align_y(Center),
        );
    }
    if files.len() > LISTED {
        list = list.push(note(format!("and {} more", files.len() - LISTED)));
    }
    list.into()
}

const SIDE_WIDTH: f32 = 130.0;

fn side_heading<'a>(label: &'a str, newer: bool) -> Element<'a, Message> {
    let mut line = row![caps(label)].spacing(6).align_y(Center);
    if newer {
        line = line.push(
            text("NEWER")
                .size(theme::CAPS)
                .style(theme::colored(theme::ACCENT_HOVER)),
        );
    }
    container(line).width(SIDE_WIDTH).into()
}

/// One side's copy of a file: when it changed and its size, or that it was deleted.
fn copy<'a>(file: Option<&File>, now: u64) -> Element<'a, Message> {
    let line = match file {
        Some(file) => column![text(ago(now, file.time)).size(12), note(human_size(file.size)),].spacing(2),
        None => column![note("Deleted")],
    };
    container(line).width(SIDE_WIDTH).into()
}
