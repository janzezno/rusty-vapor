//! A game's Properties dialog: launch options, how Play starts it, the
//! compatibility tool, and its installed files.

use iced::widget::{button, column, container, pick_list, row, space, text, text_input};
use iced::{Center, Element, Fill, Task};
use steam_core::Command;
use steam_core::depots::Platform;
use steam_core::installer::{InstallState, VerifyResult};
use steam_core::launch;
use steam_core::launch_line::{self, LaunchLine};

use crate::game::{install_folder, installed_size};
use crate::library::{Choice, human_size, note, small};
use crate::ui::{caps, icon_button, icon_label};
use crate::{App, Message, icons, theme};

const LABEL_WIDTH: f32 = 170.0;
const FIELD_WIDTH: f32 = 280.0;

/// What the open dialog holds while it is up.
pub(crate) struct PropertiesState {
    /// The game the dialog is for.
    pub(crate) appid: u32,
    /// Where the game is installed, read with its size so the view does no
    /// disk work; `None` until it is installed.
    folder: Option<String>,
    /// The launch options as typed.
    line: String,
    /// Why `line` can't be saved yet.
    error: Option<String>,
}

fn field_id() -> iced::widget::Id {
    iced::widget::Id::new("properties-launch-line")
}

impl App {
    /// Opens the dialog for `appid`, with the cursor in the launch options.
    pub(crate) fn open_properties(&mut self, appid: u32) -> Task<Message> {
        self.confirm_uninstall = None;
        self.browse_error = None;
        let line = self
            .launch_info
            .launch_lines
            .get(&appid)
            .map(|l| l.as_str().to_owned())
            .unwrap_or_default();
        self.properties = Some(PropertiesState {
            appid,
            folder: None,
            line,
            error: None,
        });
        self.remember_size(appid);
        iced::widget::operation::focus(field_id())
    }

    /// Takes what was typed in the launch options field.
    pub(crate) fn edit_properties_line(&mut self, line: String) {
        if let Some(state) = &mut self.properties {
            state.line = line;
            state.error = None;
        }
    }

    /// Keeps the typed launch options if they read and changed. `false` when
    /// they can't be read; the dialog then says why and stays open.
    pub(crate) fn save_properties_line(&mut self) -> bool {
        let Some(state) = &mut self.properties else {
            return true;
        };
        let line = LaunchLine::new(state.line.trim());
        if let Err(error) = launch_line::parse(&line) {
            state.error = Some(explain(error));
            return false;
        }
        let saved = self.launch_info.launch_lines.get(&state.appid);
        if saved.map_or(!line.is_blank(), |saved| *saved != line) {
            let appid = state.appid;
            self.send(Command::SetLaunchLine { appid, line });
        }
        true
    }

    /// Closes the dialog. Launch options that read are kept; ones that
    /// don't are dropped, so there is always a way out.
    pub(crate) fn close_properties(&mut self) {
        self.save_properties_line();
        self.properties = None;
    }

    /// Keeps the launch options and closes the dialog, or says why they
    /// can't be kept and stays open.
    pub(crate) fn submit_properties(&mut self) {
        if self.save_properties_line() {
            self.properties = None;
        }
    }

    /// Reads how much room `appid` takes, or forgets it if it isn't
    /// installed; one small file. Also reads its folder when the dialog is
    /// open on it, so an install that finishes under the dialog shows there.
    pub(crate) fn remember_size(&mut self, appid: u32) {
        match installed_size(appid) {
            Some(size) => self.sizes.insert(appid, size),
            None => self.sizes.remove(&appid),
        };
        if let Some(state) = self.properties.as_mut().filter(|s| s.appid == appid) {
            state.folder = install_folder(appid).ok().map(|f| f.display().to_string());
        }
    }

    /// The dialog, to lay over the page.
    pub(crate) fn properties_view<'a>(&'a self, state: &'a PropertiesState) -> Element<'a, Message> {
        let id = state.appid;
        let Some(app) = self
            .library
            .as_deref()
            .and_then(|apps| apps.iter().find(|a| a.appid == id))
        else {
            return space().into();
        };
        let install = self.installs.get(&id);
        let installed = matches!(install, Some(InstallState::Installed { .. }));
        // Its files may be open or changing while it runs.
        let running = matches!(
            self.games.get(&id),
            Some(steam_core::games::GameState::Running | steam_core::games::GameState::Stopping)
        );

        let mut body = column![
            row![
                text(&app.name).size(theme::SECTION).font(theme::BOLD).width(Fill),
                icon_button(icons::X, "Close", Some(Message::CloseProperties)),
            ]
            .align_y(Center),
        ]
        .spacing(16);

        body = body.push(
            column![
                caps("Launch options"),
                text_input("e.g. MANGOHUD=1 gamemoderun %command% -windowed", &state.line)
                    .id(field_id())
                    .on_input(Message::PropertiesLine)
                    .on_submit(Message::SaveProperties)
                    .size(theme::BODY_SIZE)
                    .padding([8, 12])
                    .style(theme::input),
                match &state.error {
                    Some(error) => text(error)
                        .size(12)
                        .style(theme::colored(theme::DANGER))
                        .wrapping(text::Wrapping::WordOrGlyph),
                    None => note(
                        "Variables and a wrapper go before %command%, arguments after it. \
                         Without %command%, everything is added to the game's arguments.",
                    ),
                },
            ]
            .spacing(6),
        );

        if let Some(InstallState::Installed { windows_build, .. }) = install {
            let platform = if *windows_build {
                Platform::Windows
            } else {
                Platform::current()
            };
            let options = launch::for_platform(&app.launch, platform);
            if options.len() > 1 {
                let choices: Vec<Choice> = options.iter().map(|o| Choice((*o).clone())).collect();
                let selected = crate::library::play_option(app, platform, &self.launch_info).map(|o| Choice(o.clone()));
                let first = options[0].clone();
                body = body.push(setting(
                    "Start with",
                    pick_list(choices, selected, move |c: Choice| {
                        // The first is what Play does anyway; keep nothing for it.
                        Message::SetStartOption(id, (c.0 != first).then_some(c.0))
                    })
                    .text_size(theme::META)
                    .padding([6, 10])
                    .width(FIELD_WIDTH)
                    .style(theme::select),
                ));
            }
            let tools = &self.launch_info.compat_tools;
            if *windows_build && platform != Platform::current() && !tools.is_empty() {
                let selected = self.launch_info.compat_choices.get(&id).or(tools.first()).cloned();
                body = body.push(setting(
                    "Compatibility tool",
                    pick_list(tools.clone(), selected, move |tool| Message::SetCompatTool(id, tool))
                        .text_size(theme::META)
                        .padding([6, 10])
                        .width(FIELD_WIDTH)
                        .style(theme::select),
                ));
            }
        }

        if installed || matches!(install, Some(InstallState::Paused(_) | InstallState::Failed(_))) {
            body = body.push(self.files_section(state, installed, running));
        }

        container(body).padding(24).width(560).style(theme::card).into()
    }

    /// Size, folder, and the buttons that act on the files.
    fn files_section<'a>(&'a self, state: &'a PropertiesState, installed: bool, running: bool) -> Element<'a, Message> {
        let id = state.appid;
        let mut items = column![caps("Installed files")].spacing(10);
        if installed {
            let size = self.sizes.get(&id).map_or_else(|| "—".to_owned(), |&b| human_size(b));
            let folder = state.folder.as_deref().unwrap_or("—");
            items = items.push(setting("Size", text(size).size(theme::META)));
            items = items.push(setting(
                "Folder",
                text(folder)
                    .size(theme::META)
                    .wrapping(text::Wrapping::WordOrGlyph)
                    .width(FIELD_WIDTH),
            ));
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
        items = items.push(buttons.align_y(Center).wrap().vertical_spacing(8));
        if let Some(note) = self.verify_note(id) {
            items = items.push(note);
        }
        if let Some((_, error)) = self.browse_error.as_ref().filter(|(appid, _)| *appid == id) {
            items = items.push(
                text(error)
                    .size(12)
                    .style(theme::colored(theme::DANGER))
                    .wrapping(text::Wrapping::WordOrGlyph),
            );
        }
        items.into()
    }

    /// How the last file check of `id` ended, if it did.
    pub(crate) fn verify_note(&self, id: u32) -> Option<Element<'_, Message>> {
        Some(match self.verified.get(&id)? {
            VerifyResult::Done { repaired: 0 } => note("Checked: all files are intact.").into(),
            VerifyResult::Done { repaired: 1 } => note("Checked: 1 damaged or missing file was repaired.").into(),
            VerifyResult::Done { repaired } => {
                note(format!("Checked: {repaired} damaged or missing files were repaired.")).into()
            }
            VerifyResult::Failed(error) => text(format!(
                "The file check stopped: {error}. Verify files again to carry on."
            ))
            .size(12)
            .style(theme::colored(theme::DANGER))
            .wrapping(text::Wrapping::WordOrGlyph)
            .into(),
            VerifyResult::Paused => note("The file check is paused. Verify files again to carry on.").into(),
        })
    }

    /// One line for the game page saying what the dialog has set.
    pub(crate) fn properties_summary(&self, id: u32) -> String {
        let mut parts = Vec::new();
        if self.launch_info.launch_lines.get(&id).is_some_and(|l| !l.is_blank()) {
            parts.push("Launch options set".to_owned());
        }
        if let Some(tool) = self.launch_info.compat_choices.get(&id) {
            parts.push(tool.clone());
        }
        if parts.is_empty() {
            "Starts with its default settings".into()
        } else {
            parts.join(" · ")
        }
    }
}

/// A label and its control on one line, wrapping on a narrow dialog.
fn setting<'a>(label: &'a str, control: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    row![text(label).size(theme::META).width(LABEL_WIDTH), control.into()]
        .align_y(Center)
        .wrap()
        .vertical_spacing(6)
        .into()
}

/// What to tell the player about a line that can't be read.
fn explain(error: launch_line::ParseError) -> String {
    use launch_line::ParseError::*;
    match error {
        UnclosedQuote { .. } => "A quote is opened and never closed.".into(),
        TrailingBackslash => "The line ends with a backslash.".into(),
        RepeatedCommand => "%command% can only appear once.".into(),
        Unsupported { .. } => "Only $NAME and ${NAME} are expanded; $(…), backticks and other ${…} aren't.".into(),
    }
}
