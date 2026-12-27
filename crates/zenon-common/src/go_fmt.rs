//! Go text functions that show up in go-zenon-v1 results and error messages.

use std::fmt::{Display, LowerExp};
use std::io;
use std::path::Path;
use std::time::Duration;

use crate::go_is_print::RUNS;

/// Go `%q` of a string (`strconv.Quote`).
#[must_use]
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
            c if is_print(c) => out.push(c),
            c => {
                let v = c as u32;
                out.push_str(&match v {
                    0..=0x7f => format!("\\x{v:02x}"),
                    0x80..=0xffff => format!("\\u{v:04x}"),
                    _ => format!("\\U{v:08x}"),
                });
            }
        }
    }
    out.push('"');
    out
}

/// Go `%#U` of a character: `U+007A 'z'`.
#[must_use]
pub fn go_code_point(c: char) -> String {
    let number = format!("U+{:04X}", u32::from(c));
    if is_print(c) {
        format!("{number} '{c}'")
    } else {
        number
    }
}

/// `strconv.IsPrint` with the Unicode version of Go 1.26: letters, marks, numbers, punctuation,
/// symbols and the ASCII space.
fn is_print(c: char) -> bool {
    let mut left = u32::from(c);
    for (i, &run) in RUNS.iter().enumerate() {
        if left < run {
            return i % 2 == 1;
        }
        left -= run;
    }
    false
}

/// Maps each Unicode scalar value with 1:1 simple lowercase matching Go `strings.ToLower`
/// (`strings.Map(unicode.ToLower, s)`): `U+0130` (`İ`) -> `'i'`, `U+03A3` (`Σ`) -> `'σ'` everywhere,
/// and never expands a scalar into multiple code points.
pub fn go_strings_to_lower(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_ascii() {
            out.push(c.to_ascii_lowercase());
        } else if c == '\u{0130}' {
            out.push('i');
        } else {
            let mut lower = c.to_lowercase();
            let first = lower.next().unwrap_or(c);
            out.push(if lower.next().is_some() { c } else { first });
        }
    }
    out
}

/// Go `bytes.TrimSpace` and `strings.TrimSpace`. Bytes that are no valid UTF-8 are no space, and
/// do not keep a space next to them from being one.
#[must_use]
pub fn go_trim_space(mut text: &[u8]) -> &[u8] {
    // No space is longer than three bytes.
    let is_space = |bytes: &[u8]| {
        str::from_utf8(bytes).is_ok_and(|bytes| bytes.chars().all(char::is_whitespace))
    };
    while let Some((_, rest)) = (1..=3)
        .filter_map(|len| text.split_at_checked(len))
        .find(|(space, _)| is_space(space))
    {
        text = rest;
    }
    while let Some((rest, _)) = (1..=3)
        .filter_map(|len| text.split_at_checked(text.len().checked_sub(len)?))
        .find(|(_, space)| is_space(space))
    {
        text = rest;
    }
    text
}

/// A float with the fewest digits that name it (`strconv.FormatFloat(f, 'g', -1, bits)`).
#[must_use]
pub fn go_float<F: Display + LowerExp>(f: F) -> String {
    let scientific = format!("{f:e}");
    let Some((digits, exponent)) = scientific.split_once('e') else {
        return match scientific.as_str() {
            "inf" => "+Inf".into(),
            "-inf" => "-Inf".into(),
            other => other.into(),
        };
    };
    let exponent: i32 = exponent.parse().expect("an exponent is a number");
    if (-4..6).contains(&exponent) {
        return f.to_string();
    }
    let sign = if exponent < 0 { '-' } else { '+' };
    format!("{digits}e{sign}{:02}", exponent.unsigned_abs())
}

/// Go's `time.Duration.String`: `0s`, `1.5ms`, `1m0s`.
#[must_use]
pub fn go_duration(d: Duration) -> String {
    let decimal = |whole: u64, fraction: u32, digits: usize| {
        let text = format!("{whole}.{fraction:0digits$}");
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    };
    let (secs, nanos) = (d.as_secs(), d.subsec_nanos());
    if secs == 0 {
        return match nanos {
            0 => "0s".into(),
            1..1_000 => format!("{nanos}ns"),
            1_000..1_000_000 => decimal(u64::from(nanos / 1_000), nanos % 1_000, 3) + "\u{b5}s",
            _ => decimal(u64::from(nanos / 1_000_000), nanos % 1_000_000, 6) + "ms",
        };
    }
    let seconds = decimal(secs % 60, nanos, 9) + "s";
    match (secs / 3_600, secs / 60 % 60) {
        (0, 0) => seconds,
        (0, minutes) => format!("{minutes}m{seconds}"),
        (hours, minutes) => format!("{hours}h{minutes}m{seconds}"),
    }
}

/// The text of Go's `*fs.PathError`, e.g. `open /x: no such file or directory`.
#[must_use]
pub fn go_path_error(op: &str, path: &Path, err: &io::Error) -> String {
    format!("{op} {}: {}", path.display(), go_error_reason(err))
}

/// Go's text for an error of the operating system, without the operation and the path.
pub(crate) fn go_error_reason(err: &io::Error) -> String {
    let reason = err.to_string();
    // Rust appends the errno to the system message.
    match (err.raw_os_error(), reason.rfind(" (os error ")) {
        // Both take it from `FormatMessage`.
        (Some(_), Some(end)) if cfg!(windows) => reason[..end].to_owned(),
        // Go has its own table, which is in lower case.
        (Some(_), Some(end)) => reason[..end].to_lowercase(),
        _ => reason,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `syscall.Errno.Error`.
    #[test]
    fn errors_of_the_system_are_worded_like_in_go() {
        let missing = go_error_reason(&io::Error::from_raw_os_error(2));
        let denied = go_error_reason(&io::Error::from_raw_os_error(if cfg!(windows) {
            5
        } else {
            13
        }));
        if cfg!(windows) {
            assert_eq!(missing, "The system cannot find the file specified.");
            assert_eq!(denied, "Access is denied.");
        } else {
            assert_eq!(missing, "no such file or directory");
            assert_eq!(denied, "permission denied");
        }
        let ours = io::Error::other("Not from the system");
        assert_eq!(go_error_reason(&ours), "Not from the system");
    }

    #[test]
    fn go_quote_matches_strconv_quote() {
        assert_eq!(go_quote("bogus"), "\"bogus\"");
        assert_eq!(go_quote("it's a\"b\\c"), "\"it's a\\\"b\\\\c\"");
        assert_eq!(go_quote("\n\t\x01\x7f"), "\"\\n\\t\\x01\\x7f\"");
        assert_eq!(go_quote("h\u{e9}llo"), "\"h\u{e9}llo\"");
        assert_eq!(
            go_quote("\u{85}\u{a0}\u{ad}\u{2028}\u{301}\u{fffd}\u{1f600}\u{e0001}"),
            "\"\\u0085\\u00a0\\u00ad\\u2028\u{301}\u{fffd}\u{1f600}\\U000e0001\""
        );
    }

    /// `trimSpaceTests` of Go 1.26 `strings`, and spaces next to bytes that are no valid UTF-8.
    #[test]
    fn go_trim_space_matches_go() {
        let space = "\t\u{b}\r\u{c}\n\u{85}\u{a0}\u{2000}\u{3000}";
        for (text, trimmed) in [
            ("", ""),
            ("abc", "abc"),
            (&format!("{space}abc{space}"), "abc"),
            (" ", ""),
            (" \t\r\n \t\t\r\r\n\n ", ""),
            (" \t\r\n x\t\t\r\r\n\n ", "x"),
            (" \u{2000}\t\r\n x\t\t\r\r\ny\n \u{3000}", "x\t\t\r\r\ny"),
            ("1 \t\r\n2", "1 \t\r\n2"),
            (" x\u{430}\u{430}x ", "x\u{430}\u{430}x"),
            ("x \u{306}", "x \u{306}"),
        ] {
            assert_eq!(go_trim_space(text.as_bytes()), trimmed.as_bytes());
        }
        for (text, trimmed) in [
            (&b" x\x80"[..], &b"x\x80"[..]),
            (b" x\xc0", b"x\xc0"),
            (b"x \xc0\xc0 ", b"x \xc0\xc0"),
            (b"x \xc0", b"x \xc0"),
            (b"x \xc0 ", b"x \xc0"),
            (b"x \xc0\xc0 \xe2\x80\x80", b"x \xc0\xc0"),
            (b"\xc2\xa0\x85x\xe3\xe3\x80\x80", b"\x85x\xe3"),
        ] {
            assert_eq!(go_trim_space(text), trimmed);
        }
    }

    #[test]
    fn is_print_matches_go_for_every_code_point() {
        let bitmap: Vec<u8> = (0..=u32::from(char::MAX))
            .map(|c| char::from_u32(c).is_some_and(is_print).into())
            .collect();
        assert_eq!(
            crate::encoding::hex::encode_hex(&crate::crypto::sha3_256(&bitmap)),
            crate::go_is_print::DIGEST
        );
    }

    /// Windows has other words for it.
    #[cfg(unix)]
    #[test]
    fn go_path_error_matches_fs_path_error() {
        let path = Path::new("/does/not/exist");
        let err = std::fs::read(path).unwrap_err();
        assert_eq!(
            go_path_error("open", path, &err),
            "open /does/not/exist: no such file or directory"
        );
    }
}
