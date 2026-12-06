//! rusty-vapor: the desktop app.
//!
//! All network work happens in the `steam-core` client task. This file only
//! keeps screen state, renders it, and turns button presses into commands.

mod friends;

use std::collections::HashMap;
use std::sync::Arc;

use iced::futures::SinkExt;
use iced::widget::{
    Id, button, center, checkbox, column, container, operation, pick_list, progress_bar, qr_code, row, scrollable,
    space, text, text_input, tooltip,
};
use iced::{Element, Fill, Subscription, Task, Theme};
use steam_core::depots::Platform;
use steam_core::friends::{FriendsView, Status};
use steam_core::games::{GameState, LaunchInfo};
use steam_core::installer::InstallState;
use steam_core::launch::{self, LaunchOption};
use steam_core::{AppKind, Command, CommandSender, OwnedApp, Update};

/// Fixed height of a library row, so only visible rows need to be built.
const ROW_HEIGHT: f32 = 34.0;
/// Extra rows built above and below the viewport.
const OVERSCAN: usize = 4;

fn main() -> iced::Result {
    tracing_subscriber::fmt()
        .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "warn,steam_core=info,steam_net=info".into()))
        .init();

    iced::application(App::new, App::update, App::view)
        .title("rusty-vapor")
        .subscription(App::subscription)
        .theme(Theme::Dark)
        .window_size((960.0, 680.0))
        .run()
}

#[derive(Debug, Clone)]
enum Message {
    ClientReady(CommandSender),
    Client(Update),
    AccountChanged(String),
    PasswordChanged(String),
    CodeChanged(String),
    SubmitLogin,
    UseQr,
    SubmitCode,
    CancelLogin,
    Logout,
    FilterChanged(String),
    ShowAllChanged(bool),
    Scrolled(scrollable::Viewport),
    Install(u32),
    Pause(u32),
    /// Ask before uninstalling (`Some`), or drop the question (`None`).
    AskUninstall(Option<u32>),
    Uninstall(u32),
    Launch(u32, LaunchOption),
    Stop(u32),
    SetCompatTool(u32, String),
    ToggleFriends,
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
    password: String,
    code: String,

    signed_in_as: Option<String>,
    library: Option<Arc<Vec<OwnedApp>>>,
    filter: String,
    show_all: bool,
    /// Indices into `library` that pass the filter, in display order.
    visible: Vec<usize>,
    scroll_y: f32,
    viewport_height: f32,

    installs: Arc<HashMap<u32, InstallState>>,
    games: Arc<HashMap<u32, GameState>>,
    launch_info: Arc<LaunchInfo>,
    /// The app whose row asks "Uninstall?".
    confirm_uninstall: Option<u32>,

    friends: Arc<FriendsView>,
    show_friends: bool,
    /// What is typed in the friends panel's "add friend" field.
    add_friend: String,
    /// What is typed in the open chat.
    chat_input: String,
}

impl App {
    fn new() -> Self {
        App {
            client: None,
            screen: Screen::Busy("Starting…".into()),
            banner: None,
            account: String::new(),
            password: String::new(),
            code: String::new(),
            signed_in_as: None,
            library: None,
            filter: String::new(),
            show_all: false,
            visible: Vec::new(),
            scroll_y: 0.0,
            viewport_height: 600.0,
            installs: Arc::default(),
            games: Arc::default(),
            launch_info: Arc::default(),
            confirm_uninstall: None,
            friends: Arc::default(),
            show_friends: true,
            add_friend: String::new(),
            chat_input: String::new(),
        }
    }

    fn library_id() -> Id {
        Id::new("library")
    }

    fn send(&self, command: Command) {
        if let Some(client) = &self.client {
            client.send(command);
        }
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::ClientReady(client) => self.client = Some(client),
            Message::Client(update) => return self.on_client(update),
            Message::AccountChanged(v) => self.account = v,
            Message::PasswordChanged(v) => self.password = v,
            Message::CodeChanged(v) => self.code = v,
            Message::SubmitLogin => {
                if !self.account.trim().is_empty() && !self.password.is_empty() {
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
                if !self.code.trim().is_empty() {
                    let command = Command::SubmitCode(std::mem::take(&mut self.code));
                    self.send(command);
                }
            }
            Message::CancelLogin => self.send(Command::CancelLogin),
            Message::Logout => {
                self.send(Command::Logout);
                self.library = None;
                self.signed_in_as = None;
                self.screen = Screen::Busy("Signing out…".into());
            }
            Message::FilterChanged(filter) => {
                self.filter = filter;
                return self.refilter();
            }
            Message::ShowAllChanged(show_all) => {
                self.show_all = show_all;
                return self.refilter();
            }
            Message::Scrolled(viewport) => {
                self.scroll_y = viewport.absolute_offset().y;
                self.viewport_height = viewport.bounds().height;
            }
            Message::Install(appid) => self.send(Command::Install(appid)),
            Message::Pause(appid) => self.send(Command::Pause(appid)),
            Message::AskUninstall(appid) => self.confirm_uninstall = appid,
            Message::Uninstall(appid) => {
                self.confirm_uninstall = None;
                self.send(Command::Uninstall(appid));
            }
            Message::Launch(appid, option) => self.send(Command::Launch { appid, option }),
            Message::Stop(appid) => self.send(Command::Stop(appid)),
            Message::SetCompatTool(appid, tool) => self.send(Command::SetCompatTool {
                appid,
                tool: Some(tool),
            }),
            Message::ToggleFriends => self.show_friends = !self.show_friends,
            Message::SetStatus(status) => self.send(Command::SetStatus(status)),
            Message::AddFriendInput(input) => self.add_friend = input,
            Message::AddFriend => {
                if !self.add_friend.trim().is_empty() {
                    self.send(Command::AddFriend(self.add_friend.clone()));
                }
            }
            Message::AcceptFriend(id) => self.send(Command::AcceptFriend(id)),
            Message::DeclineFriend(id) => self.send(Command::DeclineFriend(id)),
            Message::OpenChat(friend) => {
                self.chat_input.clear();
                self.send(Command::OpenChat(friend));
                if friend.is_some() {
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
            }
            Update::Installs(installs) => self.installs = installs,
            Update::Games(games) => self.games = games,
            Update::LaunchInfo(info) => self.launch_info = info,
            Update::Friends(friends) => self.friends = friends,
            Update::Disconnected(text) => self.banner = Some(text),
        }
        Task::none()
    }

    /// Recomputes which rows are shown and jumps back to the top.
    fn refilter(&mut self) -> Task<Message> {
        self.update_visible();
        self.scroll_to_top()
    }

    /// Recomputes which rows pass the filter.
    fn update_visible(&mut self) {
        let needle = self.filter.trim().to_lowercase();
        self.visible = match &self.library {
            Some(apps) => apps
                .iter()
                .enumerate()
                .filter(|(_, app)| self.show_all || matches!(app.kind, AppKind::Game | AppKind::Demo))
                .filter(|(_, app)| needle.is_empty() || app.name.to_lowercase().contains(&needle))
                .map(|(i, _)| i)
                .collect(),
            None => Vec::new(),
        };
    }

    fn scroll_to_top(&mut self) -> Task<Message> {
        self.scroll_y = 0.0;
        operation::snap_to(Self::library_id(), scrollable::RelativeOffset::START)
    }

    fn subscription(&self) -> Subscription<Message> {
        Subscription::batch([Subscription::run(client_worker), iced::event::listen_with(focus_event)])
    }

    fn view(&self) -> Element<'_, Message> {
        let body = match &self.screen {
            Screen::Busy(status) => center(text(status).size(18)).into(),
            Screen::Login { error } => self.login_view(error.as_deref()),
            Screen::Code {
                prompt,
                mobile_approval,
                error,
            } => self.code_view(prompt, *mobile_approval, error.as_deref()),
            Screen::Waiting(status) => card(column![
                text(status).size(18),
                button("Cancel").style(button::secondary).on_press(Message::CancelLogin),
            ]),
            Screen::Qr(data) => {
                let code: Element<'_, Message> = match data {
                    Some(data) => qr_code(data).cell_size(6).into(),
                    None => text("Could not draw the QR code.").into(),
                };
                card(column![
                    text("Scan with the Steam mobile app").size(20),
                    code,
                    button("Use password instead")
                        .style(button::secondary)
                        .on_press(Message::CancelLogin),
                ])
            }
            Screen::Library => self.library_view(),
        };

        match &self.banner {
            Some(banner) => column![
                container(text(banner).size(14))
                    .padding(8)
                    .width(Fill)
                    .style(container::danger),
                body,
            ]
            .into(),
            None => body,
        }
    }

    fn login_view<'a>(&'a self, error: Option<&'a str>) -> Element<'a, Message> {
        let can_submit = !self.account.trim().is_empty() && !self.password.is_empty();
        let mut form = column![
            text("Sign in").size(26),
            text_input("Account name", &self.account)
                .on_input(Message::AccountChanged)
                .on_submit(Message::SubmitLogin)
                .padding(10),
            text_input("Password", &self.password)
                .secure(true)
                .on_input(Message::PasswordChanged)
                .on_submit(Message::SubmitLogin)
                .padding(10),
            button(text("Sign in").width(Fill).center())
                .width(Fill)
                .padding(10)
                .on_press_maybe(can_submit.then_some(Message::SubmitLogin)),
            button(text("Sign in with a QR code").width(Fill).center())
                .width(Fill)
                .padding(10)
                .style(button::secondary)
                .on_press(Message::UseQr),
        ];
        if let Some(error) = error {
            form = form.push(text(error).style(text::danger));
        }
        card(form)
    }

    fn code_view<'a>(&'a self, prompt: &'a str, mobile_approval: bool, error: Option<&'a str>) -> Element<'a, Message> {
        let mut form = column![
            text("Steam Guard").size(26),
            text(prompt),
            text_input("Code", &self.code)
                .on_input(Message::CodeChanged)
                .on_submit(Message::SubmitCode)
                .padding(10),
            row![
                button("Cancel").style(button::secondary).on_press(Message::CancelLogin),
                space().width(Fill),
                button("Continue").on_press_maybe((!self.code.trim().is_empty()).then_some(Message::SubmitCode)),
            ],
        ];
        if mobile_approval {
            form = form.push(text("Or approve the sign-in in the Steam mobile app.").size(14));
        }
        if let Some(error) = error {
            form = form.push(text(error).style(text::danger));
        }
        card(form)
    }

    fn library_view(&self) -> Element<'_, Message> {
        let apps = self.library.as_deref().map(Vec::as_slice).unwrap_or_default();
        let unread: u32 = self.friends.friends.iter().map(|f| f.unread).sum();
        let friends_label = if unread > 0 {
            format!("Friends ({unread})")
        } else {
            "Friends".to_owned()
        };
        let header = row![
            text("Library").size(26),
            space().width(Fill),
            text(self.signed_in_as.as_deref().unwrap_or_default()).size(14),
            button(text(friends_label))
                .style(if self.show_friends {
                    button::primary
                } else {
                    button::secondary
                })
                .on_press(Message::ToggleFriends),
            button("Sign out").style(button::secondary).on_press(Message::Logout),
        ]
        .spacing(12)
        .align_y(iced::Center);

        let what = if self.show_all { "items" } else { "games" };
        let tools = row![
            text_input("Search", &self.filter)
                .on_input(Message::FilterChanged)
                .padding(8),
            checkbox(self.show_all)
                .label("Show tools, apps and DLC")
                .on_toggle(Message::ShowAllChanged),
            text(format!("{} {what}", self.visible.len())).size(14),
        ]
        .spacing(16)
        .align_y(iced::Center);

        let list: Element<'_, Message> = if self.visible.is_empty() {
            center(text(if apps.is_empty() {
                "This account owns no games yet."
            } else {
                "Nothing matches."
            }))
            .into()
        } else {
            self.virtual_list(apps)
        };

        let library = column![header, tools, list].spacing(14).padding(20);
        if self.show_friends {
            row![
                library,
                friends::panel(&self.friends, &self.add_friend, &self.chat_input)
            ]
            .into()
        } else {
            library.into()
        }
    }

    /// Builds only the rows in view; spacers stand in for the rest so the
    /// scrollbar still matches the full list.
    fn virtual_list<'a>(&'a self, apps: &'a [OwnedApp]) -> Element<'a, Message> {
        let total = self.visible.len();
        let first = ((self.scroll_y / ROW_HEIGHT) as usize)
            .saturating_sub(OVERSCAN)
            .min(total);
        let shown = (self.viewport_height / ROW_HEIGHT).ceil() as usize + 2 * OVERSCAN;
        let end = (first + shown).min(total);

        let rows = self.visible[first..end].iter().map(|&i| {
            let app = &apps[i];
            app_row(
                app,
                &RowState {
                    install: self.installs.get(&app.appid),
                    game: self.games.get(&app.appid),
                    info: &self.launch_info,
                    confirming: self.confirm_uninstall == Some(app.appid),
                },
            )
        });
        let content = column![space().height(first as f32 * ROW_HEIGHT)]
            .extend(rows)
            .push(space().height((total - end) as f32 * ROW_HEIGHT))
            .width(Fill);

        scrollable(content)
            .id(Self::library_id())
            .on_scroll(Message::Scrolled)
            .height(Fill)
            .into()
    }
}

/// What a library row shows besides the app itself.
struct RowState<'a> {
    install: Option<&'a InstallState>,
    game: Option<&'a GameState>,
    info: &'a LaunchInfo,
    /// The row asks "Uninstall?".
    confirming: bool,
}

fn app_row<'a>(app: &'a OwnedApp, state: &RowState<'a>) -> Element<'a, Message> {
    let kind = match app.kind {
        AppKind::Game => "",
        AppKind::Application => "App",
        AppKind::Tool => "Tool",
        AppKind::Demo => "Demo",
        AppKind::Dlc => "DLC",
        AppKind::Other => "Other",
    };
    container(
        row![
            text(&app.name).size(15).width(Fill),
            text(kind).size(12),
            text(app.appid).size(12).width(80).align_x(iced::Right),
            install_controls(app, state),
        ]
        .spacing(12)
        .align_y(iced::Center),
    )
    .height(ROW_HEIGHT)
    .padding([0, 10])
    .align_y(iced::Center)
    .into()
}

/// The install state and buttons at the end of a library row.
fn install_controls<'a>(app: &'a OwnedApp, state: &RowState<'a>) -> Element<'a, Message> {
    let id = app.appid;
    let confirming = state.confirming;
    let small = |label: &'a str, message: Message| button(text(label).size(13)).padding([3, 10]).on_press(message);
    let quiet = |label: &'a str, message: Message| small(label, message).style(button::secondary);
    let note = |s: String| text(s).size(12);

    let controls: Element<'a, Message> = match state.install {
        _ if confirming => row![
            note("Uninstall?".into()),
            small("Yes", Message::Uninstall(id)).style(button::danger),
            quiet("No", Message::AskUninstall(None)),
        ]
        .spacing(8)
        .align_y(iced::Center)
        .into(),
        // DLC comes with its game.
        None if app.kind == AppKind::Dlc => space().into(),
        None => small("Install", Message::Install(id)).into(),
        Some(InstallState::Queued) => row![note("Queued".into()), quiet("Cancel", Message::Pause(id))]
            .spacing(8)
            .align_y(iced::Center)
            .into(),
        Some(InstallState::Preparing) => row![note("Preparing…".into()), quiet("Pause", Message::Pause(id))]
            .spacing(8)
            .align_y(iced::Center)
            .into(),
        Some(InstallState::Downloading { done, total, rate }) => {
            let percent = *done as f64 * 100.0 / (*total).max(1) as f64;
            row![
                progress_bar(0.0..=100.0, percent as f32).length(110).girth(6),
                note(format!("{percent:.0}% · {}/s", human_size(*rate))).width(110),
                quiet("Pause", Message::Pause(id)),
            ]
            .spacing(8)
            .align_y(iced::Center)
            .into()
        }
        Some(InstallState::Paused(reason)) => row![
            note(reason.clone()),
            small("Resume", Message::Install(id)),
            quiet("Uninstall", Message::AskUninstall(Some(id))),
        ]
        .spacing(8)
        .align_y(iced::Center)
        .into(),
        Some(InstallState::Failed(reason)) => row![
            note(reason.clone()).style(text::danger),
            small("Retry", Message::Install(id)),
            quiet("Uninstall", Message::AskUninstall(Some(id))),
        ]
        .spacing(8)
        .align_y(iced::Center)
        .into(),
        Some(InstallState::Installed {
            update_available,
            windows_build,
        }) => game_controls(app, *update_available, *windows_build, state),
    };
    controls
}

/// Controls for an installed game: play or stop, and what affects starting it.
fn game_controls<'a>(
    app: &'a OwnedApp,
    update_available: bool,
    windows_build: bool,
    state: &RowState<'a>,
) -> Element<'a, Message> {
    let id = app.appid;
    let small = |label: &'a str, message: Message| button(text(label).size(13)).padding([3, 10]).on_press(message);
    let quiet = |label: &'a str, message: Message| small(label, message).style(button::secondary);
    let note = |s: &'a str| text(s).size(12);
    let mut r = row![].spacing(8).align_y(iced::Center);

    match state.game {
        Some(GameState::Running) => return r.push(note("Running")).push(quiet("Stop", Message::Stop(id))).into(),
        Some(GameState::Stopping) => return r.push(note("Stopping…")).into(),
        Some(GameState::Failed { note: short, details }) => {
            r = r.push(hint(text(short).size(12).style(text::danger), details));
        }
        None => {}
    }
    if state.info.steamworks.contains(&id) && !state.info.has_shim {
        r = r.push(hint(
            note("May need Steam"),
            "This game uses the Steamworks API, which needs a Steam client. rusty-vapor's stand-in \
             (libsteamclient.so, built by `cargo build --release`) wasn't found next to the \
             program, so the game may only start while the official client is running.",
        ));
    }

    let platform = if windows_build {
        Platform::Windows
    } else {
        Platform::current()
    };
    if windows_build {
        r = r.push(note("Windows version"));
        let tools = &state.info.compat_tools;
        if platform != Platform::current() && !tools.is_empty() {
            let selected = state.info.compat_choices.get(&id).or(tools.first()).cloned();
            r = r.push(
                pick_list(tools.clone(), selected, move |tool| Message::SetCompatTool(id, tool))
                    .text_size(12)
                    .padding([3, 8])
                    .width(150),
            );
        }
    }
    if update_available {
        r = r.push(small("Update", Message::Install(id)));
    }

    let options = launch::for_platform(&app.launch, platform);
    match options.split_first() {
        Some((first, rest)) => {
            r = r.push(small("Play", Message::Launch(id, (*first).clone())));
            if !rest.is_empty() {
                let others: Vec<Choice> = rest.iter().map(|o| Choice((*o).clone())).collect();
                r = r.push(
                    pick_list(others, None::<Choice>, move |c| Message::Launch(id, c.0))
                        .placeholder("More…")
                        .text_size(12)
                        .padding([3, 8])
                        .width(90),
                );
            }
        }
        None => r = r.push(hint(note("Can't start"), "Steam lists no way to start this build.")),
    }
    r.push(quiet("Uninstall", Message::AskUninstall(Some(id)))).into()
}

/// A launch option in the "More…" list.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Choice(LaunchOption);

impl std::fmt::Display for Choice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.0.description.is_empty() && !self.0.arguments.is_empty() {
            write!(f, "{} {}", self.0.executable, self.0.arguments)
        } else {
            f.write_str(self.0.label())
        }
    }
}

/// `content` with `details` shown on hover.
fn hint<'a>(content: impl Into<Element<'a, Message>>, details: &'a str) -> Element<'a, Message> {
    tooltip(
        content,
        container(text(details).size(13))
            .padding(8)
            .max_width(360)
            .style(container::rounded_box),
        tooltip::Position::Top,
    )
    .into()
}

fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// A centered, fixed-width panel for the sign-in screens.
fn card<'a>(content: iced::widget::Column<'a, Message>) -> Element<'a, Message> {
    center(
        container(content.spacing(14).align_x(iced::Center))
            .width(380)
            .padding(24)
            .style(container::rounded_box),
    )
    .into()
}

/// Whether the window gained or lost focus, for chat notifications.
fn focus_event(event: iced::Event, _status: iced::event::Status, _window: iced::window::Id) -> Option<Message> {
    match event {
        iced::Event::Window(iced::window::Event::Focused) => Some(Message::WindowFocused(true)),
        iced::Event::Window(iced::window::Event::Unfocused) => Some(Message::WindowFocused(false)),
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
