//! Zero-regex pure-ASCII byte validators replacing `regex` across `zenon-vm`, `zenon-abi`,
//! and `zenon-wallet` (`docs/ARCHITECTURE_UPGRADE_PLAN.md` §3.3.10).
//!
//! Every validator below is mechanically equivalent to the exact Go / v1 regex it replaces
//! (zero heap allocations, `O(N)` linear scan, `#![forbid(unsafe_code)]`).

#![forbid(unsafe_code)]

/// Maximum byte length of a Pillar or Token name (`constants.PillarNameLengthMax`, `TokenNameLengthMax`).
pub const MAX_NAME_LEN: usize = 40;
/// Maximum byte length of a Token symbol (`constants.TokenSymbolLengthMax`).
pub const MAX_TOKEN_SYMBOL_LEN: usize = 10;
/// Maximum byte length of a Token domain (`constants.TokenDomainLengthMax = 128`).
pub const MAX_DOMAIN_LEN: usize = 128;

/// Exact DFA for `^([a-zA-Z0-9]+[-._]?)*[a-zA-Z0-9]$` (used by both Pillar name and Token name).
///
/// Accepts non-empty ASCII strings containing only `[a-zA-Z0-9-._]` that begin and end with an
/// alphanumeric byte and contain no consecutive separator bytes (`-`, `.`, `_`).
#[must_use]
pub fn matches_alnum_sep_name(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    if !bytes[0].is_ascii_alphanumeric() || !bytes[bytes.len() - 1].is_ascii_alphanumeric() {
        return false;
    }
    let mut prev_sep = false;
    for &b in bytes {
        if b.is_ascii_alphanumeric() {
            prev_sep = false;
        } else if matches!(b, b'-' | b'.' | b'_') {
            if prev_sep {
                return false;
            }
            prev_sep = true;
        } else {
            return false;
        }
    }
    true
}

/// Validator #1 — Pillar name: `1..=40` bytes matching `\A([a-zA-Z0-9]+[-._]?)*[a-zA-Z0-9]\z`.
#[inline]
#[must_use]
pub fn is_valid_pillar_name(s: &str) -> bool {
    !s.is_empty() && s.len() <= MAX_NAME_LEN && matches_alnum_sep_name(s)
}

/// Validator #2 — Token name: `1..=40` bytes matching `^([a-zA-Z0-9]+[-._]?)*[a-zA-Z0-9]$`.
#[inline]
#[must_use]
pub fn is_valid_token_name(s: &str) -> bool {
    !s.is_empty() && s.len() <= MAX_NAME_LEN && matches_alnum_sep_name(s)
}

/// Validator #3a — Token symbol syntax: `1..=10` bytes matching `^[A-Z0-9]+$`.
#[inline]
#[must_use]
pub fn is_valid_token_symbol(s: &str) -> bool {
    let bytes = s.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= MAX_TOKEN_SYMBOL_LEN
        && bytes
            .iter()
            .all(|&b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

/// Returns `true` if `s` is a protocol-reserved token symbol (`"ZNN"` or `"QSR"`).
#[inline]
#[must_use]
pub fn is_reserved_token_symbol(s: &str) -> bool {
    s == "ZNN" || s == "QSR"
}

/// Validator #3b — User-issuable token symbol: valid syntax AND not reserved (`ZNN`/`QSR`).
#[inline]
#[must_use]
pub fn is_issuable_token_symbol(s: &str) -> bool {
    is_valid_token_symbol(s) && !is_reserved_token_symbol(s)
}

/// Exact DFA for Go `token.go` domain regex:
/// `^([A-Za-z0-9][A-Za-z0-9-]{0,61}[A-Za-z0-9]\.)+[A-Za-z]{2,}$`.
///
/// Note: every label before the final TLD must be `2..=63` ASCII `[A-Za-z0-9-]` starting and
/// ending with alphanumeric; final TLD must be `>= 2` ASCII letters (`[A-Za-z]`).
#[must_use]
pub fn matches_token_domain_pattern(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() || !s.is_ascii() {
        return false;
    }
    let mut parts = s.split('.');
    let mut label_count = 0usize;
    let mut prev_label: Option<&str> = None;

    for part in &mut parts {
        if let Some(lbl) = prev_label {
            let lb = lbl.as_bytes();
            if lb.len() < 2 || lb.len() > 63 {
                return false;
            }
            if !lb[0].is_ascii_alphanumeric() || !lb[lb.len() - 1].is_ascii_alphanumeric() {
                return false;
            }
            if !lb.iter().all(|&b| b.is_ascii_alphanumeric() || b == b'-') {
                return false;
            }
            label_count += 1;
        }
        prev_label = Some(part);
    }

    if label_count == 0 {
        return false;
    }
    let tld = prev_label.expect("non-empty split has final TLD");
    tld.len() >= 2 && tld.bytes().all(|b| b.is_ascii_alphabetic())
}

/// Validator #4 — Token domain: empty string `""` (exempted by Go `token.go:46`) OR `<= 128`
/// bytes (`constants.TokenDomainLengthMax`) matching [`matches_token_domain_pattern`].
#[inline]
#[must_use]
pub fn is_valid_token_domain(s: &str) -> bool {
    s.is_empty() || (s.len() <= MAX_DOMAIN_LEN && matches_token_domain_pattern(s))
}

/// Validator #5 — Accelerator project URL: exact DFA for Go `accelerator.go` regex
/// `^([Hh][Tt][Tt][Pp][Ss]?://)?[a-zA-Z0-9]{2,60}\.[a-zA-Z]{1,6}([-a-zA-Z0-9()@:%_+.~#?&/=]{0,100})$`.
#[must_use]
pub fn is_valid_project_url(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut pos = 0usize;

    // Optional case-insensitive `http://` or `https://` prefix.
    if bytes.len() >= 7 && bytes[..4].eq_ignore_ascii_case(b"http") {
        if bytes.get(4..7) == Some(b"://") {
            pos = 7;
        } else if bytes.get(4).is_some_and(|&b| b == b's' || b == b'S')
            && bytes.get(5..8) == Some(b"://")
        {
            pos = 8;
        }
    }

    // Host: `[a-zA-Z0-9]{2,60}`
    let host_start = pos;
    while let Some(&b) = bytes.get(pos) {
        if b.is_ascii_alphanumeric() {
            pos += 1;
        } else {
            break;
        }
    }
    let host_len = pos - host_start;
    if !(2..=60).contains(&host_len) {
        return false;
    }

    // Literal `.`
    if bytes.get(pos) != Some(&b'.') {
        return false;
    }
    pos += 1;

    // TLD: `[a-zA-Z]{1,6}` followed by suffix `[-a-zA-Z0-9()@:%_+.~#?&/=]{0,100}`.
    // Because the suffix alphabet ALSO contains ASCII letters, any run of `k >= 1` ASCII
    // letters matches iff we can take `tld_len in 1..=6.min(k)` such that the remaining
    // suffix length is `<= 100` (greedily maximizing `tld_len = k.min(6)` minimizes suffix len!).
    let tld_start = pos;
    let mut tld_len = 0usize;
    while tld_len < 6 && bytes.get(pos).is_some_and(u8::is_ascii_alphabetic) {
        pos += 1;
        tld_len += 1;
    }
    if tld_len == 0 {
        return false;
    }

    let suffix = &bytes[pos..];
    if suffix.len() > 100 {
        return false;
    }
    let _ = tld_start;
    suffix.iter().all(|&b| {
        b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'('
                    | b')'
                    | b'@'
                    | b':'
                    | b'%'
                    | b'_'
                    | b'+'
                    | b'.'
                    | b'~'
                    | b'#'
                    | b'?'
                    | b'&'
                    | b'/'
                    | b'='
            )
    })
}

/// Validator #6a — Wallet SLIP-0010 hardened derivation path: exact match for `^m(/[0-9]+')+$`.
#[must_use]
pub fn is_valid_derivation_path(s: &str) -> bool {
    let Some(rest) = s.strip_prefix("m/") else {
        return false;
    };
    if rest.is_empty() {
        return false;
    }
    for segment in rest.split('/') {
        let Some(digits) = segment.strip_suffix('\'') else {
            return false;
        };
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
    }
    true
}

/// Validator #6b — Canonical Zenon BIP-44 account path: exact prefix `m/44'/73404'/`, followed
/// by canonical decimal `u32` (`0` or `[1-9][0-9]*`), followed by `'`.
#[must_use]
pub fn parse_zenon_bip44_account_path(s: &str) -> Option<u32> {
    let rest = s.strip_prefix("m/44'/73404'/")?.strip_suffix('\'')?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if rest.len() > 1 && rest.starts_with('0') {
        return None;
    }
    rest.parse::<u32>().ok()
}

/// Validator #7a — ABI base type lexer matching `([a-zA-Z]+)([0-9]+)?` (first ASCII alpha run
/// plus optional immediately following ASCII digit run, matching Go `vm/abi/type.go`).
#[must_use]
pub fn parse_abi_type_token(s: &str) -> Option<(&str, Option<&str>)> {
    let bytes = s.as_bytes();
    let alpha_start = bytes.iter().position(u8::is_ascii_alphabetic)?;
    let mut alpha_end = alpha_start + 1;
    while bytes.get(alpha_end).is_some_and(u8::is_ascii_alphabetic) {
        alpha_end += 1;
    }
    let mut digit_end = alpha_end;
    while bytes.get(digit_end).is_some_and(u8::is_ascii_digit) {
        digit_end += 1;
    }
    let name = &s[alpha_start..alpha_end];
    let size = if digit_end > alpha_end {
        Some(&s[alpha_end..digit_end])
    } else {
        None
    };
    Some((name, size))
}

/// Validator #7b — ABI array suffix lexer matching `^\[([0-9]*)\]$` (returns inner digits slice).
#[must_use]
pub fn parse_abi_array_cell(s: &str) -> Option<&str> {
    let inner = s.strip_prefix('[')?.strip_suffix(']')?;
    if inner.bytes().all(|b| b.is_ascii_digit()) {
        Some(inner)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pillar_and_token_name_validators() {
        assert!(is_valid_pillar_name("a"));
        assert!(is_valid_pillar_name("Pillar-1.foo_bar"));
        assert!(is_valid_token_name("MyToken-2026"));
        assert!(!is_valid_pillar_name(""));
        assert!(!is_valid_pillar_name("-abc"));
        assert!(!is_valid_pillar_name("abc-"));
        assert!(!is_valid_pillar_name("a..b"));
        assert!(!is_valid_pillar_name("a._b"));
        assert!(!is_valid_token_name("has space"));
        assert!(!is_valid_pillar_name(&"a".repeat(41)));
        assert!(is_valid_pillar_name(&"a".repeat(40)));
    }

    #[test]
    fn token_symbol_and_domain_validators() {
        assert!(is_valid_token_symbol("ZNN"));
        assert!(is_reserved_token_symbol("ZNN"));
        assert!(is_reserved_token_symbol("QSR"));
        assert!(!is_issuable_token_symbol("ZNN"));
        assert!(!is_issuable_token_symbol("QSR"));
        assert!(is_issuable_token_symbol("ABC123"));
        assert!(!is_valid_token_symbol("abc"));
        assert!(!is_valid_token_symbol(""));
        assert!(!is_valid_token_symbol("ABCDEFGHIJK"));

        // Go token.go:46 exempts empty domain `""`, while raw pattern regex does not match `""`.
        assert!(is_valid_token_domain(""));
        assert!(!matches_token_domain_pattern(""));
        assert!(is_valid_token_domain("zenon.network"));
        assert!(is_valid_token_domain("sub-1.zenon-hq.org"));
        // Exact MAX_DOMAIN_LEN = 128 boundary (Go constants.TokenDomainLengthMax).
        let d128 = format!("{}.{}.com", "a".repeat(61), "b".repeat(62));
        assert_eq!(d128.len(), 128);
        assert!(is_valid_token_domain(&d128));
        let d129 = format!("{}.{}.com", "a".repeat(62), "b".repeat(62));
        assert_eq!(d129.len(), 129);
        assert!(matches_token_domain_pattern(&d129));
        assert!(!is_valid_token_domain(&d129));
        let d200 = format!(
            "{}.{}.{}.{}.com",
            "a".repeat(50),
            "b".repeat(50),
            "c".repeat(50),
            "d".repeat(43)
        );
        assert_eq!(d200.len(), 200);
        assert!(matches_token_domain_pattern(&d200));
        assert!(!is_valid_token_domain(&d200));
        // Single-char label rejected by Go regex `[A-Za-z0-9][A-Za-z0-9-]{0,61}[A-Za-z0-9]`!
        assert!(!is_valid_token_domain("a.com"));
        assert!(!is_valid_token_domain("-bad.com"));
        assert!(!is_valid_token_domain("bad-.com"));
        assert!(!is_valid_token_domain("nodot"));
        assert!(!is_valid_token_domain("zenon.c"));
        assert!(!is_valid_token_domain("zenon.123"));
    }

    #[test]
    fn project_url_derivation_and_abi_validators() {
        assert!(is_valid_project_url("https://zenon.network/path?a=1&b=2"));
        assert!(is_valid_project_url("HTTP://example.org"));
        assert!(is_valid_project_url("zenon.org/foo"));
        assert!(!is_valid_project_url("a.com")); // host < 2 chars
        assert!(!is_valid_project_url("https://bad-host.com")); // hyphen disallowed in host
        assert!(!is_valid_project_url("https://zenon.network/bad space"));
        assert!(!is_valid_project_url(&format!(
            "https://zenon.org/{}",
            "a".repeat(100)
        )));
        assert!(is_valid_project_url(&format!(
            "https://zenon.org/{}",
            "a".repeat(99)
        )));

        assert!(is_valid_derivation_path("m/44'/73404'/0'"));
        assert!(is_valid_derivation_path("m/0'"));
        assert!(!is_valid_derivation_path("m/44/73404'/0'"));
        assert!(!is_valid_derivation_path("m/"));
        assert_eq!(parse_zenon_bip44_account_path("m/44'/73404'/0'"), Some(0));
        assert_eq!(parse_zenon_bip44_account_path("m/44'/73404'/42'"), Some(42));
        assert_eq!(parse_zenon_bip44_account_path("m/44'/73404'/01'"), None);
        assert_eq!(parse_zenon_bip44_account_path("m/44'/73404'/0"), None);

        assert_eq!(parse_abi_type_token("uint256"), Some(("uint", Some("256"))));
        assert_eq!(parse_abi_type_token("address"), Some(("address", None)));
        assert_eq!(
            parse_abi_type_token("tokenStandard"),
            Some(("tokenStandard", None))
        );
        assert_eq!(parse_abi_type_token("123"), None);
        assert_eq!(parse_abi_array_cell("[]"), Some(""));
        assert_eq!(parse_abi_array_cell("[32]"), Some("32"));
        assert_eq!(parse_abi_array_cell("[a]"), None);
        assert_eq!(parse_abi_array_cell("32]"), None);
    }
}
