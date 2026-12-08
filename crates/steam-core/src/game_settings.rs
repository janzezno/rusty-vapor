//! What the player chose for each game, kept in `<data dir>/rusty-vapor/games.vdf`.
//!
//! The file is shared by every account on this machine and lives outside the
//! library cache, which is deleted on sign-out. Per game it holds the Proton
//! build, the launch options line and the way to start that Play uses.
//!
//! ```text
//! "GameSettings" { "440" { "tool" "Proton 10.0" "launch" "<line>" "start" { "executable" … } } }
//! ```
//!
//! Older builds kept only the Proton builds, in `compat.vdf`; [`GameSettings::load`]
//! reads that when there is no `games.vdf` yet, and leaves it alone.

use std::collections::BTreeMap;
use std::io;
use std::path::Path;

use crate::compat::{CompatTool, default_tool};
use crate::launch::LaunchOption;
use crate::launch_line::LaunchLine;
use crate::vdf::{self, Vdf};

const FILE_NAME: &str = "games.vdf";
const OLD_FILE_NAME: &str = "compat.vdf";

/// Which of a game's launch options Play starts, by what it runs. Matched by
/// value, not by position, so it survives Steam reordering the list; one that
/// no longer exists is ignored.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StartOption {
    /// As in [`LaunchOption::executable`]; never empty for a saved choice.
    pub executable: String,
    /// As in [`LaunchOption::arguments`]; may be empty.
    pub arguments: String,
    /// As in [`LaunchOption::workingdir`]; empty for the install folder.
    pub workingdir: String,
}

impl StartOption {
    /// Whether `option` is the one chosen.
    pub fn matches(&self, option: &LaunchOption) -> bool {
        self.executable == option.executable
            && self.arguments == option.arguments
            && self.workingdir == option.workingdir
    }

    /// The chosen one among `options`, if it is still listed.
    pub fn find<'a>(&self, options: &'a [LaunchOption]) -> Option<&'a LaunchOption> {
        options.iter().find(|o| self.matches(o))
    }
}

impl From<&LaunchOption> for StartOption {
    fn from(option: &LaunchOption) -> Self {
        StartOption {
            executable: option.executable.clone(),
            arguments: option.arguments.clone(),
            workingdir: option.workingdir.clone(),
        }
    }
}

/// Moves a `games.vdf` that can't be read to `games.vdf.bad`, so the next save
/// doesn't replace what the player typed with an empty file.
fn keep_unreadable(path: &Path) {
    let mut bad = path.as_os_str().to_owned();
    bad.push(".bad");
    match std::fs::rename(path, &bad) {
        Ok(()) => tracing::warn!(path = %path.display(), "unreadable game settings, kept as games.vdf.bad"),
        Err(err) => {
            tracing::warn!(path = %path.display(), %err, "unreadable game settings, and they could not be kept")
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Entry {
    tool: Option<String>,
    launch: Option<LaunchLine>,
    start: Option<StartOption>,
}

impl Entry {
    fn is_empty(&self) -> bool {
        self.tool.is_none() && self.launch.is_none() && self.start.is_none()
    }
}

/// The player's per-game choices.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GameSettings {
    by_app: BTreeMap<u32, Entry>,
}

impl GameSettings {
    /// The saved settings; none if there are none or they are unreadable.
    /// Reads `compat.vdf` into new settings if there is no `games.vdf`.
    /// Blocks.
    pub fn load() -> Self {
        crate::dirs::app_data_dir()
            .map(|dir| Self::load_from(&dir))
            .unwrap_or_default()
    }

    /// Writes the settings. Blocks.
    ///
    /// # Errors
    ///
    /// If there is no data folder, or it can't be written.
    pub fn save(&self) -> io::Result<()> {
        let dir = crate::dirs::app_data_dir().ok_or_else(|| io::Error::other("no data directory"))?;
        self.save_to(&dir.join(FILE_NAME))
    }

    fn load_from(dir: &Path) -> Self {
        let path = dir.join(FILE_NAME);
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                return Self::parse(&text).unwrap_or_else(|| {
                    keep_unreadable(&path);
                    Self::default()
                });
            }
            Err(err) if err.kind() != io::ErrorKind::NotFound => {
                tracing::warn!(path = %path.display(), %err, "could not read the game settings");
                keep_unreadable(&path);
                return Self::default();
            }
            Err(_) => {}
        }
        let old = dir.join(OLD_FILE_NAME);
        let Ok(text) = std::fs::read_to_string(&old) else {
            return Self::default();
        };
        let Ok((_, root)) = vdf::parse_text(&text) else {
            tracing::warn!(path = %old.display(), "unreadable compat tool choices");
            return Self::default();
        };
        let by_app = root
            .entries()
            .iter()
            .filter_map(|(id, name)| {
                let entry = Entry {
                    tool: Some(name.as_str()?.to_owned()),
                    ..Entry::default()
                };
                Some((id.parse().ok()?, entry))
            })
            .collect();
        let migrated = GameSettings { by_app };
        // The old file stays as it was, a snapshot: choices made from now on
        // are saved only in games.vdf, so an older build won't see them.
        if let Err(err) = migrated.save_to(&path) {
            tracing::warn!(%err, "could not save the game settings moved from compat.vdf");
        }
        migrated
    }

    /// `None` if `text` isn't KeyValues.
    fn parse(text: &str) -> Option<Self> {
        let (_, root) = vdf::parse_text(text).ok()?;
        let text_of = |node: &Vdf, key: &str| node.get(key).and_then(Vdf::as_str).map(str::to_owned);
        let by_app = root
            .entries()
            .iter()
            .filter_map(|(id, node)| {
                let launch = text_of(node, "launch").map(LaunchLine::new);
                let entry = Entry {
                    tool: text_of(node, "tool"),
                    launch: launch.filter(|l| !l.is_blank()),
                    // Without an executable it could match any option with empty fields.
                    start: node.get("start").and_then(|s| {
                        Some(StartOption {
                            executable: text_of(s, "executable").filter(|e| !e.is_empty())?,
                            arguments: text_of(s, "arguments").unwrap_or_default(),
                            workingdir: text_of(s, "workingdir").unwrap_or_default(),
                        })
                    }),
                };
                (!entry.is_empty()).then_some((id.parse().ok()?, entry))
            })
            .collect();
        Some(GameSettings { by_app })
    }

    fn save_to(&self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let s = |text: &str| Vdf::Str(text.to_owned());
        let root = Vdf::Map(
            self.by_app
                .iter()
                .map(|(id, entry)| {
                    let mut node = Vec::new();
                    if let Some(tool) = &entry.tool {
                        node.push(("tool".to_owned(), s(tool)));
                    }
                    if let Some(line) = &entry.launch {
                        node.push(("launch".to_owned(), s(line.as_str())));
                    }
                    if let Some(start) = &entry.start {
                        node.push((
                            "start".to_owned(),
                            Vdf::Map(vec![
                                ("executable".to_owned(), s(&start.executable)),
                                ("arguments".to_owned(), s(&start.arguments)),
                                ("workingdir".to_owned(), s(&start.workingdir)),
                            ]),
                        ));
                    }
                    (id.to_string(), Vdf::Map(node))
                })
                .collect(),
        );
        // The file can hold secrets in launch options; nobody else needs to
        // read it, so the temporary file is private from the moment it exists.
        let tmp = path.with_extension("tmp");
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // A leftover file from a crash keeps its old mode otherwise.
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        io::Write::write_all(&mut file, vdf::to_text("GameSettings", &root).as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)
    }

    fn entry_mut(&mut self, appid: u32) -> &mut Entry {
        self.by_app.entry(appid).or_default()
    }

    fn tidy(&mut self, appid: u32) {
        if self.by_app.get(&appid).is_some_and(Entry::is_empty) {
            self.by_app.remove(&appid);
        }
    }

    /// Every game with a picked tool, and the tool's name.
    pub fn tools(&self) -> impl Iterator<Item = (u32, &str)> {
        self.by_app
            .iter()
            .filter_map(|(&appid, e)| Some((appid, e.tool.as_deref()?)))
    }

    /// Every game with launch options.
    pub fn launch_lines(&self) -> impl Iterator<Item = (u32, &LaunchLine)> {
        self.by_app
            .iter()
            .filter_map(|(&appid, e)| Some((appid, e.launch.as_ref()?)))
    }

    /// Every game with a chosen way to start.
    pub fn start_options(&self) -> impl Iterator<Item = (u32, &StartOption)> {
        self.by_app
            .iter()
            .filter_map(|(&appid, e)| Some((appid, e.start.as_ref()?)))
    }

    /// The tool picked for `appid`, by name.
    pub fn tool(&self, appid: u32) -> Option<&str> {
        self.by_app.get(&appid)?.tool.as_deref()
    }

    /// The launch options of `appid`, if it has any.
    pub fn launch_line(&self, appid: u32) -> Option<&LaunchLine> {
        self.by_app.get(&appid)?.launch.as_ref()
    }

    /// The way to start `appid` that the player chose.
    pub fn start_option(&self, appid: u32) -> Option<&StartOption> {
        self.by_app.get(&appid)?.start.as_ref()
    }

    /// Picks `tool` for `appid`; `None` goes back to the default.
    pub fn set_tool(&mut self, appid: u32, tool: Option<String>) {
        self.entry_mut(appid).tool = tool;
        self.tidy(appid);
    }

    /// Sets the launch options of `appid`; a blank line removes them.
    pub fn set_launch_line(&mut self, appid: u32, line: LaunchLine) {
        self.entry_mut(appid).launch = (!line.is_blank()).then_some(line);
        self.tidy(appid);
    }

    /// Sets the way to start `appid`; `None` goes back to the first.
    pub fn set_start_option(&mut self, appid: u32, option: Option<StartOption>) {
        self.entry_mut(appid).start = option;
        self.tidy(appid);
    }

    /// The tool `appid` runs with: the one picked if it is still there,
    /// else the default.
    pub fn tool_for<'a>(&self, tools: &'a [CompatTool], appid: u32) -> Option<&'a CompatTool> {
        self.tool(appid)
            .and_then(|name| tools.iter().find(|t| t.name == name))
            .or_else(|| default_tool(tools))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn option(executable: &str, arguments: &str) -> LaunchOption {
        LaunchOption {
            executable: executable.into(),
            arguments: arguments.into(),
            workingdir: String::new(),
            description: String::new(),
            kind: String::new(),
            oslist: String::new(),
            arch: 0,
        }
    }

    #[test]
    fn round_trip() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(GameSettings::load_from(tmp.path()), GameSettings::default());

        let mut settings = GameSettings::default();
        settings.set_tool(10, Some("Proton 8.0".into()));
        settings.set_launch_line(10, LaunchLine::new(r#"VAR="a b" wrap %command% -x"#));
        settings.set_start_option(10, Some((&option("run.sh", "--vr")).into()));
        settings.set_launch_line(20, LaunchLine::new("-windowed"));
        settings.save_to(&tmp.path().join("games.vdf")).unwrap();

        let loaded = GameSettings::load_from(tmp.path());
        assert_eq!(loaded, settings);
        assert_eq!(loaded.tool(10), Some("Proton 8.0"));
        assert_eq!(loaded.launch_line(20).unwrap().as_str(), "-windowed");
        assert_eq!(loaded.tool(20), None);
        let options = [option("run.sh", ""), option("run.sh", "--vr")];
        assert_eq!(loaded.start_option(10).unwrap().find(&options), Some(&options[1]));
        assert_eq!(loaded.start_option(20), None);
    }

    #[test]
    fn clearing_everything_drops_the_game() {
        let mut settings = GameSettings::default();
        settings.set_tool(10, Some("Proton 8.0".into()));
        settings.set_launch_line(10, LaunchLine::new("-x"));
        settings.set_tool(10, None);
        settings.set_launch_line(10, LaunchLine::new("  "));
        assert_eq!(settings, GameSettings::default());
    }

    #[test]
    fn a_damaged_start_node_is_dropped() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("games.vdf"),
            r#""GameSettings" { "10" { "tool" "P" "start" "" } "20" { "start" { "arguments" "-x" } } }"#,
        )
        .unwrap();
        let loaded = GameSettings::load_from(tmp.path());
        assert_eq!(loaded.tool(10), Some("P"));
        assert_eq!(loaded.start_option(10), None);
        assert_eq!(loaded.start_option(20), None);
    }

    #[test]
    fn a_stale_start_option_finds_nothing() {
        let start = StartOption::from(&option("gone.sh", ""));
        assert_eq!(start.find(&[option("run.sh", "")]), None);
    }

    #[test]
    fn moves_old_proton_choices_and_leaves_the_old_file() {
        let tmp = tempfile::tempdir().unwrap();
        let old = r#""CompatToolMapping" { "10" "Proton 8.0" "20" "GE-Proton9" }"#;
        std::fs::write(tmp.path().join("compat.vdf"), old).unwrap();

        let loaded = GameSettings::load_from(tmp.path());
        assert_eq!(loaded.tool(10), Some("Proton 8.0"));
        assert_eq!(loaded.tool(20), Some("GE-Proton9"));
        assert_eq!(std::fs::read_to_string(tmp.path().join("compat.vdf")).unwrap(), old);
        assert!(tmp.path().join("games.vdf").is_file());

        // Once games.vdf exists, compat.vdf is no longer read.
        std::fs::write(tmp.path().join("compat.vdf"), r#""CompatToolMapping" { "30" "X" }"#).unwrap();
        let again = GameSettings::load_from(tmp.path());
        assert_eq!(again, loaded);
        assert_eq!(again.tool(30), None);
    }

    #[test]
    fn unreadable_file_means_no_settings() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("games.vdf"), "\"GameSettings\" {").unwrap();
        let mut loaded = GameSettings::load_from(tmp.path());
        assert_eq!(loaded, GameSettings::default());
        // The damaged file is kept, and saving doesn't touch it.
        loaded.set_tool(10, Some("P".into()));
        loaded.save_to(&tmp.path().join("games.vdf")).unwrap();
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("games.vdf.bad")).unwrap(),
            "\"GameSettings\" {"
        );
        assert_eq!(GameSettings::load_from(tmp.path()).tool(10), Some("P"));
    }

    #[cfg(unix)]
    #[test]
    fn the_file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("games.vdf");
        GameSettings::default().save_to(&path).unwrap();
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }
}
