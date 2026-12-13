//! rusty-vapor: the desktop app.
//!
//! All network work happens in the `steam-core` client task. This file only
//! keeps screen state, renders it, and turns button presses into commands.

// Without this a release build on Windows opens a console window behind the app.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod clock;
mod cloud;
mod context_menu;
mod downloads;
mod friends;
mod game;
mod grid;
mod icons;
mod library;
mod login;
mod menus;
mod pictures;
mod properties;
mod settings;
mod shell;
mod speed;
mod store_page;
mod theme;
mod ui;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use iced::futures::SinkExt;
use iced::widget::{column, container, operation, qr_code, row, scrollable, text};
use iced::{Element, Fill, Size, Subscription, Task};
use shell::{Account, DownloadSummary, Page};
use steam_core::art::{ArtKind, ArtRequest};
use steam_core::client::Secret;
use steam_core::friends::{FriendsView, Status};
use steam_core::games::{GameState, LaunchInfo};
use steam_core::installer::{InstallState, VerifyResult};
use steam_core::launch::LaunchOption;
use steam_core::store::StoreResult;
use steam_core::syncs::{CloudAnswer, CloudState};
use steam_core::{Achievement, Command, CommandSender, OwnedApp, Update};

/// The narrowest window that docks the whole friends panel beside the page.
/// Below it the panel would take a third of the window, so it docks as a
/// strip of faces instead.
const DOCK_FRIENDS_FROM: f32 = 1200.0;

fn main() -> iced::Result {
    tracing_subscriber::fmt()
        .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "warn,steam_core=info,steam_net=info".into()))
        .init();

    let mut app = iced::application(App::new, App::update, App::view)
        .title("rusty-vapor")
        .subscription(App::subscription)
        .theme(|_: &App| theme::theme())
        .style(|_, theme| theme::app_style(theme))
        .default_font(theme::BODY)
        .window(iced::window::Settings {
            size: Size::new(1280.0, 800.0),
            min_size: Some(Size::new(960.0, 600.0)),
            ..iced::window::Settings::default()
        });
    for font in theme::FONTS {
        app = app.font(font);
    }
    app.run()
}

#[derive(Debug, Clone)]
enum Message {
    ClientReady(CommandSender),
    Client(Update),
    AccountChanged(String),
    PasswordChanged(Secret),
    CodeChanged(Secret),
    SubmitLogin,
    UseQr,
    SubmitCode,
    CancelLogin,
    Logout,
    FilterChanged(String),
    /// Empty the search and show everything, from the "nothing matches" note.
    ClearFilters,
    /// Shows or hides one kind of app in the library.
    ToggleKind(library::Kind),
    /// Marks a game as a favourite, or unmarks it.
    SetFavourite(u32, bool),
    SetShow(library::Show),
    SetSort(library::Sort),
    SetView(library::View),
    Scrolled(scrollable::Viewport),
    /// The wheel turned over something drawn on top of the library, such as
    /// its pinned heading: scroll the library anyway.
    ScrollLibrary(iced::mouse::ScrollDelta),
    Install(u32),
    Pause(u32),
    /// Ask before uninstalling (`Some`), or drop the question (`None`).
    AskUninstall(Option<u32>),
    Uninstall(u32),
    /// Open the game's Properties dialog already asking whether to
    /// uninstall it, for menus away from its row.
    AskUninstallInDialog(u32),
    /// Open the game's install folder in the file manager.
    BrowseFiles(u32),
    /// Check the game's files and repair what doesn't match.
    Verify(u32),
    Launch(u32, LaunchOption),
    Stop(u32),
    SetCompatTool(u32, String),
    BandwidthInput(String),
    SaveBandwidthLimit,
    /// A second passed while a game downloads: note its speeds for the graph.
    SampleSpeed,
    Navigate(Page),
    OpenGame(u32),
    RefreshAchievements(u32),
    /// The pointer entered (`true`) or left a library row.
    Hover(u32, library::Spot, bool),
    ToggleFriends,
    /// Open (`true`) or close the friends list over the page, on a window
    /// too narrow to dock it.
    ShowFriendsList(bool),
    /// Show or hide the incoming friend requests.
    ToggleRequests,
    SetStatus(Status),
    AddFriendInput(String),
    AddFriend,
    AcceptFriend(u64),
    DeclineFriend(u64),
    /// Show a friend's chat, or the list (`None`).
    OpenChat(Option<u64>),
    ChatInput(String),
    SendChat,
    WindowFocused(bool),
    /// The window's new size, for pages that change layout when narrow and
    /// for the screenshot viewer.
    WindowResized(Size),
    /// A picture finished decoding, from this file; `None` when it couldn't be.
    Decoded((u32, ArtKind), std::path::PathBuf, Option<pictures::Picture>),
    /// Open a game's Properties dialog.
    OpenProperties(u32),
    /// Close it, keeping the launch options if they read.
    CloseProperties,
    /// The launch options field changed.
    PropertiesLine(String),
    /// Enter in the launch options field.
    SaveProperties,
    /// Which launch option Play starts a game with (`None`: the first).
    SetStartOption(u32, Option<LaunchOption>),
    /// The player's answer to a game's Steam Cloud question.
    CloudAnswer(u32, CloudAnswer),
    /// Open a web page in the browser.
    OpenLink(String),
    /// Put text on the clipboard, from a right-click menu.
    CopyText(String),
    /// Show one of a game's screenshots large, by its place on the store
    /// page, or close the viewer (`None`).
    ShowScreenshot(Option<(u32, usize)>),
    /// The arrow keys in the screenshot viewer: the next one (`true`) or
    /// the one before.
    StepScreenshot(bool),
}

enum Screen {
    Busy(String),
    Login {
        error: Option<String>,
    },
    Code {
        prompt: String,
        mobile_approval: bool,
        error: Option<String>,
    },
    Waiting(String),
    Qr(Option<qr_code::Data>),
    Library,
}

struct App {
    client: Option<CommandSender>,
    screen: Screen,
    /// Shown above the current screen when the connection is in trouble.
    banner: Option<String>,

    account: String,
    password: Secret,
    code: Secret,

    signed_in_as: Option<String>,
    library: Option<Arc<Vec<OwnedApp>>>,
    filter: String,
    /// The kinds of app the library lists.
    kinds: HashSet<library::Kind>,
    show: library::Show,
    sort: library::Sort,
    view: library::View,
    /// Apps that are on disk or on their way, to filter and sort by.
    installed: HashSet<u32>,
    /// Indices into `library` that pass the filter, in display order.
    visible: Vec<usize>,
    scroll_y: f32,
    /// The library is scrolled as far down as it goes.
    scrolled_to_end: bool,
    viewport_height: f32,
    viewport_width: f32,
    window_size: Size,

    installs: Arc<HashMap<u32, InstallState>>,
    games: Arc<HashMap<u32, GameState>>,
    /// Games whose Steam Cloud files are syncing or wait on the player.
    cloud: Arc<HashMap<u32, CloudState>>,
    launch_info: Arc<LaunchInfo>,
    /// When each game was last started here, as Unix seconds.
    last_played: Arc<HashMap<u32, u64>>,
    /// The games marked as favourites.
    favourites: Arc<HashSet<u32>>,
    /// The signed-in account owns at least one favourite. The saved set is
    /// shared by every account on this machine, so it can name games only
    /// another account owns.
    owns_favourite: bool,
    /// The app whose row asks "Uninstall?".
    confirm_uninstall: Option<u32>,
    /// Why the file manager didn't open, and for which app.
    browse_error: Option<(u32, String)>,
    /// How the last file check of each app ended, while the app stays
    /// installed.
    verified: HashMap<u32, VerifyResult>,
    /// The library row under the pointer.
    hovered: Option<(u32, library::Spot)>,
    /// Pictures on disk, and the decoded ones.
    art: pictures::Pictures,
    /// Pictures already asked for, so each is asked for once.
    art_requested: HashSet<(u32, ArtKind)>,
    achievements: HashMap<u32, Result<Vec<Achievement>, String>>,
    achievement_requests: HashMap<u32, u64>,
    /// Each game's news and screenshots, once its page has asked.
    store_pages: HashMap<u32, StoreResult>,
    /// The screenshot the viewer shows: the game and its place on the store page.
    screenshot: Option<(u32, usize)>,
    next_achievement_request: u64,
    page: Page,
    /// Apps whose download finished since the app started, oldest first.
    finished: Vec<u32>,

    friends: Arc<FriendsView>,
    show_friends: bool,
    /// The friends list is open over the page; only read on a narrow window.
    friends_list_open: bool,
    requests_open: bool,
    /// What is typed in the friends panel's "add friend" field.
    add_friend: String,
    /// What is typed in the open chat.
    chat_input: String,
    bandwidth_input: String,
    bandwidth_error: Option<String>,
    /// The saved bandwidth limit in bytes per second; 0 for none.
    bandwidth_limit: u64,
    /// The download and disk write speeds, sampled every second while a game
    /// downloads.
    speed: speed::History,
    /// The speed graph as last drawn; cleared when there is something new to draw.
    speed_graph: iced::widget::canvas::Cache,
    /// The download the Downloads page's banner shows.
    download_banner: Option<downloads::Banner>,
    /// The Properties dialog, while it is open.
    properties: Option<properties::PropertiesState>,
    /// How much room each installed game takes, as of when its page or
    /// dialog was last opened.
    sizes: HashMap<u32, u64>,
}

impl App {
    fn new() -> Self {
        App {
            client: None,
            screen: Screen::Busy("Starting…".into()),
            banner: None,
            account: String::new(),
            password: Secret::default(),
            code: Secret::default(),
            signed_in_as: None,
            library: None,
            filter: String::new(),
            kinds: library::Kind::DEFAULT.into_iter().collect(),
            show: library::Show::All,
            sort: library::Sort::Name,
            view: library::View::Grid,
            installed: HashSet::new(),
            visible: Vec::new(),
            scroll_y: 0.0,
            scrolled_to_end: false,
            viewport_height: 600.0,
            viewport_width: 800.0,
            window_size: Size::new(1280.0, 800.0),
            installs: Arc::default(),
            games: Arc::default(),
            cloud: Arc::default(),
            launch_info: Arc::default(),
            last_played: Arc::default(),
            favourites: Arc::default(),
            owns_favourite: false,
            confirm_uninstall: None,
            browse_error: None,
            verified: HashMap::new(),
            hovered: None,
            art: pictures::Pictures::default(),
            art_requested: HashSet::new(),
            achievements: HashMap::new(),
            achievement_requests: HashMap::new(),
            store_pages: HashMap::new(),
            screenshot: None,
            next_achievement_request: 0,
            page: Page::Library,
            finished: Vec::new(),
            friends: Arc::default(),
            show_friends: true,
            friends_list_open: false,
            requests_open: false,
            add_friend: String::new(),
            chat_input: String::new(),
            bandwidth_input: String::new(),
            bandwidth_error: None,
            bandwidth_limit: 0,
            speed: speed::History::default(),
            speed_graph: iced::widget::canvas::Cache::new(),
            download_banner: None,
            properties: None,
            sizes: HashMap::new(),
        }
    }

    fn send(&self, command: Command) {
        if let Some(client) = &self.client {
            client.send(command);
        }
    }

    fn request_achievements(&mut self, appid: u32) {
        self.next_achievement_request = self.next_achievement_request.wrapping_add(1);
        let request_id = self.next_achievement_request;
        self.achievements.remove(&appid);
        self.achievement_requests.insert(appid, request_id);
        self.send(Command::WantAchievements { appid, request_id });
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        let task = self.handle(message);
        // Whatever the message, the pictures it made the page want start
        // decoding. Most messages queue none, and batching would still box a
        // stream for each (iced 0.14 `Task::batch`), so only batch real work.
        match self.art.start() {
            Some(decoding) => Task::batch([task, decoding]),
            None => task,
        }
    }

    fn handle(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::ClientReady(client) => self.client = Some(client),
            Message::Client(update) => return self.on_client(update),
            Message::AccountChanged(v) => self.account = v,
            Message::PasswordChanged(v) => self.password = v,
            Message::CodeChanged(v) => self.code = v,
            Message::SubmitLogin => {
                if !self.account.trim().is_empty() && !self.password.expose().is_empty() {
                    let command = Command::LoginWithPassword {
                        account: self.account.trim().to_owned(),
                        // Taken out of the state so the password is not kept around.
                        password: std::mem::take(&mut self.password),
                    };
                    self.send(command);
                }
            }
            Message::UseQr => self.send(Command::LoginWithQr),
            Message::SubmitCode => {
                if !self.code.expose().trim().is_empty() {
                    let command = Command::SubmitCode(std::mem::take(&mut self.code));
                    self.send(command);
                }
            }
            Message::CancelLogin => self.send(Command::CancelLogin),
            Message::Logout => {
                self.send(Command::Logout);
                self.library = None;
                self.achievements.clear();
                self.achievement_requests.clear();
                self.signed_in_as = None;
                self.properties = None;
                self.page = Page::Library;
                self.screen = Screen::Busy("Signing out…".into());
            }
            Message::FilterChanged(filter) => {
                self.filter = filter;
                return self.refilter();
            }
            Message::ClearFilters => {
                self.filter.clear();
                self.show = library::Show::All;
                self.kinds = library::Kind::DEFAULT.into_iter().collect();
                return self.refilter();
            }
            Message::ToggleKind(kind) => {
                if !self.kinds.remove(&kind) {
                    self.kinds.insert(kind);
                }
                return self.refilter();
            }
            Message::SetFavourite(appid, favourite) => {
                self.send(Command::SetFavourite { appid, favourite });
            }
            Message::SetShow(show) => {
                self.show = show;
                return self.refilter();
            }
            Message::SetSort(sort) => {
                self.sort = sort;
                return self.refilter();
            }
            Message::SetView(view) => {
                self.view = view;
                return self.refilter();
            }
            Message::Scrolled(viewport) => {
                self.scroll_y = viewport.absolute_offset().y;
                self.viewport_height = viewport.bounds().height;
                self.viewport_width = viewport.bounds().width;
                self.scrolled_to_end = self.scroll_y + self.viewport_height >= viewport.content_bounds().height - 1.0;
                self.want_art();
            }
            Message::ScrollLibrary(delta) => {
                // The same steps the scrollable takes for the wheel itself.
                let y = match delta {
                    iced::mouse::ScrollDelta::Lines { y, .. } => y * 60.0,
                    iced::mouse::ScrollDelta::Pixels { y, .. } => y,
                };
                return operation::scroll_by(library::list_id(), scrollable::AbsoluteOffset { x: 0.0, y: -y });
            }
            Message::Install(appid) => self.send(Command::Install(appid)),
            Message::Pause(appid) => self.send(Command::Pause(appid)),
            Message::AskUninstall(appid) => self.confirm_uninstall = appid,
            Message::Uninstall(appid) => {
                self.confirm_uninstall = None;
                self.send(Command::Uninstall(appid));
            }
            Message::AskUninstallInDialog(appid) => {
                // Opening the dialog clears any question, so ask after.
                let task = self.open_properties(appid);
                self.confirm_uninstall = Some(appid);
                return task;
            }
            Message::BrowseFiles(appid) => self.browse_files(appid),
            Message::Verify(appid) => self.send(Command::Verify(appid)),
            Message::Launch(appid, option) => self.send(Command::Launch { appid, option }),
            Message::Stop(appid) => self.send(Command::Stop(appid)),
            Message::OpenProperties(appid) => return self.open_properties(appid),
            Message::CloseProperties => self.close_properties(),
            Message::PropertiesLine(line) => self.edit_properties_line(line),
            Message::SaveProperties => self.submit_properties(),
            Message::SetStartOption(appid, option) => self.send(Command::SetStartOption { appid, option }),
            Message::CloudAnswer(appid, answer) => self.send(Command::CloudAnswer { appid, answer }),
            Message::SetCompatTool(appid, tool) => self.send(Command::SetCompatTool {
                appid,
                tool: Some(tool),
            }),
            Message::BandwidthInput(input) => {
                self.bandwidth_input = input;
                self.bandwidth_error = None;
            }
            Message::SaveBandwidthLimit => {
                let input = self.bandwidth_input.trim();
                let bytes = if input.is_empty() {
                    Some(0)
                } else {
                    input
                        .parse::<f64>()
                        .ok()
                        .filter(|value| value.is_finite() && *value >= 0.01 && *value <= 10_000.0)
                        .map(|value| (value * 1_000_000.0).round() as u64)
                };
                match bytes {
                    Some(bytes) => self.send(Command::SetBandwidthLimit(bytes)),
                    None => self.bandwidth_error = Some("Enter 0.01–10,000 MB/s, or leave blank for no limit.".into()),
                }
            }
            Message::SampleSpeed => {
                let at = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs());
                self.speed.push(self.speed_now(), at);
                self.speed_graph.clear();
            }
            Message::OpenGame(appid) => {
                self.page = Page::Game(appid);
                self.hovered = None;
                self.confirm_uninstall = None;
                self.browse_error = None;
                self.remember_size(appid);
                self.screenshot = None;
                // Answered from memory or disk while the last fetch is fresh.
                self.send(Command::WantStorePage(appid));
                self.want_page_art();
                self.request_achievements(appid);
            }
            Message::RefreshAchievements(appid) => {
                self.request_achievements(appid);
            }
            Message::Navigate(page) => {
                self.page = page;
                self.hovered = None;
                self.screenshot = None;
                match page {
                    // The list is rebuilt from the top when it comes back.
                    Page::Library => return self.scroll_to_top(),
                    Page::Downloads | Page::Game(_) | Page::Settings => self.want_page_art(),
                }
            }
            Message::Hover(appid, spot, true) => self.hovered = Some((appid, spot)),
            Message::Hover(appid, spot, false) => {
                // Leaving one row can arrive after entering the next.
                if self.hovered == Some((appid, spot)) {
                    self.hovered = None;
                }
            }
            Message::ToggleFriends => self.show_friends = !self.show_friends,
            Message::ShowFriendsList(open) => self.friends_list_open = open,
            Message::ToggleRequests => self.requests_open = !self.requests_open,
            Message::SetStatus(status) => self.send(Command::SetStatus(status)),
            Message::AddFriendInput(input) => self.add_friend = input,
            Message::AddFriend => {
                let input = self.add_friend.trim();
                if !input.is_empty() {
                    self.send(Command::AddFriend(input.to_owned()));
                }
            }
            Message::AcceptFriend(id) => self.send(Command::AcceptFriend(id)),
            Message::DeclineFriend(id) => self.send(Command::DeclineFriend(id)),
            Message::OpenChat(friend) => {
                self.chat_input.clear();
                self.send(Command::OpenChat(friend));
                if friend.is_some() {
                    // It can be opened from a game's page with the panel hidden.
                    self.show_friends = true;
                    return operation::focus(friends::chat_input_id());
                }
            }
            Message::ChatInput(input) => {
                if let Some(chat) = &self.friends.chat
                    && !input.trim().is_empty()
                {
                    self.send(Command::Typing(chat.friend.steamid));
                }
                self.chat_input = input;
            }
            Message::SendChat => {
                if let Some(chat) = &self.friends.chat
                    && !self.chat_input.trim().is_empty()
                {
                    let text = std::mem::take(&mut self.chat_input);
                    self.send(Command::SendMessage {
                        to: chat.friend.steamid,
                        text,
                    });
                }
            }
            Message::WindowFocused(focused) => self.send(Command::WindowFocused(focused)),
            Message::WindowResized(size) => self.window_size = size,
            Message::Decoded(key, path, picture) => self.art.insert(key, path, picture),
            Message::OpenLink(url) => {
                if let Err(err) = game::open_external(url.as_ref()) {
                    tracing::warn!(%err, "could not open a link");
                }
            }
            Message::CopyText(text) => return iced::clipboard::write(text),
            Message::ShowScreenshot(shown) => {
                self.screenshot = shown;
                self.want_page_art();
            }
            Message::StepScreenshot(forward) => {
                if let Some((appid, index)) = self.screenshot {
                    let count = self.screenshots(appid).len();
                    let next = if forward { index + 1 } else { index.wrapping_sub(1) };
                    if next < count {
                        self.screenshot = Some((appid, next));
                        self.want_page_art();
                    }
                }
            }
        }
        Task::none()
    }

    fn on_client(&mut self, update: Update) -> Task<Message> {
        if !matches!(update, Update::Disconnected(_)) {
            self.banner = None;
        }
        match update {
            Update::Busy(status) => {
                // Keep the library visible while it refreshes in the background.
                if !matches!(self.screen, Screen::Library) {
                    self.screen = Screen::Busy(status);
                }
            }
            Update::NeedLogin { error } => {
                self.library = None;
                self.achievements.clear();
                self.achievement_requests.clear();
                self.signed_in_as = None;
                self.screen = Screen::Login { error };
            }
            Update::NeedCode {
                prompt,
                mobile_approval,
                error,
            } => {
                self.screen = Screen::Code {
                    prompt,
                    mobile_approval,
                    error,
                };
            }
            Update::WaitingApproval(text) => self.screen = Screen::Waiting(text),
            Update::QrCode(url) => self.screen = Screen::Qr(qr_code::Data::new(url).ok()),
            Update::LoggedOn { account_name, .. } => {
                self.signed_in_as = Some(account_name);
                if let Page::Game(appid) = self.page {
                    self.request_achievements(appid);
                }
                // A cached library may already be on screen; keep it.
                if !matches!(self.screen, Screen::Library) {
                    self.screen = Screen::Busy("Loading your library…".into());
                }
            }
            Update::Library(apps) => {
                let first = !matches!(self.screen, Screen::Library);
                self.library = Some(apps);
                self.screen = Screen::Library;
                // A refresh keeps the scroll position; a new list starts at the top.
                self.update_visible();
                if first {
                    return self.scroll_to_top();
                }
                self.want_art();
            }
            Update::Verified { appid, result } => {
                if !matches!(result, VerifyResult::Done { .. }) {
                    // Not completed: it shows with the paused or failed
                    // downloads instead.
                    self.finished.retain(|id| *id != appid);
                }
                if matches!(result, VerifyResult::Done { .. }) {
                    self.remember_size(appid);
                }
                self.verified.insert(appid, result);
            }
            Update::Installs(installs) => {
                for (appid, state) in installs.iter() {
                    let was_busy = self.installs.get(appid).is_some_and(downloads::in_progress);
                    if was_busy && matches!(state, InstallState::Installed { .. }) {
                        self.finished.retain(|id| id != appid);
                        self.finished.push(*appid);
                        self.remember_size(*appid);
                    }
                }
                let banner = downloads::next_banner(self.download_banner, &installs);
                if banner.map(|b| b.appid) != self.download_banner.map(|b| b.appid) {
                    // The graph belongs to the game on the banner.
                    self.speed = speed::History::default();
                    self.speed_graph.clear();
                }
                self.download_banner = banner;
                // A check's result holds only until the app is queued,
                // updated or uninstalled.
                self.verified
                    .retain(|appid, _| matches!(installs.get(appid), Some(InstallState::Installed { .. })));
                // An uninstalled game has no size to show; a reinstall reads it again.
                self.sizes
                    .retain(|appid, _| matches!(installs.get(appid), Some(InstallState::Installed { .. })));
                self.installs = installs;
                if self.page == Page::Downloads {
                    self.want_these(self.downloads_art());
                }
                if self.set_installed() {
                    self.update_visible();
                    self.want_art();
                }
            }
            Update::Games(games) => {
                if let Page::Game(appid) = self.page
                    && matches!(self.games.get(&appid), Some(GameState::Running | GameState::Stopping))
                    && !matches!(games.get(&appid), Some(GameState::Running | GameState::Stopping))
                {
                    self.request_achievements(appid);
                }
                self.games = games;
            }
            Update::Cloud(cloud) => self.cloud = cloud,
            Update::LaunchInfo(info) => self.launch_info = info,
            Update::LastPlayed(played) => {
                self.last_played = played;
                self.want_art();
            }
            Update::Favourites(favourites) => {
                self.favourites = favourites;
                return self.refilter();
            }
            Update::Friends(friends) => self.friends = friends,
            Update::Art(art) => {
                self.art.set_index(art);
                self.want_page_art();
            }
            Update::Achievements {
                appid,
                request_id,
                result,
            } => {
                if self.achievement_requests.get(&appid) == Some(&request_id) {
                    self.achievements.insert(appid, result);
                }
            }
            Update::BandwidthLimit { bytes_per_sec, error } => {
                self.bandwidth_limit = bytes_per_sec;
                self.speed_graph.clear();
                self.bandwidth_input = if bytes_per_sec == 0 {
                    String::new()
                } else {
                    format!("{}", bytes_per_sec as f64 / 1_000_000.0)
                };
                self.bandwidth_error = error;
            }
            Update::StorePage { appid, result } => {
                self.store_pages.insert(appid, result);
                if self.page == Page::Game(appid) {
                    self.want_page_art();
                }
            }
            Update::Disconnected(text) => {
                self.banner = Some(text);
                for appid in self.achievement_requests.keys() {
                    if !self.achievements.contains_key(appid) {
                        self.achievements
                            .insert(*appid, Err("Connect to Steam to see achievements.".into()));
                    }
                }
                self.achievement_requests.clear();
            }
        }
        Task::none()
    }

    /// Recomputes which rows are shown and jumps back to the top.
    fn refilter(&mut self) -> Task<Message> {
        self.update_visible();
        self.scroll_to_top()
    }

    fn scroll_to_top(&mut self) -> Task<Message> {
        self.scroll_y = 0.0;
        self.scrolled_to_end = false;
        self.want_art();
        operation::snap_to(library::list_id(), scrollable::RelativeOffset::START)
    }

    fn subscription(&self) -> Subscription<Message> {
        // The speed is sampled only while something downloads, whatever page
        // is open, so the graph has a history when the page opens and no
        // timer runs while idle.
        let sampler = if self.downloading() {
            iced::time::every(std::time::Duration::from_secs(1)).map(|_| Message::SampleSpeed)
        } else {
            Subscription::none()
        };
        // Only while the dialog or the viewer is up, so keys cost nothing otherwise.
        let escape = if self.screenshot.is_some() {
            iced::event::listen_with(viewer_key)
        } else if self.properties.is_some() {
            iced::event::listen_with(escape_pressed)
        } else {
            Subscription::none()
        };
        Subscription::batch([
            Subscription::run(client_worker),
            iced::event::listen_with(window_event),
            sampler,
            escape,
        ])
    }

    /// Whether a game is downloading now (not waiting or preparing).
    fn downloading(&self) -> bool {
        self.installs
            .values()
            .any(|s| matches!(s, InstallState::Downloading { .. }))
    }

    /// How fast what is downloading arrives and is written to disk.
    fn speed_now(&self) -> speed::Sample {
        let mut now = speed::Sample::default();
        for state in self.installs.values() {
            if let InstallState::Downloading { rate, network_rate, .. } = state {
                now.download += network_rate;
                now.disk += rate;
            }
        }
        now
    }

    fn view(&self) -> Element<'_, Message> {
        let body = match &self.screen {
            Screen::Busy(status) => login::busy(status),
            Screen::Login { error } => self.login_view(error.as_deref()),
            Screen::Code {
                prompt,
                mobile_approval,
                error,
            } => self.code_view(prompt, *mobile_approval, error.as_deref()),
            Screen::Waiting(status) => login::waiting(status),
            Screen::Qr(data) => login::qr(data.as_ref()),
            Screen::Library => self.signed_in_view(),
        };

        match &self.banner {
            Some(banner) => column![
                container(
                    row![ui::icon(icons::ALERT, 14), text(banner).size(theme::META)]
                        .spacing(10)
                        .align_y(iced::Center)
                )
                .padding([8, 16])
                .width(Fill)
                .style(theme::banner),
                body,
            ]
            .into(),
            None => body,
        }
    }

    /// The rail, the current page, the friends panel and the status bar.
    fn signed_in_view(&self) -> Element<'_, Message> {
        let page = match self.page {
            Page::Library => self.library_view(),
            Page::Game(appid) => self.game_view(appid),
            Page::Downloads => self.downloads_view(),
            Page::Settings => self.settings_view(),
        };
        let page = container(page).width(Fill).height(Fill).style(theme::page);

        let (name, avatar) = match &self.friends.me {
            Some((name, avatar)) if !name.is_empty() => (name.as_str(), avatar.as_deref()),
            _ => (self.signed_in_as.as_deref().unwrap_or_default(), None),
        };
        let account = Account {
            name,
            avatar,
            status: self.friends.status,
        };
        let busy = self.installs.values().filter(|s| downloads::in_progress(s)).count();

        // The page and the friends panel are rounded panels on the window
        // colour, with a gutter between them and around them; the rail sits
        // flush on the window.
        let library = self.library.as_deref().map_or(&[][..], Vec::as_slice);
        let panel = |floating| {
            friends::panel(
                &self.friends,
                &self.add_friend,
                &self.chat_input,
                self.requests_open,
                library,
                floating,
            )
        };
        let mut panels = row![page].spacing(theme::GUTTER).height(Fill);
        let panels: Element<'_, Message> = match (self.show_friends, self.narrow()) {
            (false, _) => panels.into(),
            (true, false) => panels.push(panel(false)).into(),
            // Docked, only the strip of faces; the list or a chat opens over
            // the page, so opening one doesn't squeeze the page further.
            (true, true) => {
                panels = panels.push(friends::strip(&self.friends));
                if self.friends_list_open || friends::chat_shown(&self.friends) {
                    // Opaque, or a click on its empty space would reach the
                    // page under it.
                    iced::widget::stack![
                        panels,
                        container(iced::widget::opaque(panel(true)))
                            .align_right(Fill)
                            .height(Fill),
                    ]
                    .into()
                } else {
                    panels.into()
                }
            }
        };
        let middle = row![
            shell::rail(
                if matches!(self.page, Page::Game(_)) {
                    Page::Library
                } else {
                    self.page
                },
                account,
                busy
            ),
            container(panels).padding(iced::Padding {
                top: theme::GUTTER,
                right: theme::GUTTER,
                bottom: 0.0,
                left: 0.0,
            })
        ]
        .height(Fill);
        let unread: u32 = self.friends.friends.iter().map(|f| f.unread).sum();
        let window = column![
            middle,
            shell::status_bar(self.download_summary(), unread, self.show_friends)
        ];
        // A sync waiting on the player comes first: a launch may hang on it.
        if let Some((appid, state)) = self.cloud_question() {
            return ui::modal(
                window,
                self.cloud_view(appid, state),
                Message::CloudAnswer(appid, CloudAnswer::Dismiss),
            );
        }
        if let Some((appid, index)) = self.screenshot {
            return ui::modal(
                window,
                self.screenshot_viewer(appid, index),
                Message::ShowScreenshot(None),
            );
        }
        match &self.properties {
            Some(state) => ui::modal(window, self.properties_view(state), Message::CloseProperties),
            // In a stack like the dialogs', so opening one keeps the page's
            // widget state, such as how far it is scrolled: iced matches
            // state by the tree's shape, and a new shape starts it afresh.
            None => iced::widget::stack![window].into(),
        }
    }

    /// Whether the window is too narrow to dock the friends panel beside
    /// the page, so it shrinks to a strip of faces.
    fn narrow(&self) -> bool {
        self.window_size.width < DOCK_FRIENDS_FROM
    }

    /// How wide the page between the rail and the friends panel is.
    pub(crate) fn page_width(&self) -> f32 {
        let friends = if self.show_friends {
            friends::width(&self.friends, self.narrow()) + theme::GUTTER
        } else {
            0.0
        };
        self.window_size.width - shell::RAIL_WIDTH - friends - theme::GUTTER
    }

    /// Asks for the pictures the open page draws: [`App::want_art`] for the
    /// library, [`App::want_these`] for the others.
    fn want_page_art(&mut self) {
        match self.page {
            Page::Library => self.want_art(),
            Page::Game(appid) => {
                let mut ids: Vec<_> = [ArtKind::Hero, ArtKind::Logo, ArtKind::Cover]
                    .map(|kind| (appid, kind))
                    .into();
                ids.extend(self.store_art(appid));
                self.want_these(ids);
            }
            Page::Downloads => self.want_these(self.downloads_art()),
            Page::Settings => self.art.want([]),
        }
    }

    /// Decodes `ids`, the pictures the open page draws, and asks for those
    /// not on disk and not asked for yet.
    fn want_these(&mut self, ids: impl IntoIterator<Item = (u32, ArtKind)>) {
        let ids: Vec<_> = ids.into_iter().collect();
        self.art.want(ids.iter().copied());
        let (shots, wanted): (Vec<_>, Vec<_>) = ids
            .into_iter()
            .filter(|id| !self.art.on_disk(id) && self.art_requested.insert(*id))
            .partition(|(_, kind)| matches!(kind, ArtKind::Screenshot { .. }));
        if !wanted.is_empty() {
            self.send(Command::WantArt(wanted));
        }
        // The client knows where app info art is; screenshots come from the store page.
        let shots: Vec<_> = shots
            .into_iter()
            .filter_map(|(appid, kind)| {
                Some(ArtRequest {
                    appid,
                    kind,
                    source: self.shot_source(appid, kind)?,
                })
            })
            .collect();
        if !shots.is_empty() {
            self.send(Command::WantPictures(shots));
        }
    }

    /// The download to show in the status bar, and how many wait behind it.
    fn download_summary(&self) -> DownloadSummary<'_> {
        let name = |appid: u32| {
            self.library
                .as_deref()
                .and_then(|apps| apps.iter().find(|a| a.appid == appid))
                .map_or("a game", |a| a.name.as_str())
        };
        let active = self
            .installs
            .iter()
            .find(|(_, s)| matches!(s, InstallState::Downloading { .. } | InstallState::Verifying { .. }))
            .or_else(|| self.installs.iter().find(|(_, s)| matches!(s, InstallState::Preparing)))
            .map(|(&appid, state)| (name(appid), state));
        let queued = self
            .installs
            .values()
            .filter(|s| matches!(s, InstallState::Queued))
            .count();
        DownloadSummary { active, queued }
    }
}

/// Whether the window gained or lost focus, for chat notifications, and
/// its size when it changes.
fn window_event(event: iced::Event, _status: iced::event::Status, _window: iced::window::Id) -> Option<Message> {
    match event {
        iced::Event::Window(iced::window::Event::Focused) => Some(Message::WindowFocused(true)),
        iced::Event::Window(iced::window::Event::Unfocused) => Some(Message::WindowFocused(false)),
        iced::Event::Window(iced::window::Event::Resized(size)) => Some(Message::WindowResized(size)),
        iced::Event::Window(iced::window::Event::Opened { size, .. }) => Some(Message::WindowResized(size)),
        _ => None,
    }
}

/// Esc, which closes the Properties dialog.
fn escape_pressed(event: iced::Event, _status: iced::event::Status, _window: iced::window::Id) -> Option<Message> {
    match event {
        // Captured or not: the launch options field, focused when the dialog
        // opens, captures Esc to drop focus, and waiting for an ignored one
        // would take a second press. Nothing else in the dialog uses Esc.
        iced::Event::Keyboard(iced::keyboard::Event::KeyPressed {
            key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape),
            ..
        }) => Some(Message::CloseProperties),
        _ => None,
    }
}

/// Esc, which closes the screenshot viewer, and the arrow keys, which step
/// through the screenshots.
fn viewer_key(event: iced::Event, status: iced::event::Status, _window: iced::window::Id) -> Option<Message> {
    use iced::keyboard::key::Named;
    // An Esc that closed a right-click menu on the screenshot stops there.
    if status == iced::event::Status::Captured {
        return None;
    }
    let iced::Event::Keyboard(iced::keyboard::Event::KeyPressed {
        key: iced::keyboard::Key::Named(key),
        ..
    }) = event
    else {
        return None;
    };
    match key {
        Named::Escape => Some(Message::ShowScreenshot(None)),
        Named::ArrowLeft => Some(Message::StepScreenshot(false)),
        Named::ArrowRight => Some(Message::StepScreenshot(true)),
        _ => None,
    }
}

/// Runs the `steam-core` client and forwards its updates as messages.
fn client_worker() -> impl iced::futures::Stream<Item = Message> {
    iced::stream::channel(64, async |mut output| {
        let (commands, mut updates) = steam_core::spawn();
        let _ = output.send(Message::ClientReady(commands)).await;
        while let Some(update) = updates.recv().await {
            if output.send(Message::Client(update)).await.is_err() {
                break;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store_page_with(screenshots: usize) -> Update {
        let shot = |i| steam_core::store::Screenshot {
            thumbnail: format!("ss_{i}.600x338.jpg"),
            full: format!("ss_{i}.1920x1080.jpg"),
        };
        Update::StorePage {
            appid: 7,
            result: Ok(Arc::new(steam_core::store::StorePage {
                news: Some(Vec::new()),
                screenshots: Some((0..screenshots).map(shot).collect()),
            })),
        }
    }

    #[test]
    fn the_viewer_steps_within_the_screenshots() {
        let mut app = App::new();
        let _ = app.on_client(store_page_with(2));
        let _ = app.handle(Message::ShowScreenshot(Some((7, 0))));
        let _ = app.handle(Message::StepScreenshot(false));
        assert_eq!(app.screenshot, Some((7, 0)));
        let _ = app.handle(Message::StepScreenshot(true));
        let _ = app.handle(Message::StepScreenshot(true));
        assert_eq!(app.screenshot, Some((7, 1)));
        let _ = app.handle(Message::Navigate(Page::Library));
        assert_eq!(app.screenshot, None);
    }

    #[test]
    fn a_game_page_wants_its_thumbnails_and_the_open_screenshot() {
        let mut app = App::new();
        let _ = app.on_client(store_page_with(3));
        let thumbnails = app.store_art(7);
        let expected: Vec<_> = (0..3)
            .map(|i| (7, ArtKind::screenshot(i, false, &format!("ss_{i}.600x338.jpg"))))
            .collect();
        assert_eq!(thumbnails, expected);
        app.screenshot = Some((7, 2));
        let full = ArtKind::screenshot(2, true, "ss_2.1920x1080.jpg");
        assert_eq!(app.store_art(7).last(), Some(&(7, full)));
        assert_eq!(app.shot_source(7, full).as_deref(), Some("ss_2.1920x1080.jpg"));
        assert_eq!(
            app.shot_source(7, ArtKind::screenshot(3, false, "ss_3.600x338.jpg")),
            None
        );
        assert!(app.store_art(8).is_empty());
    }

    #[test]
    fn a_replaced_screenshot_is_a_new_picture() {
        let mut app = App::new();
        let _ = app.on_client(store_page_with(1));
        let before = app.store_art(7);
        let replaced = steam_core::store::Screenshot {
            thumbnail: "ss_new.600x338.jpg".into(),
            full: "ss_new.1920x1080.jpg".into(),
        };
        let _ = app.on_client(Update::StorePage {
            appid: 7,
            result: Ok(Arc::new(steam_core::store::StorePage {
                news: None,
                screenshots: Some(vec![replaced]),
            })),
        });
        let after = app.store_art(7);
        assert_ne!(before, after);
        // The old picture's key no longer names a source on the page.
        assert_eq!(app.shot_source(7, before[0].1), None);
        assert_eq!(app.shot_source(7, after[0].1).as_deref(), Some("ss_new.600x338.jpg"));
    }

    #[test]
    fn older_achievement_reply_cannot_replace_a_refresh() {
        let mut app = App::new();
        app.request_achievements(42);
        let first = app.achievement_requests[&42];
        app.request_achievements(42);
        let second = app.achievement_requests[&42];

        let _ = app.on_client(Update::Achievements {
            appid: 42,
            request_id: second,
            result: Err("current reply".into()),
        });
        let _ = app.on_client(Update::Achievements {
            appid: 42,
            request_id: first,
            result: Ok(Vec::new()),
        });
        assert_eq!(app.achievements[&42].as_ref().unwrap_err(), "current reply");
    }
}
