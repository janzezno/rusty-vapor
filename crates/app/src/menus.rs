//! What each right-click menu offers, as plain lists of [`Entry`] values,
//! so which items show in which state can be tested without drawing.

use steam_core::depots::Platform;
use steam_core::friends::FriendRow;
use steam_core::games::GameState;
use steam_core::installer::{InstallState, VerifyResult};
use steam_core::{AppKind, OwnedApp, launch};

use crate::context_menu::Entry;
use crate::library::{Choice, play_option};
use crate::store_page::shot;
use crate::{App, Message, icons};

/// Which kind of friend request a row in the friends panel shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request {
    /// Someone asked the player.
    Received,
    /// The player asked someone.
    Sent,
}

impl App {
    /// The menu for a game, wherever it shows: a cover, a list row, or the
    /// banner of its own page (`on_page`, which leaves out "Open game page").
    pub(crate) fn game_menu(&self, appid: u32, on_page: bool) -> Vec<Entry<'_>> {
        let Some(app) = self
            .library
            .as_deref()
            .and_then(|apps| apps.iter().find(|a| a.appid == appid))
        else {
            return Vec::new();
        };
        let install = self.installs.get(&appid);
        let game = self.games.get(&appid);
        let running = matches!(game, Some(GameState::Running | GameState::Stopping));
        let installed = matches!(install, Some(InstallState::Installed { .. }));
        let favourite = self.favourites.contains(&appid);

        let mut items = self.main_items(app, install, game);
        if !on_page {
            items.push(Entry::item(icons::LIBRARY, "Open game page", Message::OpenGame(appid)));
        }
        items.push(Entry::item(
            icons::HEART,
            if favourite {
                "Remove from favourites"
            } else {
                "Add to favourites"
            },
            Message::SetFavourite(appid, !favourite),
        ));
        items.push(Entry::item(
            icons::SETTINGS,
            "Properties…",
            Message::OpenProperties(appid),
        ));
        if installed {
            items.push(Entry::Separator);
            items.push(Entry::item(
                icons::FOLDER_OPEN,
                "Browse local files",
                Message::BrowseFiles(appid),
            ));
            items.push(Entry::maybe(
                icons::SHIELD_CHECK,
                "Verify files",
                (!running).then_some(Message::Verify(appid)),
            ));
        }
        items.push(Entry::Separator);
        items.push(Entry::item(
            icons::EXTERNAL_LINK,
            "View in store",
            Message::OpenLink(store_url(appid)),
        ));
        items.push(Entry::item(
            icons::COPY,
            "Copy app ID",
            Message::CopyText(appid.to_string()),
        ));
        // Not while it runs, and only where Properties can ask to confirm:
        // anything on disk, even a download that stopped, but not one that
        // is still queued, downloading or being checked.
        let removable = matches!(
            install,
            Some(InstallState::Installed { .. } | InstallState::Paused(_) | InstallState::Failed(_))
        );
        if removable && !running {
            items.push(Entry::Separator);
            items.push(Entry::item(icons::TRASH, "Uninstall…", Message::AskUninstallInDialog(appid)).danger());
        }
        items
    }

    /// The menu's first items: what the big button on the game's page does,
    /// plus every other launch option and the update, when there are some.
    fn main_items<'a>(
        &self,
        app: &'a OwnedApp,
        install: Option<&InstallState>,
        game: Option<&GameState>,
    ) -> Vec<Entry<'a>> {
        let id = app.appid;
        let mut items = Vec::new();
        match install {
            None if app.kind == AppKind::Dlc => {}
            None => items.push(Entry::item(icons::DOWNLOAD, "Install", Message::Install(id))),
            Some(InstallState::Queued) => items.push(Entry::item(icons::X, "Cancel download", Message::Pause(id))),
            Some(InstallState::Preparing | InstallState::Downloading { .. }) => {
                items.push(Entry::item(icons::PAUSE, "Pause download", Message::Pause(id)));
            }
            Some(InstallState::Verifying { .. }) => {
                items.push(Entry::item(icons::PAUSE, "Pause file check", Message::Pause(id)));
            }
            Some(InstallState::Paused(_)) => items.push(Entry::item(icons::DOWNLOAD, "Resume", Message::Install(id))),
            Some(InstallState::Failed(_)) => items.push(Entry::item(icons::REFRESH, "Retry", Message::Install(id))),
            Some(InstallState::Installed {
                update_available,
                windows_build,
            }) => match game {
                Some(GameState::Running) => items.push(Entry::item(icons::STOP, "Stop", Message::Stop(id))),
                Some(GameState::Stopping) => items.push(Entry::maybe(icons::STOP, "Stopping…", None)),
                _ => {
                    let platform = if *windows_build {
                        Platform::Windows
                    } else {
                        Platform::current()
                    };
                    // Play waits while saves sync, as the big button does.
                    let syncing = self.cloud_syncing(id);
                    let launch = |option: &steam_core::launch::LaunchOption| {
                        (!syncing).then(|| Message::Launch(id, option.clone()))
                    };
                    let chosen = play_option(app, platform, &self.launch_info);
                    match chosen {
                        Some(option) => items.push(Entry::maybe(icons::PLAY, "Play", launch(option))),
                        None => items.push(Entry::maybe(icons::PLAY, "Can't start", None)),
                    }
                    let options = launch::for_platform(&app.launch, platform);
                    if options.len() > 1 {
                        for option in options.into_iter().filter(|o| Some(*o) != chosen) {
                            let label = format!("Play: {}", Choice(option.clone()));
                            items.push(Entry::maybe(icons::PLAY, label, launch(option)));
                        }
                    }
                    if *update_available {
                        items.push(Entry::item(icons::REFRESH, "Update", Message::Install(id)));
                    }
                }
            },
        }
        if !items.is_empty() {
            items.push(Entry::Separator);
        }
        items
    }

    /// The menu for a screenshot, on the game's page or open in the viewer.
    pub(crate) fn screenshot_menu(&self, appid: u32, index: usize, in_viewer: bool) -> Vec<Entry<'_>> {
        let Some(screenshot) = self.screenshots(appid).get(index) else {
            return Vec::new();
        };
        // The cached copy is shrunk; the browser gets the store's own.
        let (_, kind) = shot(appid, index, screenshot, true);
        let full = steam_core::art::url(appid, kind, &screenshot.full);
        let mut items = Vec::new();
        if !in_viewer {
            items.push(Entry::item(
                icons::IMAGE,
                "View larger",
                Message::ShowScreenshot(Some((appid, index))),
            ));
        }
        items.push(Entry::item(
            icons::EXTERNAL_LINK,
            "Open full size in browser",
            Message::OpenLink(full.clone()),
        ));
        items.push(Entry::item(icons::COPY, "Copy image link", Message::CopyText(full)));
        items
    }

    /// The menu for a game in the Downloads page's banner or lists.
    pub(crate) fn download_menu(&self, appid: u32) -> Vec<Entry<'_>> {
        let mut items = Vec::new();
        let install = self.installs.get(&appid);
        match install {
            Some(InstallState::Queued) => {
                items.push(Entry::item(icons::X, "Remove from the queue", Message::Pause(appid)))
            }
            Some(InstallState::Preparing | InstallState::Downloading { .. }) => {
                items.push(Entry::item(icons::PAUSE, "Pause download", Message::Pause(appid)));
            }
            Some(InstallState::Verifying { .. }) => {
                items.push(Entry::item(icons::PAUSE, "Pause file check", Message::Pause(appid)));
            }
            Some(InstallState::Paused(_)) => {
                items.push(Entry::item(icons::DOWNLOAD, "Resume", Message::Install(appid)));
            }
            Some(InstallState::Failed(_)) => items.push(Entry::item(icons::REFRESH, "Retry", Message::Install(appid))),
            Some(InstallState::Installed { .. }) | None => {}
        }
        let installed = matches!(install, Some(InstallState::Installed { .. }));
        let running = matches!(self.games.get(&appid), Some(GameState::Running | GameState::Stopping));
        if installed {
            // A check that stopped carries on where it was; any other starts anew.
            let label = match self.verified.get(&appid) {
                Some(VerifyResult::Paused) => "Resume file check",
                Some(VerifyResult::Failed(_)) => "Retry file check",
                _ => "Verify files",
            };
            items.push(Entry::maybe(
                icons::SHIELD_CHECK,
                label,
                (!running).then_some(Message::Verify(appid)),
            ));
        }
        if !items.is_empty() {
            items.push(Entry::Separator);
        }
        items.push(Entry::item(icons::LIBRARY, "Open game page", Message::OpenGame(appid)));
        if installed {
            items.push(Entry::item(
                icons::FOLDER_OPEN,
                "Browse local files",
                Message::BrowseFiles(appid),
            ));
        }
        items
    }
}

/// The menu for a news item on a game's page.
pub fn news(url: &str) -> Vec<Entry<'static>> {
    vec![
        Entry::item(
            icons::EXTERNAL_LINK,
            "Open in browser",
            Message::OpenLink(url.to_owned()),
        ),
        Entry::item(icons::COPY, "Copy link", Message::CopyText(url.to_owned())),
    ]
}

/// The menu for someone in the friends panel. `request` is set on a friend
/// request's row; `library` is what the player owns, to offer the page of
/// the game a friend is in.
pub fn friend(friend: &FriendRow, request: Option<Request>, library: &[OwnedApp]) -> Vec<Entry<'static>> {
    let id = friend.steamid;
    let mut items = Vec::new();
    match request {
        Some(Request::Received) => {
            items.push(Entry::item(icons::CHECK, "Accept", Message::AcceptFriend(id)));
            items.push(Entry::item(icons::X, "Ignore", Message::DeclineFriend(id)));
        }
        Some(Request::Sent) => items.push(Entry::item(icons::X, "Cancel request", Message::DeclineFriend(id))),
        None => {
            items.push(Entry::item(icons::MESSAGE, "Send message", Message::OpenChat(Some(id))));
            if let Some(game) = friend
                .playing_appid
                .and_then(|appid| library.iter().find(|a| a.appid == appid))
            {
                items.push(Entry::item(
                    icons::GAMEPAD,
                    format!("Open {}", game.name),
                    Message::OpenGame(game.appid),
                ));
            }
        }
    }
    items.push(Entry::Separator);
    items.push(Entry::item(
        icons::USER,
        "View profile",
        Message::OpenLink(format!("https://steamcommunity.com/profiles/{id}")),
    ));
    items.push(Entry::item(
        icons::COPY,
        "Copy friend code",
        Message::CopyText(friend_code(id).to_string()),
    ));
    items
}

/// The menu for a chat message. iced's text can't be selected, so this is
/// the way to copy one.
pub fn chat_message(text: &str) -> Vec<Entry<'static>> {
    vec![Entry::item(
        icons::COPY,
        "Copy text",
        Message::CopyText(text.to_owned()),
    )]
}

/// The game's store page.
pub fn store_url(appid: u32) -> String {
    format!("https://store.steampowered.com/app/{appid}/")
}

/// The friend code Steam shows for an account: its account id, the low 32
/// bits of its SteamID.
pub fn friend_code(steamid: u64) -> u32 {
    (steamid & 0xFFFF_FFFF) as u32
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};
    use std::sync::Arc;

    use steam_core::friends::Presence;
    use steam_core::launch::LaunchOption;

    use super::*;

    const ID: u32 = 404_410;

    fn option(executable: &str, description: &str, kind: &str) -> LaunchOption {
        LaunchOption {
            executable: executable.into(),
            arguments: String::new(),
            workingdir: String::new(),
            description: description.into(),
            kind: kind.into(),
            oslist: String::new(),
            arch: 0,
        }
    }

    fn game(launch: Vec<LaunchOption>) -> OwnedApp {
        OwnedApp {
            appid: ID,
            name: "Endless Sky".into(),
            kind: AppKind::Game,
            launch,
            linux_runtime: None,
            parent: None,
            art: Default::default(),
            auto_cloud: Default::default(),
        }
    }

    fn app_with(owned: OwnedApp, install: Option<InstallState>, state: Option<GameState>) -> App {
        let mut app = App::new();
        app.library = Some(Arc::new(vec![owned]));
        app.installs = Arc::new(install.map(|s| (ID, s)).into_iter().collect::<HashMap<_, _>>());
        app.games = Arc::new(state.map(|s| (ID, s)).into_iter().collect::<HashMap<_, _>>());
        app
    }

    fn installed() -> Option<InstallState> {
        Some(InstallState::Installed {
            update_available: false,
            windows_build: false,
        })
    }

    fn labels(entries: &[Entry<'_>]) -> Vec<String> {
        entries.iter().map(|e| e.label().to_owned()).collect()
    }

    fn find<'e>(entries: &'e [Entry<'_>], label: &str) -> &'e Entry<'e> {
        entries
            .iter()
            .find(|e| e.label() == label)
            .unwrap_or_else(|| panic!("no {label:?} in {:?}", labels(entries)))
    }

    #[test]
    fn a_game_not_installed_offers_install_and_no_uninstall() {
        let app = app_with(game(vec![option("game", "", "default")]), None, None);
        let menu = labels(&app.game_menu(ID, false));
        assert_eq!(menu[0], "Install");
        assert!(menu.contains(&"Open game page".to_owned()));
        assert!(!menu.contains(&"Uninstall…".to_owned()));
        assert!(!menu.contains(&"Verify files".to_owned()));
    }

    #[test]
    fn a_running_game_offers_stop_and_cannot_be_checked_or_uninstalled() {
        let app = app_with(
            game(vec![option("game", "", "default")]),
            installed(),
            Some(GameState::Running),
        );
        let menu = app.game_menu(ID, false);
        assert_eq!(menu[0].label(), "Stop");
        assert!(!find(&menu, "Verify files").enabled());
        assert!(!labels(&menu).contains(&"Uninstall…".to_owned()));
    }

    #[test]
    fn every_launch_option_gets_a_play_item() {
        let app = app_with(
            game(vec![
                option("game", "", "default"),
                option("editor", "Map editor", "option1"),
            ]),
            installed(),
            None,
        );
        let menu = app.game_menu(ID, false);
        assert!(find(&menu, "Play").enabled());
        assert!(find(&menu, "Play: Map editor").enabled());
        assert!(find(&menu, "Uninstall…").enabled());
    }

    #[test]
    fn play_waits_while_saves_sync() {
        let mut app = app_with(game(vec![option("game", "", "default")]), installed(), None);
        app.cloud = Arc::new(
            [(ID, steam_core::syncs::CloudState::Syncing { launching: false })]
                .into_iter()
                .collect(),
        );
        assert!(!find(&app.game_menu(ID, false), "Play").enabled());
    }

    #[test]
    fn a_favourite_can_be_unmarked() {
        let mut app = app_with(game(Vec::new()), None, None);
        app.favourites = Arc::new(HashSet::from([ID]));
        let menu = app.game_menu(ID, true);
        assert!(labels(&menu).contains(&"Remove from favourites".to_owned()));
        assert!(!labels(&menu).contains(&"Open game page".to_owned()));
    }

    #[test]
    fn a_stopped_download_can_still_be_uninstalled() {
        let app = app_with(game(Vec::new()), Some(InstallState::Paused("Paused".into())), None);
        let menu = app.game_menu(ID, false);
        assert_eq!(menu[0].label(), "Resume");
        assert!(find(&menu, "Uninstall…").enabled());
    }

    #[test]
    fn a_download_in_progress_cannot_be_uninstalled() {
        for state in [InstallState::Queued, InstallState::Preparing] {
            let app = app_with(game(Vec::new()), Some(state), None);
            assert!(!labels(&app.game_menu(ID, false)).contains(&"Uninstall…".to_owned()));
        }
    }

    #[test]
    fn an_unknown_game_has_no_menu() {
        let app = app_with(game(Vec::new()), None, None);
        assert!(app.game_menu(ID + 1, false).is_empty());
    }

    #[test]
    fn a_screenshot_links_to_the_stores_full_size_picture() {
        let mut app = app_with(game(Vec::new()), None, None);
        let _ = app.on_client(steam_core::Update::StorePage {
            appid: ID,
            result: Ok(Arc::new(steam_core::store::StorePage {
                news: None,
                screenshots: Some(vec![steam_core::store::Screenshot {
                    thumbnail: "ss_a.600x338.jpg".into(),
                    full: "ss_a.1920x1080.jpg".into(),
                }]),
            })),
        });
        let menu = app.screenshot_menu(ID, 0, false);
        assert_eq!(
            labels(&menu),
            ["View larger", "Open full size in browser", "Copy image link"]
        );
        let Entry::Item {
            message: Some(Message::CopyText(link)),
            ..
        } = &menu[2]
        else {
            panic!("copy item has no text");
        };
        assert!(link.ends_with(&format!("/{ID}/ss_a.1920x1080.jpg")), "{link}");
        assert_eq!(
            labels(&app.screenshot_menu(ID, 0, true))[0],
            "Open full size in browser"
        );
        assert!(app.screenshot_menu(ID, 1, false).is_empty());
    }

    fn friend_row(playing_appid: Option<u32>) -> FriendRow {
        FriendRow {
            steamid: 76_561_197_960_287_930,
            name: "Gabe".into(),
            persona_name: None,
            presence: Presence::InGame,
            playing: None,
            playing_appid,
            avatar: None,
            last_seen: None,
            unread: 0,
        }
    }

    #[test]
    fn a_friend_in_an_owned_game_offers_its_page() {
        let library = [game(Vec::new())];
        let menu = friend(&friend_row(Some(ID)), None, &library);
        assert!(labels(&menu).contains(&"Open Endless Sky".to_owned()));
        let elsewhere = friend(&friend_row(Some(ID + 1)), None, &library);
        assert!(!labels(&elsewhere).iter().any(|l| l.starts_with("Open ")));
    }

    #[test]
    fn requests_offer_their_answers() {
        let row = friend_row(None);
        assert_eq!(
            labels(&friend(&row, Some(Request::Received), &[]))[..2],
            ["Accept", "Ignore"]
        );
        assert_eq!(labels(&friend(&row, Some(Request::Sent), &[]))[0], "Cancel request");
    }

    #[test]
    fn the_friend_code_is_the_account_id() {
        assert_eq!(friend_code(76_561_197_960_287_930), 22_202);
    }

    #[test]
    fn a_queued_download_can_leave_the_queue() {
        let app = app_with(game(Vec::new()), Some(InstallState::Queued), None);
        let menu = labels(&app.download_menu(ID));
        assert_eq!(menu, ["Remove from the queue", "", "Open game page"]);
    }
}
