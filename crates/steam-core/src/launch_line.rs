//! A game's launch options as the player typed them, and how they are read.
//!
//! The line follows Steam's `%command%` convention: what comes before the
//! word `%command%` wraps the game's command, what comes after is added to
//! its arguments, and leading `NAME=value` words are environment variables.
//! It is split into words like a POSIX shell would (quotes and backslashes)
//! but never run through one.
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
    /// before `%command%` after the variables.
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

/// Reads `line`.
///
/// # Errors
///
/// A quote left open, a trailing backslash, or `%command%` twice.
pub fn parse(line: &LaunchLine) -> Result<Custom, ParseError> {
    let words = split(line.as_str())?;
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
    /// No quote or backslash was used anywhere in it.
    bare: bool,
    /// How many bytes at the start came from unquoted, unescaped characters.
    bare_prefix: usize,
}

impl Word {
    fn name_bare(&self, len: usize) -> bool {
        self.bare_prefix >= len
    }
}

/// POSIX-style word splitting: white space separates words; single quotes keep
/// everything; double quotes keep everything but `\"`, `\\`, `\$` and `` \` ``;
/// a backslash outside quotes escapes the next character.
fn split(input: &str) -> Result<Vec<Word>, ParseError> {
    let mut words = Vec::new();
    let mut current: Option<Word> = None;
    let mut chars = input.chars().enumerate();
    while let Some((at, c)) = chars.next() {
        match c {
            c if c.is_whitespace() => words.extend(current.take()),
            '\'' => {
                let word = current.get_or_insert_with(new_word);
                word.bare = false;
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
                word.bare = false;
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
                    word.bare = false;
                    word.text.push(c);
                }
                None => return Err(ParseError::TrailingBackslash),
            },
            c => {
                let word = current.get_or_insert_with(new_word);
                word.text.push(c);
                if word.bare_prefix == word.text.len() - c.len_utf8() {
                    word.bare_prefix = word.text.len();
                }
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
        bare_prefix: 0,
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

    #[test]
    fn debug_hides_the_text() {
        let line = LaunchLine::new("TOKEN=hunter2 %command%");
        assert!(!format!("{line:?}").contains("hunter2"));
        let c = custom("TOKEN=hunter2 wrap %command% --key hunter2");
        let shown = format!("{c:?}");
        assert!(!shown.contains("hunter2") && !shown.contains("TOKEN"), "{shown}");
    }
}
