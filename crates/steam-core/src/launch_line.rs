//! A game's launch options as the player typed them, and how they are read.
//!
//! The line follows Steam's `%command%` convention: what comes before the
//! word `%command%` wraps the game's command, what comes after is added to
//! its arguments, and leading `NAME=value` words are environment variables.
//! It is split into words like a POSIX shell would (quotes, backslashes, and
//! `$NAME`, `${NAME}` and a leading `~` expanded) but never run through one.
//!
//! The line can hold secrets such as tokens in variables, so [`LaunchLine`]
//! and [`Custom`] print only their sizes.

use std::ffi::OsString;
use std::fmt;

use thiserror::Error;

/// The word that stands for the game's own command.
const COMMAND_WORD: &str = "%command%";

/// What the player typed as launch options. Its `Debug` shows only the length.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct LaunchLine(String);

impl LaunchLine {
    /// Wraps `text` as typed.
    pub fn new(text: impl Into<String>) -> Self {
        LaunchLine(text.into())
    }

    /// The text as typed, for the text field and for saving.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether there is nothing but white space.
    pub fn is_blank(&self) -> bool {
        self.0.trim().is_empty()
    }
}

impl fmt::Debug for LaunchLine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "LaunchLine(<{} chars>)", self.0.chars().count())
    }
}

/// Why a line can't be read. Never holds the text itself.
#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
pub enum ParseError {
    /// A quote is opened and never closed; `at` is the character position of the opening quote.
    #[error("unclosed quote at character {at}")]
    UnclosedQuote { at: usize },
    /// A `$(...)`, backtick or `${...}` form beyond `${NAME}`; `at` is the
    /// character position of the `$` or backtick.
    #[error("unsupported substitution at character {at}; only $NAME and ${{NAME}} are expanded")]
    Unsupported { at: usize },
    /// The line ends in a backslash with nothing after it.
    #[error("the line ends with a backslash")]
    TrailingBackslash,
    /// `%command%` appears more than once.
    #[error("%command% appears more than once")]
    RepeatedCommand,
}

/// A line split into what it adds around the game's command.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Custom {
    /// Variables to set, in the order written.
    pub env: Vec<(String, OsString)>,
    /// A program and its arguments that start the game's command: the words
    /// before `%command%` after the variables. A relative program path is
    /// found from the game's working folder, as in Steam.
    pub prefix: Vec<OsString>,
    /// Arguments added after the game's own.
    pub suffix: Vec<OsString>,
}

impl Custom {
    /// Whether it changes nothing.
    pub fn is_empty(&self) -> bool {
        self.env.is_empty() && self.prefix.is_empty() && self.suffix.is_empty()
    }

    /// How many words (variables included) the line had, besides `%command%`.
    pub fn words(&self) -> usize {
        self.env.len() + self.prefix.len() + self.suffix.len()
    }
}

impl fmt::Debug for Custom {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Custom {{ env: <{} variables>, prefix: <{} words>, suffix: <{} words> }}",
            self.env.len(),
            self.prefix.len(),
            self.suffix.len()
        )
    }
}

/// Reads `line`, expanding `$NAME`, `${NAME}` and a leading `~` from this
/// program's environment as a shell would (an unset variable is empty).
///
/// # Errors
///
/// A quote left open, a trailing backslash, `%command%` twice, or command
/// substitution (`$(...)`, backticks) and other `${...}` forms.
pub fn parse(line: &LaunchLine) -> Result<Custom, ParseError> {
    parse_with(line, &|name| std::env::var(name).ok())
}

/// [`parse`] with `lookup` standing in for the environment.
fn parse_with(line: &LaunchLine, lookup: Lookup<'_>) -> Result<Custom, ParseError> {
    let words = split(line.as_str(), lookup)?;
    let mut before = Vec::new();
    let mut after = Vec::new();
    let mut found = false;
    for word in words {
        // Only an unquoted, whole word counts; `split` marks those.
        if word.bare && word.text == COMMAND_WORD {
            if found {
                return Err(ParseError::RepeatedCommand);
            }
            found = true;
        } else if found {
            after.push(word.text);
        } else {
            before.push(word);
        }
    }
    if !found {
        // No `%command%`: everything is added after the game's arguments.
        return Ok(Custom {
            suffix: before.into_iter().map(|w| w.text.into()).collect(),
            ..Custom::default()
        });
    }
    let mut env = Vec::new();
    let mut prefix = Vec::new();
    for word in before {
        if prefix.is_empty()
            && let Some((name, value)) = variable(&word)
        {
            env.push((name.to_owned(), value.into()));
        } else {
            prefix.push(word.text.into());
        }
    }
    Ok(Custom {
        env,
        prefix,
        suffix: after.into_iter().map(Into::into).collect(),
    })
}

/// `NAME=value` for a word that begins with a valid name, else `None`.
fn variable(word: &Word) -> Option<(&str, &str)> {
    let (name, value) = word.text.split_once('=')?;
    let mut chars = name.chars();
    let first = chars.next()?;
    let valid = (first.is_ascii_alphabetic() || first == '_') && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    // A quote in the name part (`"A"=1`) is not an assignment in a shell.
    (valid && word.name_bare(name.len())).then_some((name, value))
}

struct Word {
    text: String,
    /// No quote, backslash or expansion was used anywhere in it.
    bare: bool,
    /// Where in `text` the first quote, escape or expansion began.
    first_special: Option<usize>,
}

impl Word {
    /// Notes that something other than plain characters is being added now.
    fn mark(&mut self) {
        self.bare = false;
        self.first_special.get_or_insert(self.text.len());
    }

    /// Whether the word so far is `NAME=` or `NAME=…:` with a plain name, so a
    /// `~` next starts a home folder.
    fn bare_assignment_prefix(&self) -> bool {
        let Some((name, _)) = self.text.split_once('=') else {
            return false;
        };
        self.text.ends_with(['=', ':'])
            && !name.is_empty()
            && name.chars().next().is_some_and(is_name_start)
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            && self.name_bare(name.len())
    }

    /// Whether the first `len` bytes are plain, unquoted characters.
    fn name_bare(&self, len: usize) -> bool {
        self.first_special.is_none_or(|at| at > len)
    }
}

type Chars<'a> = std::iter::Peekable<std::iter::Enumerate<std::str::Chars<'a>>>;

/// Looks up an environment variable by name.
type Lookup<'a> = &'a dyn Fn(&str) -> Option<String>;

fn is_name_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}

/// What follows a `$` already read at `at`: `NAME` or `{NAME}` become the
/// variable's value (empty if unset); a `$` before anything else (white
/// space, a quote, the end) stays as it is. `$(`, special parameters such as
/// `$?` and `$1`, and the forms of `${` that do more than name a variable are
/// refused.
fn dollar(chars: &mut Chars<'_>, at: usize, lookup: Lookup<'_>) -> Result<String, ParseError> {
    let mut name = String::new();
    match chars.peek().map(|&(_, c)| c) {
        Some('(') => return Err(ParseError::Unsupported { at }),
        Some('{') => {
            chars.next();
            loop {
                match chars.next() {
                    Some((_, '}')) => break,
                    Some((_, c)) if c.is_ascii_alphanumeric() || c == '_' => name.push(c),
                    _ => return Err(ParseError::Unsupported { at }),
                }
            }
            if !name.chars().next().is_some_and(is_name_start) {
                return Err(ParseError::Unsupported { at });
            }
        }
        Some(c) if is_name_start(c) => {
            while let Some(&(_, c)) = chars.peek() {
                if !(c.is_ascii_alphanumeric() || c == '_') {
                    break;
                }
                name.push(c);
                chars.next();
            }
        }
        // `$?`, `$$`, `$1`, `$@` and the like would need a shell to mean anything.
        Some(c) if c.is_ascii_digit() || "?$@*#!-".contains(c) => return Err(ParseError::Unsupported { at }),
        _ => return Ok("$".to_owned()),
    }
    Ok(lookup(&name).unwrap_or_default())
}

/// Shell-style word splitting: white space separates words; single quotes keep
/// everything; double quotes keep everything but `\"`, `\\`, `\$` and `` \` ``
/// and expand `$NAME` and `${NAME}`; outside quotes a backslash escapes the
/// next character, and `$NAME`, `${NAME}` and a leading `~` are expanded.
/// A backslash before a newline joins the lines. Command substitution is
/// refused, and an expanded value is never split further.
fn split(input: &str, lookup: Lookup<'_>) -> Result<Vec<Word>, ParseError> {
    let mut words = Vec::new();
    let mut current: Option<Word> = None;
    let mut chars: Chars<'_> = input.chars().enumerate().peekable();
    while let Some((at, c)) = chars.next() {
        match c {
            c if c.is_whitespace() => words.extend(current.take()),
            '\'' => {
                let word = current.get_or_insert_with(new_word);
                word.mark();
                loop {
                    match chars.next() {
                        Some((_, '\'')) => break,
                        Some((_, c)) => word.text.push(c),
                        None => return Err(ParseError::UnclosedQuote { at }),
                    }
                }
            }
            '"' => {
                let word = current.get_or_insert_with(new_word);
                word.mark();
                loop {
                    match chars.next() {
                        Some((_, '"')) => break,
                        Some((_, '\\')) => match chars.next() {
                            // A backslash before a newline joins the lines, as in a shell.
                            Some((_, '\n')) => {}
                            Some((_, c @ ('"' | '\\' | '$' | '`'))) => word.text.push(c),
                            Some((_, c)) => {
                                word.text.push('\\');
                                word.text.push(c);
                            }
                            None => return Err(ParseError::UnclosedQuote { at }),
                        },
                        Some((at, '$')) => word.text.push_str(&dollar(&mut chars, at, lookup)?),
                        Some((at, '`')) => return Err(ParseError::Unsupported { at }),
                        Some((_, c)) => word.text.push(c),
                        None => return Err(ParseError::UnclosedQuote { at }),
                    }
                }
            }
            '\\' => match chars.next() {
                // A backslash before a newline joins the lines, as in a shell.
                Some((_, '\n')) => {}
                Some((_, c)) => {
                    let word = current.get_or_insert_with(new_word);
                    word.mark();
                    word.text.push(c);
                }
                None => return Err(ParseError::TrailingBackslash),
            },
            '$' => {
                let value = dollar(&mut chars, at, lookup)?;
                // As in a shell, an unquoted variable that is unset or empty
                // is no word at all; only a quoted one leaves an empty word.
                if !value.is_empty() || current.is_some() {
                    let word = current.get_or_insert_with(new_word);
                    word.mark();
                    word.text.push_str(&value);
                }
            }
            '`' => return Err(ParseError::Unsupported { at }),
            // At the start of a word, and as in a shell after the `=` or a `:`
            // of an assignment (`PATH=$PATH:~/bin`).
            '~' if chars
                .peek()
                .is_none_or(|&(_, n)| n == '/' || n == ':' || n.is_whitespace())
                && current.as_ref().is_none_or(|w| w.bare_assignment_prefix()) =>
            {
                let word = current.get_or_insert_with(new_word);
                word.mark();
                match lookup("HOME") {
                    Some(home) => word.text.push_str(&home),
                    None => word.text.push('~'),
                }
            }
            c => {
                current.get_or_insert_with(new_word).text.push(c);
            }
        }
    }
    words.extend(current);
    Ok(words)
}

fn new_word() -> Word {
    Word {
        text: String::new(),
        bare: true,
        first_special: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn custom(line: &str) -> Custom {
        parse(&LaunchLine::new(line)).unwrap()
    }

    fn os(words: &[&str]) -> Vec<OsString> {
        words.iter().map(OsString::from).collect()
    }

    #[test]
    fn issues_example() {
        let c = custom("VAR=1 gamemoderun %command% -novid");
        assert_eq!(c.env, vec![("VAR".to_owned(), OsString::from("1"))]);
        assert_eq!(c.prefix, os(&["gamemoderun"]));
        assert_eq!(c.suffix, os(&["-novid"]));
    }

    #[test]
    fn env_only_before_the_command() {
        let c = custom("MANGOHUD=1 %command%");
        assert_eq!(c.env.len(), 1);
        assert!(c.prefix.is_empty() && c.suffix.is_empty());
    }

    #[test]
    fn no_command_word_means_arguments() {
        let c = custom("-windowed -w 1280");
        assert!(c.env.is_empty() && c.prefix.is_empty());
        assert_eq!(c.suffix, os(&["-windowed", "-w", "1280"]));
    }

    #[test]
    fn command_alone_and_empty() {
        assert!(custom("%command%").is_empty());
        assert!(custom("").is_empty());
        assert!(custom("   ").is_empty());
    }

    #[test]
    fn quotes_and_escapes() {
        let c = custom(r#"A="two words" B='it'\''s' wrap "x y" %command% --name "Ann \"A\"" a\ b"#);
        assert_eq!(
            c.env,
            vec![
                ("A".to_owned(), OsString::from("two words")),
                ("B".to_owned(), OsString::from("it's"))
            ]
        );
        assert_eq!(c.prefix, os(&["wrap", "x y"]));
        assert_eq!(c.suffix, os(&["--name", r#"Ann "A""#, "a b"]));
    }

    #[test]
    fn a_variable_after_the_program_is_an_argument() {
        let c = custom("env X=1 %command%");
        assert!(c.env.is_empty());
        assert_eq!(c.prefix, os(&["env", "X=1"]));
    }

    #[test]
    fn a_quoted_command_word_is_not_the_marker() {
        let c = custom(r#"wrap "%command%""#);
        assert!(c.prefix.is_empty());
        assert_eq!(c.suffix, os(&["wrap", "%command%"]));
    }

    #[test]
    fn bad_names_are_not_variables() {
        assert_eq!(custom("1A=x %command%").prefix, os(&["1A=x"]));
        assert_eq!(custom("=x %command%").prefix, os(&["=x"]));
        assert_eq!(custom(r#""A"=x %command%"#).prefix, os(&["A=x"]));
    }

    #[test]
    fn errors_report_a_position_not_the_text() {
        let err = parse(&LaunchLine::new("X=secret \"oops")).unwrap_err();
        assert_eq!(err, ParseError::UnclosedQuote { at: 9 });
        assert!(!err.to_string().contains("secret"));
        assert_eq!(
            parse(&LaunchLine::new("'a")).unwrap_err(),
            ParseError::UnclosedQuote { at: 0 }
        );
        assert_eq!(
            parse(&LaunchLine::new("a\\")).unwrap_err(),
            ParseError::TrailingBackslash
        );
        assert_eq!(
            parse(&LaunchLine::new("%command% %command%")).unwrap_err(),
            ParseError::RepeatedCommand
        );
    }

    #[test]
    fn a_backslash_before_a_newline_joins_the_lines() {
        let c = custom("wrap \\\n  %command% -x \"a\\\nb\"");
        assert_eq!(c.prefix, os(&["wrap"]));
        assert_eq!(c.suffix, os(&["-x", "ab"]));
    }

    fn with_env(line: &str) -> Result<Custom, ParseError> {
        let lookup = |name: &str| match name {
            "HOME" => Some("/home/me".to_owned()),
            "LIB" => Some("a b".to_owned()),
            _ => None,
        };
        parse_with(&LaunchLine::new(line), &lookup)
    }

    #[test]
    fn variables_and_home_are_expanded() {
        let c =
            with_env(r#"LD_PRELOAD=$HOME/lib.so "${HOME}/bin/wrap" ~/x ~ %command% "$LIB" '$HOME' \$HOME $NOPE- $ 5$"#)
                .unwrap();
        assert_eq!(
            c.env,
            vec![("LD_PRELOAD".to_owned(), OsString::from("/home/me/lib.so"))]
        );
        assert_eq!(c.prefix, os(&["/home/me/bin/wrap", "/home/me/x", "/home/me"]));
        assert_eq!(c.suffix, os(&["a b", "$HOME", "$HOME", "-", "$", "5$"]));
        // `~` only starts a word, and `~user` is left alone.
        assert_eq!(with_env("a~ ~me %command%").unwrap().prefix, os(&["a~", "~me"]));
    }

    #[test]
    fn an_unset_variable_is_no_word_unless_quoted() {
        let c = with_env(r#"$NOPE %command% $NOPE -x "$NOPE" '' A=$NOPE"#).unwrap();
        assert!(c.prefix.is_empty());
        assert_eq!(c.suffix, os(&["-x", "", "", "A="]));
        // Next to other text it still counts.
        assert_eq!(with_env("a$NOPE %command%").unwrap().prefix, os(&["a"]));
    }

    #[test]
    fn home_is_expanded_in_assignments_too() {
        let c = with_env("PATH=$HOME/bin:~/bin FOO=~/lib BAR=a~ wrap %command%").unwrap();
        assert_eq!(
            c.env,
            vec![
                ("PATH".to_owned(), OsString::from("/home/me/bin:/home/me/bin")),
                ("FOO".to_owned(), OsString::from("/home/me/lib")),
                ("BAR".to_owned(), OsString::from("a~")),
            ]
        );
    }

    #[test]
    fn special_parameters_are_refused() {
        for line in ["$? %command%", "x $$", "$1", "$@", "$# %command%", "\"$!\""] {
            assert!(matches!(with_env(line), Err(ParseError::Unsupported { .. })), "{line}");
        }
    }

    #[test]
    fn substitution_is_refused_with_a_position() {
        for (line, at) in [
            ("a $(id) b", 2),
            ("x `id`", 2),
            (r#""$(id)""#, 1),
            ("${HOME:-x}", 0),
            ("${}", 0),
        ] {
            assert_eq!(with_env(line).unwrap_err(), ParseError::Unsupported { at }, "{line}");
        }
    }

    #[test]
    fn an_empty_quote_before_a_name_is_not_an_assignment() {
        assert_eq!(with_env(r#"""A=1 %command%"#).unwrap().prefix, os(&["A=1"]));
        assert_eq!(with_env(r#"A""=1 %command%"#).unwrap().prefix, os(&["A=1"]));
        assert_eq!(with_env(r#"$HOME=1 %command%"#).unwrap().prefix, os(&["/home/me=1"]));
        assert_eq!(with_env(r#"A="" %command%"#).unwrap().env.len(), 1);
    }

    #[test]
    fn debug_hides_the_text() {
        let line = LaunchLine::new("TOKEN=hunter2 %command%");
        assert!(!format!("{line:?}").contains("hunter2"));
        let c = custom("TOKEN=hunter2 wrap %command% --key hunter2");
        let shown = format!("{c:?}");
        assert!(!shown.contains("hunter2") && !shown.contains("TOKEN"), "{shown}");
    }
}
