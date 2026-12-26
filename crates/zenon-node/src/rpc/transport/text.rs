//! Text as Go reads it from bytes that need not be UTF-8.

/// `bytes` as Go compares, folds and prints them: every byte that is not part of a character
/// counts as one U+FFFD, also where several begin a character that never ends.
pub(crate) fn text_of(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        text.push_str(chunk.valid());
        text.extend(chunk.invalid().iter().map(|_| char::REPLACEMENT_CHARACTER));
    }
    text
}

/// Go `bytes.TrimSpace` and `strings.TrimSpace`: cuts the white space of Unicode off both ends and
/// keeps every other byte.
pub(crate) fn trim_space(mut raw: &[u8]) -> &[u8] {
    let space = |part: &[u8]| std::str::from_utf8(part).is_ok_and(|text| text.trim().is_empty());
    // No white space character is longer than three bytes.
    let widths = |raw: &[u8], edge: u8| match edge.is_ascii() {
        true => 1..=1,
        false => 2..=raw.len().min(3),
    };
    while let [first, ..] = *raw {
        let Some(width) = widths(raw, first).find(|width| space(&raw[..*width])) else {
            break;
        };
        raw = &raw[width..];
    }
    while let [.., last] = *raw {
        let Some(width) = widths(raw, last).find(|width| space(&raw[raw.len() - width..])) else {
            break;
        };
        raw = &raw[..raw.len() - width];
    }
    raw
}

/// Go `bytes.Cut`: what is before and after the first `sep`, if there is one.
pub(crate) fn cut(raw: &[u8], sep: u8) -> Option<(&[u8], &[u8])> {
    let at = raw.iter().position(|&b| b == sep)?;
    Some((&raw[..at], &raw[at + 1..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_byte_that_is_not_text_counts() {
        for (bytes, text) in [
            (&b"abc"[..], "abc"),
            (
                "\u{e9}\u{fffd}\u{10000}".as_bytes(),
                "\u{e9}\u{fffd}\u{10000}",
            ),
            (b"a\xffb", "a\u{fffd}b"),
            // The beginning of a longer character, cut off or not.
            (b"\xe0\xa0", "\u{fffd}\u{fffd}"),
            (b"\xf0\x90\x80.", "\u{fffd}\u{fffd}\u{fffd}."),
            (b"\xf0\x90\x80\x80", "\u{10000}"),
            // A surrogate, and a character that is longer than it has to be.
            (b"\xed\xa0\x80", "\u{fffd}\u{fffd}\u{fffd}"),
            (b"\xc0\xaf", "\u{fffd}\u{fffd}"),
        ] {
            assert_eq!(text_of(bytes), text, "{bytes:x?}");
        }
    }

    #[test]
    fn trimming_follows_unicode() {
        for (raw, trimmed) in [
            ("", ""),
            (" \t\r\n\u{b}\u{c}", ""),
            ("\u{85}\u{a0}\u{1680}\u{2003}\u{2028}\u{3000}", ""),
            ("\u{a0} {} \u{2029}", "{}"),
            ("\u{feff}{}", "\u{feff}{}"),
            ("\u{200b}", "\u{200b}"),
        ] {
            assert_eq!(trim_space(raw.as_bytes()), trimmed.as_bytes(), "{raw:?}");
        }
        // Not UTF-8, though the bytes end like white space.
        assert_eq!(trim_space(b" \xa0 "), b"\xa0");
        assert_eq!(trim_space(b"\x80\x83"), b"\x80\x83");
        assert_eq!(trim_space(b"\xc2\xa0\xff\xc2\xa0"), b"\xff");
    }
}
