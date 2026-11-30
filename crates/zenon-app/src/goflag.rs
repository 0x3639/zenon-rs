#![forbid(unsafe_code)]

//! Go `flag` package compatible command-line parser.
//!
//! 1:1 behavioral port of the parts of Go's standard `flag` package
//! (`flag.FlagSet.Parse` / `parseOne`, `boolValue`, `intValue`, `uintValue`,
//! `uint64Value`, `stringValue`, `PrintDefaults`) and `strconv.ParseBool`,
//! `strconv.ParseInt(s, 0, 64)`, `strconv.ParseUint(s, 0, 64)` and `strconv.Quote`
//! that `znnd` (via `urfave/cli/v2`) and `devnet-keygen` (via `flag`) rely on:
//!
//! - both `-name` and `--name` spell the same flag;
//! - `-name=value` and `-name value` set non-boolean flags, while boolean flags
//!   only take a value through `-name=value` (`strconv.ParseBool` spellings);
//! - integers accept Go base prefixes (`0x`, `0o`, `0b`, leading `0` octal) and
//!   `_` digit separators;
//! - parsing stops at the first non-flag argument, `-` or after `--`;
//! - a repeated flag keeps the last value.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// Value type of a flag, selecting the Go `flag.Value` implementation it mirrors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlagKind {
    /// `flag.boolValue` (`strconv.ParseBool`).
    Bool,
    /// `flag.stringValue`.
    String,
    /// `flag.intValue` (`strconv.ParseInt(s, 0, strconv.IntSize)` with 64-bit `int`).
    Int,
    /// `flag.uintValue` (`strconv.ParseUint(s, 0, strconv.IntSize)` with 64-bit `uint`).
    Uint,
    /// `flag.uint64Value` (`strconv.ParseUint(s, 0, 64)`).
    Uint64,
}

/// Static definition of a flag: canonical name, aliases, kind, default and usage.
#[derive(Clone, Debug)]
pub struct FlagSpec {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    pub kind: FlagKind,
    /// Default value as Go's `Value.String()` renders it.
    pub default: String,
    pub usage: &'static str,
}

impl FlagSpec {
    pub fn new(
        name: &'static str,
        kind: FlagKind,
        default: impl Into<String>,
        usage: &'static str,
    ) -> Self {
        Self {
            name,
            aliases: &[],
            kind,
            default: default.into(),
            usage,
        }
    }

    pub fn with_aliases(mut self, aliases: &'static [&'static str]) -> Self {
        self.aliases = aliases;
        self
    }
}

/// Error produced while parsing, rendered exactly like Go's `flag` package errors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FlagError {
    /// `bad flag syntax: %s`
    BadSyntax(String),
    /// `flag provided but not defined: -%s`
    NotDefined(String),
    /// `flag needs an argument: -%s`
    NeedsArgument(String),
    /// `invalid boolean value %q for -%s: %v`
    InvalidBool {
        value: String,
        name: String,
        reason: NumErrorKind,
    },
    /// `invalid value %q for flag -%s: %v`
    InvalidValue {
        value: String,
        name: String,
        reason: NumErrorKind,
    },
    /// `flag.ErrHelp`: `-help`/`-h` given to a set that does not define them.
    Help,
}

impl fmt::Display for FlagError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadSyntax(s) => write!(f, "bad flag syntax: {s}"),
            Self::NotDefined(n) => write!(f, "flag provided but not defined: -{n}"),
            Self::NeedsArgument(n) => write!(f, "flag needs an argument: -{n}"),
            Self::InvalidBool {
                value,
                name,
                reason,
            } => write!(
                f,
                "invalid boolean value {} for -{name}: {reason}",
                go_quote(value)
            ),
            Self::InvalidValue {
                value,
                name,
                reason,
            } => write!(
                f,
                "invalid value {} for flag -{name}: {reason}",
                go_quote(value)
            ),
            Self::Help => f.write_str("flag: help requested"),
        }
    }
}

impl std::error::Error for FlagError {}

/// Go `flag` package mapping of `strconv` failures (`errParse` / `errRange`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NumErrorKind {
    /// `strconv.ErrSyntax` -> `parse error`.
    Syntax,
    /// `strconv.ErrRange` -> `value out of range`.
    Range,
}

impl fmt::Display for NumErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Syntax => f.write_str("parse error"),
            Self::Range => f.write_str("value out of range"),
        }
    }
}

/// `strconv.ParseBool`.
pub fn parse_go_bool(s: &str) -> Result<bool, NumErrorKind> {
    match s {
        "1" | "t" | "T" | "TRUE" | "true" | "True" => Ok(true),
        "0" | "f" | "F" | "FALSE" | "false" | "False" => Ok(false),
        _ => Err(NumErrorKind::Syntax),
    }
}

fn lower(c: u8) -> u8 {
    c | (b'x' - b'X')
}

/// `strconv.underscoreOK`.
fn underscore_ok(s: &str) -> bool {
    let mut s = s.as_bytes();
    let mut saw = b'^';
    let mut i = 0;
    if !s.is_empty() && (s[0] == b'-' || s[0] == b'+') {
        s = &s[1..];
    }
    let mut hex = false;
    if s.len() >= 2 && s[0] == b'0' && matches!(lower(s[1]), b'b' | b'o' | b'x') {
        i = 2;
        saw = b'0';
        hex = lower(s[1]) == b'x';
    }
    while i < s.len() {
        let c = s[i];
        if c.is_ascii_digit() || (hex && (b'a'..=b'f').contains(&lower(c))) {
            saw = b'0';
            i += 1;
            continue;
        }
        if c == b'_' {
            if saw != b'0' {
                return false;
            }
            saw = b'_';
            i += 1;
            continue;
        }
        if saw == b'_' {
            return false;
        }
        saw = b'!';
        i += 1;
    }
    saw != b'_'
}

/// `strconv.ParseUint(s, 0, 64)`.
pub fn parse_go_uint64(s: &str) -> Result<u64, NumErrorKind> {
    if s.is_empty() {
        return Err(NumErrorKind::Syntax);
    }
    let s0 = s;
    let bytes = s.as_bytes();
    let (base, digits): (u64, &[u8]) = if bytes[0] == b'0' {
        if bytes.len() >= 3 && lower(bytes[1]) == b'b' {
            (2, &bytes[2..])
        } else if bytes.len() >= 3 && lower(bytes[1]) == b'o' {
            (8, &bytes[2..])
        } else if bytes.len() >= 3 && lower(bytes[1]) == b'x' {
            (16, &bytes[2..])
        } else {
            (8, &bytes[1..])
        }
    } else {
        (10, bytes)
    };

    let cutoff = u64::MAX / base + 1;
    let mut underscores = false;
    let mut n: u64 = 0;
    for &c in digits {
        let d = if c == b'_' {
            underscores = true;
            continue;
        } else if c.is_ascii_digit() {
            u64::from(c - b'0')
        } else if lower(c).is_ascii_lowercase() {
            u64::from(lower(c) - b'a' + 10)
        } else {
            return Err(NumErrorKind::Syntax);
        };
        if d >= base {
            return Err(NumErrorKind::Syntax);
        }
        if n >= cutoff {
            return Err(NumErrorKind::Range);
        }
        n *= base;
        let Some(n1) = n.checked_add(d) else {
            return Err(NumErrorKind::Range);
        };
        n = n1;
    }
    if underscores && !underscore_ok(s0) {
        return Err(NumErrorKind::Syntax);
    }
    Ok(n)
}

/// `strconv.ParseInt(s, 0, 64)`.
pub fn parse_go_int64(s: &str) -> Result<i64, NumErrorKind> {
    if s.is_empty() {
        return Err(NumErrorKind::Syntax);
    }
    let (neg, rest) = if let Some(r) = s.strip_prefix('+') {
        (false, r)
    } else if let Some(r) = s.strip_prefix('-') {
        (true, r)
    } else {
        (false, s)
    };
    let un = match parse_go_uint64(rest) {
        Ok(v) => v,
        Err(NumErrorKind::Range) => u64::MAX,
        Err(NumErrorKind::Syntax) => return Err(NumErrorKind::Syntax),
    };
    let cutoff: u64 = 1 << 63;
    if !neg && un >= cutoff {
        return Err(NumErrorKind::Range);
    }
    if neg && un > cutoff {
        return Err(NumErrorKind::Range);
    }
    if neg {
        Ok((un as i64).wrapping_neg())
    } else {
        Ok(un as i64)
    }
}

/// `strconv.Quote` (Go `%q` for strings).
pub fn go_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{7}' => out.push_str("\\a"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{b}' => out.push_str("\\v"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\x{:02x}", c as u32));
            }
            c if c.is_control() => {
                let v = c as u32;
                if v < 0x10000 {
                    out.push_str(&format!("\\u{v:04x}"));
                } else {
                    out.push_str(&format!("\\U{v:08x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Result of a successful parse: current values, explicitly set flags and the
/// remaining positional arguments (Go `FlagSet.Args()`).
#[derive(Clone, Debug)]
pub struct ParsedFlags {
    specs: Vec<FlagSpec>,
    values: BTreeMap<&'static str, String>,
    set: BTreeSet<&'static str>,
    args: Vec<String>,
}

impl ParsedFlags {
    fn spec(&self, name: &str) -> Option<&FlagSpec> {
        self.specs
            .iter()
            .find(|s| s.name == name || s.aliases.contains(&name))
    }

    /// Go `Value.String()` of the flag (its default when not set).
    pub fn value(&self, name: &str) -> Option<&str> {
        let spec = self.spec(name)?;
        self.values.get(spec.name).map(String::as_str)
    }

    /// `urfave/cli` `Context.IsSet`: the flag (or an alias) was given on the command line.
    pub fn is_set(&self, name: &str) -> bool {
        self.spec(name).is_some_and(|s| self.set.contains(s.name))
    }

    /// `urfave/cli` `Context.String`.
    pub fn string(&self, name: &str) -> String {
        self.value(name).unwrap_or_default().to_string()
    }

    /// `urfave/cli` `Context.Bool` (`lookupBool`: `strconv.ParseBool` of the value, `false` on error).
    pub fn bool(&self, name: &str) -> bool {
        self.value(name)
            .and_then(|v| parse_go_bool(v).ok())
            .unwrap_or(false)
    }

    /// `urfave/cli` `Context.Int` (`lookupInt`: `strconv.ParseInt(value, 0, 64)`, `0` on error).
    pub fn int(&self, name: &str) -> i64 {
        self.value(name)
            .and_then(|v| parse_go_int64(v).ok())
            .unwrap_or(0)
    }

    /// Positional arguments left after flag parsing (`FlagSet.Args()`).
    pub fn args(&self) -> &[String] {
        &self.args
    }
}

/// A set of flag definitions parsed with Go `flag.FlagSet.Parse` semantics.
#[derive(Clone, Debug)]
pub struct FlagSet {
    specs: Vec<FlagSpec>,
}

impl FlagSet {
    pub fn new(specs: Vec<FlagSpec>) -> Self {
        Self { specs }
    }

    pub fn specs(&self) -> &[FlagSpec] {
        &self.specs
    }

    fn lookup(&self, name: &str) -> Option<&FlagSpec> {
        self.specs
            .iter()
            .find(|s| s.name == name || s.aliases.contains(&name))
    }

    /// Parses `args` (without the program name) like `flag.FlagSet.Parse`.
    pub fn parse<I, S>(&self, args: I) -> Result<ParsedFlags, FlagError>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut args: std::collections::VecDeque<String> =
            args.into_iter().map(Into::into).collect();
        let mut values: BTreeMap<&'static str, String> = self
            .specs
            .iter()
            .map(|s| (s.name, s.default.clone()))
            .collect();
        let mut set = BTreeSet::new();

        // flag.FlagSet.parseOne
        while let Some(s) = args.front().cloned() {
            let b = s.as_bytes();
            if b.len() < 2 || b[0] != b'-' {
                break;
            }
            let mut num_minuses = 1;
            if b[1] == b'-' {
                num_minuses += 1;
                if b.len() == 2 {
                    args.pop_front();
                    break;
                }
            }
            let name_full = &s[num_minuses..];
            if name_full.is_empty() || name_full.starts_with('-') || name_full.starts_with('=') {
                return Err(FlagError::BadSyntax(s));
            }
            args.pop_front();

            let (name, value) = match name_full.find('=') {
                Some(i) => (&name_full[..i], Some(name_full[i + 1..].to_string())),
                None => (name_full, None),
            };

            let Some(spec) = self.lookup(name) else {
                if name == "help" || name == "h" {
                    return Err(FlagError::Help);
                }
                return Err(FlagError::NotDefined(name.to_string()));
            };

            let canonical = if spec.kind == FlagKind::Bool {
                // Boolean flags only take a value through `-name=value`.
                let raw = value.unwrap_or_else(|| "true".to_string());
                set_value(spec.kind, &raw).map_err(|reason| FlagError::InvalidBool {
                    value: raw.clone(),
                    name: name.to_string(),
                    reason,
                })?
            } else {
                let raw = match value {
                    Some(v) => v,
                    None => args
                        .pop_front()
                        .ok_or_else(|| FlagError::NeedsArgument(name.to_string()))?,
                };
                set_value(spec.kind, &raw).map_err(|reason| FlagError::InvalidValue {
                    value: raw.clone(),
                    name: name.to_string(),
                    reason,
                })?
            };
            values.insert(spec.name, canonical);
            set.insert(spec.name);
        }

        Ok(ParsedFlags {
            specs: self.specs.clone(),
            values,
            set,
            args: args.into_iter().collect(),
        })
    }

    /// Go `flag.FlagSet.PrintDefaults` output (flags sorted by name; aliases are
    /// listed as separate entries exactly like distinct Go flags).
    pub fn print_defaults(&self) -> String {
        let mut entries: Vec<(&str, &FlagSpec)> = Vec::new();
        for spec in &self.specs {
            entries.push((spec.name, spec));
            for alias in spec.aliases {
                entries.push((alias, spec));
            }
        }
        entries.sort_by(|a, b| a.0.cmp(b.0));

        let mut out = String::new();
        for (name, spec) in entries {
            let mut line = format!("  -{name}");
            let type_name = match spec.kind {
                FlagKind::Bool => "",
                FlagKind::String => "string",
                FlagKind::Int => "int",
                FlagKind::Uint => "uint",
                FlagKind::Uint64 => "uint",
            };
            if !type_name.is_empty() {
                line.push(' ');
                line.push_str(type_name);
            }
            if line.len() <= 4 {
                line.push('\t');
            } else {
                line.push_str("\n    \t");
            }
            line.push_str(&spec.usage.replace('\n', "\n    \t"));
            let is_zero = match spec.kind {
                FlagKind::Bool => spec.default == "false",
                FlagKind::String => spec.default.is_empty(),
                _ => spec.default == "0",
            };
            if !is_zero {
                if spec.kind == FlagKind::String {
                    line.push_str(&format!(" (default {})", go_quote(&spec.default)));
                } else {
                    line.push_str(&format!(" (default {})", spec.default));
                }
            }
            line.push('\n');
            out.push_str(&line);
        }
        out
    }
}

/// Go `flag.Value.Set` for each kind, returning the canonical `Value.String()`.
fn set_value(kind: FlagKind, raw: &str) -> Result<String, NumErrorKind> {
    Ok(match kind {
        FlagKind::Bool => parse_go_bool(raw)?.to_string(),
        FlagKind::String => raw.to_string(),
        FlagKind::Int => parse_go_int64(raw)?.to_string(),
        FlagKind::Uint | FlagKind::Uint64 => parse_go_uint64(raw)?.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_bool_matches_strconv() {
        for t in ["1", "t", "T", "TRUE", "true", "True"] {
            assert_eq!(parse_go_bool(t), Ok(true), "{t}");
        }
        for f in ["0", "f", "F", "FALSE", "false", "False"] {
            assert_eq!(parse_go_bool(f), Ok(false), "{f}");
        }
        for bad in ["", "yes", "no", "tRUE", "on", "2"] {
            assert_eq!(parse_go_bool(bad), Err(NumErrorKind::Syntax), "{bad}");
        }
    }

    #[test]
    fn parse_int_base_prefixes_and_underscores_match_strconv() {
        let ok: &[(&str, i64)] = &[
            ("0", 0),
            ("16", 16),
            ("0x10", 16),
            ("0X10", 16),
            ("010", 8),
            ("0o17", 15),
            ("0O17", 15),
            ("0b11", 3),
            ("1_000", 1000),
            ("0x_1f", 31),
            ("+5", 5),
            ("-1", -1),
            ("-9223372036854775808", i64::MIN),
            ("9223372036854775807", i64::MAX),
        ];
        for (s, want) in ok {
            assert_eq!(parse_go_int64(s), Ok(*want), "{s}");
        }
        let syntax = [
            "", "0x", "08", "1__0", "_1", "1_", "abc", "+-5", "--5", "0b", "1.5", " 1",
        ];
        for s in syntax {
            assert_eq!(parse_go_int64(s), Err(NumErrorKind::Syntax), "{s:?}");
        }
        for s in [
            "9223372036854775808",
            "-9223372036854775809",
            "99999999999999999999",
        ] {
            assert_eq!(parse_go_int64(s), Err(NumErrorKind::Range), "{s}");
        }
    }

    #[test]
    fn parse_uint_matches_strconv() {
        assert_eq!(parse_go_uint64("3000000000"), Ok(3_000_000_000));
        assert_eq!(parse_go_uint64("18446744073709551615"), Ok(u64::MAX));
        assert_eq!(
            parse_go_uint64("18446744073709551616"),
            Err(NumErrorKind::Range)
        );
        assert_eq!(parse_go_uint64("-1"), Err(NumErrorKind::Syntax));
        assert_eq!(parse_go_uint64("+1"), Err(NumErrorKind::Syntax));
        assert_eq!(parse_go_uint64("0x10"), Ok(16));
    }

    #[test]
    fn go_quote_matches_strconv_quote() {
        assert_eq!(go_quote("bogus"), "\"bogus\"");
        assert_eq!(go_quote("a\"b\\c"), "\"a\\\"b\\\\c\"");
        assert_eq!(go_quote("\n\t\x01\x7f"), "\"\\n\\t\\x01\\x7f\"");
        assert_eq!(go_quote("héllo"), "\"héllo\"");
        assert_eq!(go_quote("\u{85}"), "\"\\u0085\"");
    }

    fn sample() -> FlagSet {
        FlagSet::new(vec![
            FlagSpec::new("flag", FlagKind::Bool, "false", "a bool"),
            FlagSpec::new("port", FlagKind::Int, "35995", "an int"),
            FlagSpec::new("peers", FlagKind::Uint, "60", "a uint"),
            FlagSpec::new("data", FlagKind::String, "", "a string"),
            FlagSpec::new("help", FlagKind::Bool, "false", "show help").with_aliases(&["h"]),
        ])
    }

    #[test]
    fn parse_follows_go_flag_semantics() {
        let fs = sample();
        let p = fs
            .parse(["-flag", "--port", "-1", "-data=/x", "cmd", "--port", "5"])
            .unwrap();
        assert!(p.bool("flag"));
        assert!(p.is_set("flag"));
        assert_eq!(p.int("port"), -1);
        assert_eq!(p.string("data"), "/x");
        assert!(!p.is_set("peers"));
        assert_eq!(p.int("peers"), 60);
        assert_eq!(p.args(), ["cmd", "--port", "5"]);

        // Bool flags never consume the next argument.
        let p = fs.parse(["--flag", "false"]).unwrap();
        assert!(p.bool("flag"));
        assert_eq!(p.args(), ["false"]);

        // `--` terminates, `-` is positional, last value wins, aliases share state.
        let p = fs.parse(["--port=1", "--port=2", "--", "-x"]).unwrap();
        assert_eq!(p.int("port"), 2);
        assert_eq!(p.args(), ["-x"]);
        let p = fs.parse(["-", "x"]).unwrap();
        assert_eq!(p.args(), ["-", "x"]);
        let p = fs.parse(["-h"]).unwrap();
        assert!(p.bool("help") && p.is_set("help") && p.is_set("h"));
    }

    #[test]
    fn parse_errors_render_like_go_flag() {
        let fs = sample();
        let cases: &[(&[&str], &str)] = &[
            (&["--nosuch"], "flag provided but not defined: -nosuch"),
            (&["---x"], "bad flag syntax: ---x"),
            (&["-=x"], "bad flag syntax: -=x"),
            (&["--port"], "flag needs an argument: -port"),
            (
                &["--port="],
                "invalid value \"\" for flag -port: parse error",
            ),
            (
                &["--port", "99999999999999999999"],
                "invalid value \"99999999999999999999\" for flag -port: value out of range",
            ),
            (
                &["--peers", "-1"],
                "invalid value \"-1\" for flag -peers: parse error",
            ),
            (
                &["--flag=yes"],
                "invalid boolean value \"yes\" for -flag: parse error",
            ),
            (
                &["--flag="],
                "invalid boolean value \"\" for -flag: parse error",
            ),
        ];
        for (args, want) in cases {
            let err = fs.parse(args.iter().copied()).unwrap_err();
            assert_eq!(err.to_string(), *want, "{args:?}");
        }
        let no_help = FlagSet::new(vec![FlagSpec::new("x", FlagKind::Bool, "false", "")]);
        assert_eq!(no_help.parse(["-help"]).unwrap_err(), FlagError::Help);
        assert_eq!(no_help.parse(["-h"]).unwrap_err(), FlagError::Help);
    }

    #[test]
    fn uint_values_beyond_int64_read_back_as_zero_like_lookup_int() {
        let fs = sample();
        let p = fs.parse(["--peers", "18446744073709551615"]).unwrap();
        assert_eq!(p.int("peers"), 0);
        let p = fs.parse(["--peers", "3000000000"]).unwrap();
        assert_eq!(p.int("peers"), 3_000_000_000);
    }
}
