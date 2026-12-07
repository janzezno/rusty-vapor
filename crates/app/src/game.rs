//! A game's page: hero banner, action bar, and what to manage or see.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use iced::widget::{button, column, container, image, pick_list, progress_bar, row, scrollable, space, stack, text};
use iced::{Center, ContentFit, Element, Fill};
use steam_core::art::ArtKind;
use steam_core::depots::Platform;
use steam_core::games::GameState;
use steam_core::installer::{InstallState, VerifyResult};
use steam_core::installs::LibraryFolder;
use steam_core::launch;
use steam_core::{AppKind, OwnedApp};

use crate::library::{Choice, note, small};
use crate::shell::Page;
use crate::ui::{ago, avatar, caps, hint, icon, icon_button, icon_label, placeholder, presence_color, seeded_color};
use crate::{App, Message, icons, theme};

const HERO_HEIGHT: f32 = 280.0;
const SIDE_WIDTH: f32 = 300.0;
/// Below this page width the side column moves under the main one, so
/// neither is squeezed.
const STACK_BELOW: f32 = 820.0;
/// Width of the big Play/Install button, and of the reason under it.
const ACTION_WIDTH: f32 = 170.0;

impl App {
    pub(crate) fn game_view(&self, appid: u32) -> Element<'_, Message> {
        let Some(app) = self
            .library
            .as_deref()
            .and_then(|apps| apps.iter().find(|a| a.appid == appid))
        else {
            return container(
                column![
                    text("This game isn't in your library.").style(theme::muted),
                    button(icon_label(icons::ARROW_LEFT, "Library", 14))
                        .padding([8, 14])
                        .style(theme::quiet)
                        .on_press(Message::Navigate(Page::Library)),
                ]
                .spacing(14)
                .align_x(Center),
            )
            .center(Fill)
            .into();
        };

        let main = column![self.manage(app), news(), screenshots()].spacing(16).width(Fill);
        let side = column![self.friends_playing(appid), self.achievements_view(appid)].spacing(16);
        let body: Element<'_, Message> = if self.page_width() < STACK_BELOW {
            column![main, side.width(Fill)].spacing(16).into()
        } else {
            row![main, side.width(SIDE_WIDTH)].spacing(24).into()
        };

        scrollable(
            column![
                self.hero(app),
                container(self.action_bar(app)).padding([0, 32]),
                container(body).padding(32),
            ]
            .spacing(0),
        )
        .height(Fill)
        .into()
    }

    /// The banner: the hero picture fading into the page, with the logo or
    /// the name over its bottom-left corner.
    fn hero<'a>(&'a self, app: &'a OwnedApp) -> Element<'a, Message> {
        let art = |kind| self.art.get(&(app.appid, kind));
        let backdrop: Element<'a, Message> = match art(ArtKind::Hero).or(art(ArtKind::Cover)) {
            Some(path) => image(image::Handle::from_path(path))
                .width(Fill)
                .height(HERO_HEIGHT)
                .content_fit(ContentFit::Cover)
                .into(),
            None => container(space())
                .width(Fill)
                .height(HERO_HEIGHT)
                .style(theme::tile(seeded_color(u64::from(app.appid))))
                .into(),
        };
        let title: Element<'a, Message> = match art(ArtKind::Logo) {
            Some(path) => image(image::Handle::from_path(path))
                .height(110)
                .content_fit(ContentFit::ScaleDown)
                .into(),
            None => text(&app.name).size(theme::TITLE).font(theme::BOLD).into(),
        };
        stack![
            backdrop,
            container(space())
                .width(Fill)
                .height(HERO_HEIGHT)
                .padding(0)
                .style(theme::hero_fade)
                .align_bottom(Fill),
            container(
                button(icon_label(icons::ARROW_LEFT, "Library", 13))
                    .padding([6, 12])
                    .style(theme::quiet)
                    .on_press(Message::Navigate(Page::Library))
            )
            .padding(16),
            container(title)
                .width(Fill)
                .height(HERO_HEIGHT)
                .padding([20, 32])
                .align_bottom(Fill),
        ]
        .width(Fill)
        .height(HERO_HEIGHT)
        .into()
    }

    /// The big button, the facts about the game, and the icons on the right.
    fn action_bar<'a>(&'a self, app: &'a OwnedApp) -> Element<'a, Message> {
        let install = self.installs.get(&app.appid);
        let game = self.games.get(&app.appid);
        let windows = matches!(
            install,
            Some(InstallState::Installed {
                windows_build: true,
                ..
            })
        );
        let platform = if windows { "Windows" } else { Platform::current().name() };

        let fact = |label: &str, value: String| {
            column![caps(label), text(value).size(theme::BODY_SIZE).font(theme::MEDIUM)].spacing(4)
        };
        // The facts take what room is left and wrap on to more lines on a
        // narrow page instead of pushing the icons off the edge.
        let facts = row![
            fact("Platform", platform.to_owned()),
            fact("Size", "—".into()),
            // Only starts from rusty-vapor are known; "—" for none yet.
            fact(
                "Last played",
                self.last_played
                    .get(&app.appid)
                    .map_or_else(|| "—".into(), |&when| ago(steam_core::played::now(), when)),
            ),
            fact("Playtime", "—".into()),
            fact(
                "Achievements",
                self.achievements
                    .get(&app.appid)
                    .and_then(|result| result.as_ref().ok())
                    .map(|items| {
                        if items.is_empty() {
                            "None".to_owned()
                        } else {
                            format!(
                                "{} / {}",
                                items.iter().filter(|a| a.unlock_time != 0).count(),
                                items.len()
                            )
                        }
                    })
                    .unwrap_or_else(|| "—".into()),
            ),
        ]
        .spacing(32)
        .width(Fill)
        .wrap()
        .vertical_spacing(12);

        container(
            row![
                main_action(app, install, game),
                facts,
                icon_button(icons::HEART, "Favourite (coming later)", None),
                icon_button(icons::SETTINGS, "Properties (coming later)", None),
            ]
            .spacing(28)
            .align_y(Center),
        )
        .padding([16, 20])
        .width(Fill)
        .style(theme::card)
        .into()
    }

    /// Launch options, compatibility tool, file check and uninstall.
    fn manage<'a>(&'a self, app: &'a OwnedApp) -> Element<'a, Message> {
        let id = app.appid;
        let mut items = column![caps("Manage")].spacing(12);
        let installed = matches!(self.installs.get(&id), Some(InstallState::Installed { .. }));
        // Its files may be open or changing while it runs.
        let running = matches!(self.games.get(&id), Some(GameState::Running | GameState::Stopping));

        if let Some(InstallState::Installed { windows_build, .. }) = self.installs.get(&id) {
            let platform = if *windows_build {
                Platform::Windows
            } else {
                Platform::current()
            };
            let options = launch::for_platform(&app.launch, platform);
            if options.len() > 1 {
                let others: Vec<Choice> = options[1..].iter().map(|o| Choice((*o).clone())).collect();
                items = items.push(
                    row![
                        text("Other ways to start").size(theme::META).width(180),
                        pick_list(others, None::<Choice>, move |c| Message::Launch(id, c.0))
                            .placeholder("Choose…")
                            .text_size(theme::META)
                            .padding([6, 10])
                            .width(240)
                            .style(theme::select),
                    ]
                    .align_y(Center)
                    .wrap()
                    .vertical_spacing(6),
                );
            }
            let tools = &self.launch_info.compat_tools;
            if *windows_build && platform != Platform::current() && !tools.is_empty() {
                let selected = self.launch_info.compat_choices.get(&id).or(tools.first()).cloned();
                items = items.push(
                    row![
                        text("Compatibility tool").size(theme::META).width(180),
                        pick_list(tools.clone(), selected, move |tool| Message::SetCompatTool(id, tool))
                            .text_size(theme::META)
                            .padding([6, 10])
                            .width(240)
                            .style(theme::select),
                    ]
                    .align_y(Center)
                    .wrap()
                    .vertical_spacing(6),
                );
            }
        }

        let mut buttons = row![
            button(icon_label(icons::FOLDER_OPEN, "Browse local files", 13))
                .padding([5, 12])
                .style(theme::quiet_on_card)
                .on_press_maybe(installed.then_some(Message::BrowseFiles(id))),
            button(icon_label(icons::SHIELD_CHECK, "Verify files", 13))
                .padding([5, 12])
                .style(theme::quiet_on_card)
                .on_press_maybe((installed && !running).then_some(Message::Verify(id))),
        ]
        .spacing(8);
        if installed
            || matches!(
                self.installs.get(&id),
                Some(InstallState::Paused(_) | InstallState::Failed(_))
            )
        {
            if self.confirm_uninstall == Some(id) {
                buttons = buttons
                    .push(note("Uninstall this game?"))
                    .push(small(text("Uninstall").size(13), Message::Uninstall(id)).style(theme::danger))
                    .push(small(text("Keep").size(13), Message::AskUninstall(None)).style(theme::quiet_on_card));
            } else {
                buttons = buttons.push(
                    small(
                        icon_label(icons::TRASH, "Uninstall", 13),
                        Message::AskUninstall(Some(id)),
                    )
                    .style(theme::quiet_on_card),
                );
            }
        }
        items = items.push(buttons.align_y(Center).wrap().vertical_spacing(8));
        match self.verified.get(&id) {
            Some(VerifyResult::Done { repaired: 0 }) => items = items.push(note("Checked: all files are intact.")),
            Some(VerifyResult::Done { repaired: 1 }) => {
                items = items.push(note("Checked: 1 damaged or missing file was repaired."));
            }
            Some(VerifyResult::Done { repaired }) => {
                items = items.push(note(format!(
                    "Checked: {repaired} damaged or missing files were repaired."
                )));
            }
            Some(VerifyResult::Failed(error)) => {
                items = items.push(
                    text(format!(
                        "The file check stopped: {error}. Verify files again to carry on."
                    ))
                    .size(12)
                    .style(theme::colored(theme::DANGER))
                    .wrapping(text::Wrapping::WordOrGlyph),
                );
            }
            Some(VerifyResult::Paused) => {
                items = items.push(note("The file check is paused. Verify files again to carry on."));
            }
            None => {}
        }
        if let Some((_, error)) = self.browse_error.as_ref().filter(|(appid, _)| *appid == id) {
            items = items.push(
                text(error)
                    .size(12)
                    .style(theme::colored(theme::DANGER))
                    .wrapping(text::Wrapping::WordOrGlyph),
            );
        }

        container(items).padding(16).width(Fill).style(theme::card).into()
    }

    /// Opens `appid`'s install folder in the desktop's file manager, or keeps
    /// why it couldn't for the game page to show.
    pub(crate) fn browse_files(&mut self, appid: u32) {
        self.browse_error = install_folder(appid)
            .and_then(|folder| open_folder(&folder))
            .err()
            .map(|error| (appid, error));
    }

    /// Friends who are in this game right now.
    fn friends_playing(&self, appid: u32) -> Element<'_, Message> {
        let playing: Vec<_> = self
            .friends
            .friends
            .iter()
            .filter(|f| f.playing_appid == Some(appid))
            .collect();
        let mut items = column![caps("Friends playing now")].spacing(12);
        if playing.is_empty() {
            items = items.push(note("None of your friends are playing this right now."));
        }
        for friend in playing {
            items = items.push(
                button(
                    row![
                        avatar(
                            friend.avatar.as_deref(),
                            &friend.name,
                            32.0,
                            Some(presence_color(friend.presence)),
                            false
                        ),
                        text(&friend.name).size(theme::META).font(theme::MEDIUM),
                    ]
                    .spacing(10)
                    .align_y(Center),
                )
                .width(Fill)
                .padding(6)
                .style(theme::list_row)
                .on_press(Message::OpenChat(Some(friend.steamid))),
            );
        }
        container(items).padding(16).width(Fill).style(theme::card).into()
    }

    fn achievements_view(&self, appid: u32) -> Element<'_, Message> {
        let mut items = column![
            row![
                caps("Achievements"),
                space().width(Fill),
                icon_button(
                    icons::REFRESH,
                    "Refresh achievements",
                    Some(Message::RefreshAchievements(appid))
                ),
            ]
            .align_y(Center),
        ]
        .spacing(12);
        match self.achievements.get(&appid) {
            None => items = items.push(note("Loading achievements…")),
            Some(Err(error)) => items = items.push(note(error)),
            Some(Ok(achievements)) if achievements.is_empty() => {
                items = items.push(note("This game has no achievements."));
            }
            Some(Ok(achievements)) => {
                let unlocked = achievements.iter().filter(|a| a.unlock_time != 0).count();
                items = items.push(text(format!("{unlocked} of {} unlocked", achievements.len())).size(theme::META));
                items = items.push(
                    progress_bar(0.0..=100.0, unlocked as f32 * 100.0 / achievements.len() as f32)
                        .girth(5)
                        .style(theme::progress),
                );
                for achievement in achievements {
                    let unlocked = achievement.unlock_time != 0;
                    let title = if achievement.hidden && !unlocked {
                        "Hidden achievement"
                    } else if achievement.display_name.is_empty() {
                        &achievement.name
                    } else {
                        &achievement.display_name
                    };
                    let description = if achievement.hidden && !unlocked {
                        "Unlock to reveal its details"
                    } else {
                        &achievement.description
                    };
                    let mut line = column![text(title).size(theme::META).font(theme::MEDIUM)].spacing(3);
                    if !description.is_empty() {
                        line = line.push(text(description).size(12).style(theme::muted));
                    }
                    items = items.push(
                        row![
                            icon(if unlocked { icons::TROPHY } else { icons::CIRCLE }, 16).style(theme::colored(
                                if unlocked { theme::ACCENT_HOVER } else { theme::FAINT }
                            )),
                            line.width(Fill),
                        ]
                        .spacing(10)
                        .align_y(Center),
                    );
                }
            }
        }
        container(items).padding(16).width(Fill).style(theme::card).into()
    }
}

/// Where `appid` is installed, from its `.acf` in the library folder. Reads
/// the disk: one small file.
fn install_folder(appid: u32) -> Result<PathBuf, String> {
    let library = LibraryFolder::default_location().ok_or("Can't find the library folder.")?;
    let app = library
        .read_acf(appid)
        .ok_or("Can't find where this game is installed.")?;
    library
        .install_path(&app.installdir)
        .map_err(|error| format!("Can't open the install folder: {error}"))
}

/// Starts the desktop's file manager on `folder` without waiting for it.
fn open_folder(folder: &Path) -> Result<(), String> {
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(windows) {
        "explorer"
    } else {
        "xdg-open"
    };
    let mut child = std::process::Command::new(opener)
        .arg(folder)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("Can't start {opener}: {error}"))?;
    // Reap it off the UI thread so it doesn't linger as a zombie. Its exit
    // status says nothing useful: `explorer` exits with 1 even when it worked.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// The main thing to do with a game, as a big button.
fn main_action<'a>(
    app: &'a OwnedApp,
    install: Option<&'a InstallState>,
    game: Option<&'a GameState>,
) -> Element<'a, Message> {
    let id = app.appid;
    let big = |content: Element<'a, Message>, message: Message| {
        button(container(content).center_x(Fill))
            .padding([13, 24])
            .width(ACTION_WIDTH)
            .on_press(message)
    };
    let label = |code: char, label: &'a str| icon_label(code, label, 16);

    match install {
        None if app.kind == AppKind::Dlc => note("Comes with its game").into(),
        None => big(label(icons::DOWNLOAD, "Install"), Message::Install(id))
            .style(theme::primary)
            .into(),
        Some(InstallState::Queued) => row![
            note("Queued"),
            icon_button(icons::X, "Cancel", Some(Message::Pause(id)))
        ]
        .spacing(8)
        .align_y(Center)
        .into(),
        Some(InstallState::Preparing) => row![
            note("Preparing…"),
            icon_button(icons::PAUSE, "Pause", Some(Message::Pause(id)))
        ]
        .spacing(8)
        .align_y(Center)
        .into(),
        Some(
            state @ (InstallState::Downloading { done, total, rate, .. }
            | InstallState::Verifying { done, total, rate, .. }),
        ) => {
            let percent = crate::library::percent(*done, *total);
            row![
                column![
                    progress_bar(0.0..=100.0, percent)
                        .length(ACTION_WIDTH)
                        .girth(6)
                        .style(theme::progress),
                    note(crate::library::progress_note(state, percent, *rate)),
                ]
                .spacing(6),
                icon_button(icons::PAUSE, "Pause", Some(Message::Pause(id))),
            ]
            .spacing(8)
            .align_y(Center)
            .into()
        }
        Some(InstallState::Paused(reason)) => column![
            big(label(icons::DOWNLOAD, "Resume"), Message::Install(id)).style(theme::primary),
            reason_under(note(reason.as_str())),
        ]
        .spacing(6)
        .into(),
        Some(InstallState::Failed(reason)) => column![
            big(label(icons::REFRESH, "Retry"), Message::Install(id)).style(theme::primary),
            reason_under(text(reason.as_str()).size(12).style(theme::colored(theme::DANGER))),
        ]
        .spacing(6)
        .into(),
        Some(InstallState::Installed {
            update_available,
            windows_build,
        }) => match game {
            Some(GameState::Running) => big(label(icons::STOP, "Stop"), Message::Stop(id))
                .style(theme::quiet_on_card)
                .into(),
            Some(GameState::Stopping) => note("Stopping…").into(),
            _ => {
                let platform = if *windows_build {
                    Platform::Windows
                } else {
                    Platform::current()
                };
                let mut line = row![].spacing(10).align_y(Center);
                match launch::for_platform(&app.launch, platform).first() {
                    Some(option) => {
                        line = line.push(
                            big(label(icons::PLAY, "Play"), Message::Launch(id, (*option).clone()))
                                .style(theme::primary),
                        );
                    }
                    None => line = line.push(note("Can't start")),
                }
                if *update_available {
                    line = line.push(
                        small(icon_label(icons::REFRESH, "Update", 14), Message::Install(id)).style(theme::primary),
                    );
                }
                if let Some(GameState::Failed { note: short, details }) = game {
                    let why = reason_under(text(short.as_str()).size(12).style(theme::colored(theme::DANGER)));
                    return column![line, hint(why, details)].spacing(6).into();
                }
                line.into()
            }
        },
    }
}

/// Why a download or a launch stopped, under the big button: as wide as
/// the button, wrapping and breaking long paths, so it can't stretch the bar.
fn reason_under<'a>(line: text::Text<'a>) -> Element<'a, Message> {
    container(line.wrapping(text::Wrapping::WordOrGlyph))
        .width(ACTION_WIDTH)
        .into()
}

fn news<'a>() -> Element<'a, Message> {
    placeholder(icons::NEWS, "News", "Updates and announcements from the developer.")
}

fn screenshots<'a>() -> Element<'a, Message> {
    placeholder(icons::IMAGE, "Screenshots", "Pictures from the store page.")
}
