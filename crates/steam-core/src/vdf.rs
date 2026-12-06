//! Valve KeyValues ("VDF") in both forms Steam sends:
//! text (app info) and binary (package info).

use thiserror::Error;

#[derive(Debug, Clone, PartialEq)]
pub enum Vdf {
    Str(String),
    Int(i64),
    Float(f32),
    Map(Vec<(String, Vdf)>),
}

#[derive(Debug, Error, PartialEq)]
pub enum VdfError {
    #[error("unexpected end of input")]
    Eof,
    #[error("unexpected token at byte {0}")]
    Unexpected(usize),
    #[error("unsupported binary type {0:#x}")]
    UnsupportedType(u8),
    #[error("invalid UTF-8")]
    Utf8,
}

impl Vdf {
    /// Child `key` of a map. Keys are case-insensitive, as in Steam.
    pub fn get(&self, key: &str) -> Option<&Vdf> {
        self.entries()
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v)
    }

    /// Nested lookup, e.g. `path(&["common", "name"])`.
    pub fn path(&self, keys: &[&str]) -> Option<&Vdf> {
        keys.iter().try_fold(self, |node, key| node.get(key))
    }

    /// Children of a map; empty for other values.
    pub fn entries(&self) -> &[(String, Vdf)] {
        match self {
            Vdf::Map(entries) => entries,
            _ => &[],
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Vdf::Str(s) => Some(s),
            _ => None,
        }
    }

    /// Numbers, including numbers written as text (text VDF has only strings).
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Vdf::Int(i) => Some(*i),
            Vdf::Str(s) => s.trim().parse().ok(),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------- text

/// Parses text KeyValues and returns the root key and its value.
pub fn parse_text(input: &str) -> Result<(String, Vdf), VdfError> {
    let mut lexer = Lexer {
        src: input.as_bytes(),
        pos: 0,
    };
    let mut entries = lexer.map_body(false)?;
    if entries.is_empty() {
        return Err(VdfError::Eof);
    }
    Ok(entries.swap_remove(0))
}

struct Lexer<'a> {
    src: &'a [u8],
    pos: usize,
}

enum Token {
    Open,
    Close,
    Str(String),
}

impl Lexer<'_> {
    fn map_body(&mut self, nested: bool) -> Result<Vec<(String, Vdf)>, VdfError> {
        let mut entries = Vec::new();
        loop {
            let key = match self.next()? {
                None if !nested => return Ok(entries),
                None => return Err(VdfError::Eof),
                Some(Token::Close) if nested => return Ok(entries),
                Some(Token::Str(key)) => key,
                Some(_) => return Err(VdfError::Unexpected(self.pos)),
            };
            let value = match self.next()?.ok_or(VdfError::Eof)? {
                Token::Open => Vdf::Map(self.map_body(true)?),
                Token::Str(s) => Vdf::Str(s),
                Token::Close => return Err(VdfError::Unexpected(self.pos)),
            };
            entries.push((key, value));
        }
    }

    fn next(&mut self) -> Result<Option<Token>, VdfError> {
        loop {
            self.skip_space_and_comments();
            let Some(&c) = self.src.get(self.pos) else {
                return Ok(None);
            };
            match c {
                b'{' => {
                    self.pos += 1;
                    return Ok(Some(Token::Open));
                }
                b'}' => {
                    self.pos += 1;
                    return Ok(Some(Token::Close));
                }
                // Platform conditionals like [$WIN32]: ignored.
                b'[' => {
                    while self.src.get(self.pos).is_some_and(|&c| c != b']') {
                        self.pos += 1;
                    }
                    self.pos += 1;
                }
                b'"' => return self.quoted().map(|s| Some(Token::Str(s))),
                _ => return self.bare().map(|s| Some(Token::Str(s))),
            }
        }
    }

    fn skip_space_and_comments(&mut self) {
        while let Some(&c) = self.src.get(self.pos) {
            if c.is_ascii_whitespace() || c == 0 {
                self.pos += 1;
            } else if self.src[self.pos..].starts_with(b"//") {
                while self.src.get(self.pos).is_some_and(|&c| c != b'\n') {
                    self.pos += 1;
                }
            } else {
                break;
            }
        }
    }

    fn quoted(&mut self) -> Result<String, VdfError> {
        self.pos += 1; // opening quote
        let mut out = Vec::new();
        loop {
            let c = *self.src.get(self.pos).ok_or(VdfError::Eof)?;
            self.pos += 1;
            match c {
                b'"' => break,
                b'\\' => {
                    let e = *self.src.get(self.pos).ok_or(VdfError::Eof)?;
                    self.pos += 1;
                    out.push(match e {
                        b'n' => b'\n',
                        b't' => b'\t',
                        other => other, // \" and \\ and anything else: the char itself
                    });
                }
                _ => out.push(c),
            }
        }
        String::from_utf8(out).map_err(|_| VdfError::Utf8)
    }

    fn bare(&mut self) -> Result<String, VdfError> {
        let start = self.pos;
        while self
            .src
            .get(self.pos)
            .is_some_and(|&c| !c.is_ascii_whitespace() && !matches!(c, b'{' | b'}' | b'"'))
        {
            self.pos += 1;
        }
        std::str::from_utf8(&self.src[start..self.pos])
            .map(str::to_owned)
            .map_err(|_| VdfError::Utf8)
    }
}

/// Writes text KeyValues in the layout the official client uses for `.acf`
/// files. Numbers are written as strings, as text KeyValues have no others.
pub fn to_text(key: &str, value: &Vdf) -> String {
    let mut out = String::new();
    write_entry(&mut out, key, value, 0);
    out
}

fn write_entry(out: &mut String, key: &str, value: &Vdf, depth: usize) {
    let indent = "\t".repeat(depth);
    out.push_str(&indent);
    write_quoted(out, key);
    match value {
        Vdf::Map(entries) => {
            out.push('\n');
            out.push_str(&indent);
            out.push_str("{\n");
            for (k, v) in entries {
                write_entry(out, k, v, depth + 1);
            }
            out.push_str(&indent);
            out.push_str("}\n");
        }
        Vdf::Str(s) => write_value(out, s),
        Vdf::Int(i) => write_value(out, &i.to_string()),
        Vdf::Float(f) => write_value(out, &f.to_string()),
    }
}

fn write_value(out: &mut String, value: &str) {
    out.push_str("\t\t");
    write_quoted(out, value);
    out.push('\n');
}

fn write_quoted(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
}

// ---------------------------------------------------------------- binary

const BIN_MAP: u8 = 0x00;
const BIN_STRING: u8 = 0x01;
const BIN_INT32: u8 = 0x02;
const BIN_FLOAT32: u8 = 0x03;
const BIN_POINTER: u8 = 0x04;
const BIN_COLOR: u8 = 0x06;
const BIN_UINT64: u8 = 0x07;
const BIN_END: u8 = 0x08;
const BIN_INT64: u8 = 0x0A;
const BIN_END_ALT: u8 = 0x0B;

/// Parses binary KeyValues and returns the root key and its value.
pub fn parse_binary(input: &[u8]) -> Result<(String, Vdf), VdfError> {
    let mut reader = Binary { src: input, pos: 0 };
    let mut entries = reader.map_body()?;
    if entries.is_empty() {
        return Err(VdfError::Eof);
    }
    Ok(entries.swap_remove(0))
}

struct Binary<'a> {
    src: &'a [u8],
    pos: usize,
}

impl Binary<'_> {
    fn map_body(&mut self) -> Result<Vec<(String, Vdf)>, VdfError> {
        let mut entries = Vec::new();
        loop {
            // A document may end without a final END byte.
            let Some(kind) = self.src.get(self.pos).copied() else {
                return Ok(entries);
            };
            self.pos += 1;
            if kind == BIN_END || kind == BIN_END_ALT {
                return Ok(entries);
            }
            let key = self.cstr()?;
            let value = match kind {
                BIN_MAP => Vdf::Map(self.map_body()?),
                BIN_STRING => Vdf::Str(self.cstr()?),
                BIN_INT32 | BIN_POINTER | BIN_COLOR => Vdf::Int(i32::from_le_bytes(self.take()?) as i64),
                BIN_FLOAT32 => Vdf::Float(f32::from_le_bytes(self.take()?)),
                BIN_UINT64 => Vdf::Int(u64::from_le_bytes(self.take()?) as i64),
                BIN_INT64 => Vdf::Int(i64::from_le_bytes(self.take()?)),
                other => return Err(VdfError::UnsupportedType(other)),
            };
            entries.push((key, value));
        }
    }

    fn take<const N: usize>(&mut self) -> Result<[u8; N], VdfError> {
        let bytes = self.src.get(self.pos..self.pos + N).ok_or(VdfError::Eof)?;
        self.pos += N;
        Ok(bytes.try_into().expect("slice has length N"))
    }

    fn cstr(&mut self) -> Result<String, VdfError> {
        let rest = &self.src[self.pos..];
        let len = rest.iter().position(|&b| b == 0).ok_or(VdfError::Eof)?;
        self.pos += len + 1;
        Ok(String::from_utf8_lossy(&rest[..len]).into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_app_info() {
        let input = "\"appinfo\"\n{\n\t\"appid\"\t\t\"440\"\n\t\"common\"\n\t{\n\t\t\"name\"\t\t\"Some \\\"Quoted\\\" Game\"\n\t\t\"type\"\t\t\"Game\" [$WIN32]\n\t}\n\t// a comment\n\tbare value\n}\n\0";
        let (key, root) = parse_text(input).unwrap();
        assert_eq!(key, "appinfo");
        assert_eq!(root.get("APPID").and_then(Vdf::as_i64), Some(440));
        assert_eq!(
            root.path(&["common", "name"]).and_then(Vdf::as_str),
            Some("Some \"Quoted\" Game")
        );
        assert_eq!(root.path(&["common", "type"]).and_then(Vdf::as_str), Some("Game"));
        assert_eq!(root.get("bare").and_then(Vdf::as_str), Some("value"));
    }

    #[test]
    fn text_errors() {
        assert_eq!(parse_text(""), Err(VdfError::Eof));
        assert!(parse_text("\"a\" { \"b\" \"c\"").is_err());
        assert!(parse_text("\"a\" }").is_err());
    }

    fn bin_str(out: &mut Vec<u8>, s: &str) {
        out.extend_from_slice(s.as_bytes());
        out.push(0);
    }

    #[test]
    fn binary_package_info() {
        // "123" { "packageid" int 123, "appids" { "0" int 10, "1" int 20 }, "name" "x", "big" u64 }
        let mut b = vec![BIN_MAP];
        bin_str(&mut b, "123");
        b.push(BIN_INT32);
        bin_str(&mut b, "packageid");
        b.extend_from_slice(&123i32.to_le_bytes());
        b.push(BIN_MAP);
        bin_str(&mut b, "appids");
        for (i, id) in [10i32, 20].iter().enumerate() {
            b.push(BIN_INT32);
            bin_str(&mut b, &i.to_string());
            b.extend_from_slice(&id.to_le_bytes());
        }
        b.push(BIN_END);
        b.push(BIN_STRING);
        bin_str(&mut b, "name");
        bin_str(&mut b, "x");
        b.push(BIN_UINT64);
        bin_str(&mut b, "big");
        b.extend_from_slice(&(1u64 << 40).to_le_bytes());
        b.push(BIN_END);
        b.push(BIN_END);

        let (key, root) = parse_binary(&b).unwrap();
        assert_eq!(key, "123");
        assert_eq!(root.get("packageid").and_then(Vdf::as_i64), Some(123));
        let apps: Vec<_> = root
            .get("appids")
            .unwrap()
            .entries()
            .iter()
            .filter_map(|(_, v)| v.as_i64())
            .collect();
        assert_eq!(apps, [10, 20]);
        assert_eq!(root.get("name").and_then(Vdf::as_str), Some("x"));
        assert_eq!(root.get("big").and_then(Vdf::as_i64), Some(1 << 40));
    }

    #[test]
    fn binary_truncated() {
        let mut b = vec![BIN_INT32];
        bin_str(&mut b, "x");
        b.extend_from_slice(&[1, 2]);
        assert_eq!(parse_binary(&b), Err(VdfError::Eof));
        assert_eq!(parse_binary(&[0x05, b'a', 0]), Err(VdfError::UnsupportedType(5)));
    }

    #[test]
    fn text_writer_round_trips() {
        let value = Vdf::Map(vec![
            ("appid".into(), Vdf::Str("10".into())),
            ("name".into(), Vdf::Str("Say \"hi\"\tC:\\Games\nline".into())),
            ("count".into(), Vdf::Int(-3)),
            (
                "InstalledDepots".into(),
                Vdf::Map(vec![(
                    "11".into(),
                    Vdf::Map(vec![("manifest".into(), Vdf::Str("123".into()))]),
                )]),
            ),
            ("empty".into(), Vdf::Map(vec![])),
        ]);
        let text = to_text("AppState", &value);
        assert!(text.starts_with("\"AppState\"\n{\n\t\"appid\"\t\t\"10\"\n"));
        let (key, parsed) = parse_text(&text).unwrap();
        assert_eq!(key, "AppState");
        let expected = match value {
            Vdf::Map(mut entries) => {
                entries[2].1 = Vdf::Str("-3".into());
                Vdf::Map(entries)
            }
            _ => unreachable!(),
        };
        assert_eq!(parsed, expected);
    }
}
