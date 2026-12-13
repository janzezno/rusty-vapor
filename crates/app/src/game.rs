//! A game's page: hero banner, action bar, and what to manage or see.

use std::ffi::OsStr;
use std::path::PathBuf;
use std::process::Stdio;

use iced::widget::{button, column, container, image, progress_bar, row, scrollable, space, stack, text};
use iced::{Center, ContentFit, Element, Fill};
use steam_core::art::ArtKind;
use steam_core::depots::Platform;
use steam_core::games::{GameState, LaunchInfo};
use steam_core::installer::InstallState;
use steam_core::installs::LibraryFolder;
use steam_core::{AppKind, OwnedApp};

use crate::context_menu::context_menu;
use crate::library::{note, small};
use crate::shell::Page;
use crate::ui::{ago, avatar, caps, hint, icon, icon_button, icon_label, presence_color, seeded_color};
use crate::{App, Message, icons, theme};

const HERO_HEIGHT: f32 = 280.0;
const SIDE_WIDTH: f32 = 300.0;
/// Below this page width the side column moves under the main one, so
/// neither is squeezed.
const STACK_BELOW: f32 = 820.0;
/// Width of the big Play/Install button, and of the reason under it.
const ACTION_WIDTH: f32 = 170.0;
/// The narrowest page that fits the button, the five facts and the icons on
/// one line. Below it the facts get a line of their own under the button,
/// rather than squeeze into a column beside it.
const ACTION_ROW_FROM: f32 = 980.0;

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

        let main = column![self.manage(app), self.news_view(appid), self.screenshots_view(appid)]
            .spacing(16)
            .width(Fill);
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
            Some(handle) => image(handle)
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
            Some(handle) => image(handle).height(110).content_fit(ContentFit::ScaleDown).into(),
            None => text(&app.name).size(theme::TITLE).font(theme::BOLD).into(),
        };
        let id = app.appid;
        let banner = stack![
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
        .height(HERO_HEIGHT);
        context_menu(u64::from(id), banner, move || self.game_menu(id, true))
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
        let platform = match if windows {
            Platform::Windows
        } else {
            Platform::current()
        } {
            Platform::Windows => "Windows",
            Platform::MacOs => "macOS",
            Platform::Linux => "Linux",
        };

        let fact = |label: &str, value: String| {
            // A value keeps to one line: the row wraps whole facts instead.
            column![
                caps(label),
                text(value)
                    .size(theme::BODY_SIZE)
                    .font(theme::MEDIUM)
                    .wrapping(text::Wrapping::None)
            ]
            .spacing(4)
        };
        // A dash alone doesn't say why nothing is known, so say it on hover.
        let unknown = |label: &str, why: &'static str| -> Element<'a, Message> { hint(fact(label, "—".into()), why) };
        // The facts take what room is left and wrap on to more lines on a
        // narrow page instead of pushing the icons off the edge.
        let facts = row![
            fact("Platform", platform.to_owned()),
            fact(
                "Size",
                self.sizes
                    .get(&app.appid)
                    .map_or_else(|| "—".into(), |&bytes| crate::library::human_size(bytes)),
            ),
            // Only starts from rusty-vapor are known; "—" for none yet.
            match self.last_played.get(&app.appid) {
                Some(&when) => fact("Last played", ago(steam_core::played::now(), when)).into(),
                None => unknown("Last played", "Only games started from rusty-vapor are recorded."),
            },
            unknown("Playtime", "rusty-vapor doesn't track playtime yet."),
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

        let action = main_action(
            app,
            install,
            game,
            &self.launch_info,
            self.cloud_note(app.appid),
            self.cloud_syncing(app.appid),
        );
        let favourite = self.favourite_button(app.appid);
        let properties = icon_button(icons::SETTINGS, "Properties", Some(Message::OpenProperties(app.appid)));
        let bar: Element<'a, Message> = if self.page_width() < ACTION_ROW_FROM {
            column![
                row![action, space().width(Fill), favourite, properties]
                    .spacing(4)
                    .align_y(Center),
                facts,
            ]
            .spacing(16)
            .into()
        } else {
            row![action, facts, favourite, properties]
                .spacing(28)
                .align_y(Center)
                .into()
        };

        container(bar).padding([16, 20]).width(Fill).style(theme::card).into()
    }

    /// The heart that marks the game as a favourite, lit while it is one.
    fn favourite_button(&self, appid: u32) -> Element<'_, Message> {
        let favourite = self.favourites.contains(&appid);
        hint(
            button(icon(icons::HEART, 16))
                .padding(8)
                .style(theme::ghost_toggle(favourite))
                .on_press(Message::SetFavourite(appid, !favourite)),
            if favourite {
                "Remove from favourites"
            } else {
                "Add to favourites"
            },
        )
    }

    /// What the Properties dialog would change, and a way in.
    fn manage<'a>(&'a self, app: &'a OwnedApp) -> Element<'a, Message> {
        let id = app.appid;
        let mut items = column![
            row![
                column![
                    caps("Properties"),
                    text(self.properties_summary(id)).size(theme::META).style(theme::muted),
                ]
                .spacing(4)
                .width(Fill),
                button(icon_label(icons::SETTINGS, "Edit properties", 13))
                    .padding([5, 12])
                    .style(theme::quiet_on_card)
                    .on_press(Message::OpenProperties(id)),
            ]
            .align_y(Center)
            .spacing(12),
        ]
        .spacing(12);
        // A check that stopped is worth seeing without opening the dialog.
        if let Some(note) = self.verify_note(id) {
            items = items.push(note);
        }
        container(items).padding(16).width(Fill).style(theme::card).into()
    }

    /// Opens `appid`'s install folder in the desktop's file manager, or keeps
    /// why it couldn't for the game page to show.
    pub(crate) fn browse_files(&mut self, appid: u32) {
        self.browse_error = install_folder(appid)
            .and_then(|folder| open_external(folder.as_os_str()))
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
        let library = self.library.as_deref().map_or(&[][..], Vec::as_slice);
        for friend in playing {
            let row = button(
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
            .on_press(Message::OpenChat(Some(friend.steamid)));
            items = items.push(context_menu(friend.steamid, row, move || {
                crate::menus::friend(friend, None, library)
            }));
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
pub(crate) fn install_folder(appid: u32) -> Result<PathBuf, String> {
    let library = LibraryFolder::default_location().ok_or("Can't find the library folder.")?;
    let app = library
        .read_acf(appid)
        .ok_or("Can't find where this game is installed.")?;
    library
        .install_path(&app.installdir)
        .map_err(|error| format!("Can't open the install folder: {error}"))
}

/// How much room `appid` takes on disk, from its `.acf`; reads that file.
pub(crate) fn installed_size(appid: u32) -> Option<u64> {
    let library = LibraryFolder::default_location()?;
    library.read_acf(appid).map(|app| app.size_on_disk)
}

/// Opens `target`, a folder or a web address, in the desktop's file manager
/// or browser, without waiting for it.
pub(crate) fn open_external(target: &OsStr) -> Result<(), String> {
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(windows) {
        "explorer"
    } else {
        "xdg-open"
    };
    let mut child = std::process::Command::new(opener)
        .arg(target)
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
    info: &LaunchInfo,
    cloud: Option<Element<'a, Message>>,
    syncing: bool,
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
        Some(state @ (InstallState::Downloading { done, total, .. } | InstallState::Verifying { done, total, .. })) => {
            let percent = crate::library::percent(*done, *total);
            row![
                column![
                    progress_bar(0.0..=100.0, percent)
                        .length(ACTION_WIDTH)
                        .girth(6)
                        .style(theme::progress),
                    note(crate::library::progress_note(state, percent)),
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
                match crate::library::play_option(app, platform, info) {
                    // Play waits: the files may change under a game started now.
                    Some(_) if syncing => {
                        line = line.push(
                            button(container(label(icons::PLAY, "Play")).center_x(Fill))
                                .padding([13, 24])
                                .width(ACTION_WIDTH)
                                .style(theme::primary),
                        );
                    }
                    Some(option) => {
                        line = line.push(
                            big(label(icons::PLAY, "Play"), Message::Launch(id, option.clone())).style(theme::primary),
                        );
                    }
                    None => line = line.push(note("Can't start")),
                }
                if *update_available {
                    line = line.push(
                        small(icon_label(icons::REFRESH, "Update", 14), Message::Install(id)).style(theme::primary),
                    );
                }
                let mut below = column![line].spacing(6);
                if let Some(GameState::Failed { note: short, details }) = game {
                    let why = reason_under(text(short.as_str()).size(12).style(theme::colored(theme::DANGER)));
                    below = below.push(hint(why, details));
                }
                below.extend(cloud).into()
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
