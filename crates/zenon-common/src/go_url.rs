//! The URL of a server as Go's `net/url` (Go 1.26) reads and writes it.

use std::net::{Ipv4Addr, Ipv6Addr};

use crate::go_fmt::{go_quote, go_quote_bytes};

/// An absolute URL. Escapes that need not be there, or that are missing, are kept or added as
/// Go does when it writes the URL again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GoUrl {
    /// In lower case, and empty if there is none.
    pub scheme: String,
    /// `name:password` without its escapes, if there is an `@`.
    pub credentials: Option<Vec<u8>>,
    /// With the port, if any.
    pub host: String,
    /// `http:this` instead of `http://…`.
    opaque: String,
    /// `http:/path`: not even an empty host.
    no_host: bool,
    /// Escaped, like everything below.
    shown_host: String,
    path: String,
    query: Option<String>,
    fragment: String,
}

/// The part of a URL that a byte is in, as far as the rules differ.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    Path,
    Fragment,
    Host,
    /// The end of an IPv6 address, from its `%25`.
    Zone,
    User,
}

impl Part {
    /// Whether `byte` stands for itself (`shouldEscape`).
    fn is_plain(self, byte: u8) -> bool {
        let signs: &[u8] = match self {
            Self::Path => b"$&+,-./:;=@_~",
            Self::Fragment => b"!$&()*+,-./:;=?@_~",
            Self::Host | Self::Zone => b"!\"$&'()*+,-.:;<=>[]_~",
            Self::User => b"$&+,-.;=_~",
        };
        byte.is_ascii_alphanumeric() || signs.contains(&byte)
    }
}

impl GoUrl {
    /// `url.Parse`. The error is the reason alone: in Go the URL comes before it, which can hold a
    /// password.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let (raw, fragment) = raw.split_once('#').unwrap_or((raw, ""));
        if raw.bytes().any(|byte| byte < b' ' || byte == 0x7f) {
            return Err("net/url: invalid control character in URL".into());
        }
        let (scheme, rest) = split_scheme(raw)?;
        let (rest, query) = match rest.split_once('?') {
            Some((rest, query)) => (rest, Some(query.to_owned())),
            None => (rest, None),
        };
        let mut url = Self {
            scheme: scheme.to_ascii_lowercase(),
            credentials: None,
            host: String::new(),
            opaque: String::new(),
            no_host: false,
            shown_host: String::new(),
            path: String::new(),
            query,
            fragment: String::new(),
        };
        let mut path = rest;
        if !rest.starts_with('/') {
            if !scheme.is_empty() {
                rest.clone_into(&mut url.opaque);
                return url.with_fragment(fragment);
            }
            if rest
                .split('/')
                .next()
                .is_some_and(|name| name.contains(':'))
            {
                return Err("first path segment in URL cannot contain colon".into());
            }
        } else if let Some(rest) = rest
            .strip_prefix("//")
            .filter(|rest| !scheme.is_empty() || !rest.starts_with('/'))
        {
            let (authority, rest) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
            let host = match authority.rsplit_once('@') {
                Some((user, host)) => {
                    let host = parse_host(&url.scheme, host)?;
                    url.credentials = Some(parse_user(user)?);
                    host
                }
                None => parse_host(&url.scheme, authority)?,
            };
            url.shown_host = escape(&host, Part::Host);
            url.host = String::from_utf8_lossy(&host).into_owned();
            path = rest;
        } else {
            url.no_host = !scheme.is_empty();
        }
        url.path = escape_again(path, Part::Path)?;
        url.with_fragment(fragment)
    }

    fn with_fragment(mut self, fragment: &str) -> Result<Self, String> {
        self.fragment = escape_again(fragment, Part::Fragment)?;
        Ok(self)
    }

    /// `URL.String`, without the name and the password in it.
    #[must_use]
    pub fn without_credentials(&self) -> String {
        let mut text = self.scheme.clone();
        if !text.is_empty() {
            text = text + ":" + &self.opaque;
        }
        if self.opaque.is_empty() {
            let has_more = !self.scheme.is_empty() && !self.path.is_empty();
            if !self.no_host && (has_more || !self.host.is_empty()) {
                text.push_str("//");
            }
            text = text + &self.shown_host + &self.path;
        }
        if let Some(query) = &self.query {
            text = text + "?" + query;
        }
        if !self.fragment.is_empty() {
            text = text + "#" + &self.fragment;
        }
        text
    }

    /// `URL.RequestURI`: what an HTTP request asks for.
    #[must_use]
    pub fn request_uri(&self) -> String {
        let path = match (self.opaque.as_str(), self.path.as_str()) {
            ("", "") => "/",
            ("", path) | (path, _) => path,
        };
        match &self.query {
            Some(query) => format!("{path}?{query}"),
            None => path.to_owned(),
        }
    }

    /// What an HTTP request of Go says of the host: nothing of an empty port, nor of the zone of an
    /// IPv6 address.
    #[must_use]
    pub fn host_header(&self) -> String {
        let host = self.host.strip_suffix(':').unwrap_or(&self.host);
        let address = host.rfind(']').map(|end| host.split_at(end));
        match address.and_then(|(address, rest)| Some((address.rsplit_once('%')?.0, rest))) {
            Some((address, rest)) if host.starts_with('[') => format!("{address}{rest}"),
            _ => host.to_owned(),
        }
    }

    /// `URL.Hostname` and `URL.Port`: the host without the brackets of an IPv6 address, and the
    /// port or nothing.
    #[must_use]
    pub fn host_and_port(&self) -> (&str, &str) {
        let (host, port) = match self.host.rsplit_once(':') {
            Some((host, port)) if port.bytes().all(|b| b.is_ascii_digit()) => (host, port),
            _ => (self.host.as_str(), ""),
        };
        let address = host.strip_prefix('[').and_then(|h| h.strip_suffix(']'));
        (address.unwrap_or(host), port)
    }
}

/// `getScheme`: a `:` after a byte that no scheme can hold does not end one.
fn split_scheme(raw: &str) -> Result<(&str, &str), String> {
    for (i, byte) in raw.bytes().enumerate() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' => {}
            b'0'..=b'9' | b'+' | b'-' | b'.' if i > 0 => {}
            b':' if i == 0 => return Err("missing protocol scheme".into()),
            b':' => return Ok((&raw[..i], &raw[i + 1..])),
            _ => break,
        }
    }
    Ok(("", raw))
}

/// `validUserinfo` and what follows it in `parseAuthority`.
fn parse_user(user: &str) -> Result<Vec<u8>, String> {
    let valid = |b: u8| b.is_ascii_alphanumeric() || b"-._:~!$&'()*+,;=%@".contains(&b);
    if !user.bytes().all(valid) {
        return Err("net/url: invalid userinfo".into());
    }
    let (name, password) = user.split_once(':').unwrap_or((user, ""));
    let mut credentials = unescape(name, Part::User)?;
    credentials.push(b':');
    credentials.extend(unescape(password, Part::User)?);
    Ok(credentials)
}

fn parse_host(scheme: &str, host: &str) -> Result<Vec<u8>, String> {
    let check_port = |port: &str| match port.strip_prefix(':') {
        None if port.is_empty() => Ok(()),
        Some(digits) if digits.bytes().all(|b| b.is_ascii_digit()) => Ok(()),
        _ => Err(format!("invalid port {} after host", go_quote(port))),
    };
    match host.rfind('[') {
        None => {
            // `http://::1` is a mistake, while others read the last number as the port.
            let port = match scheme {
                "http" | "https" => host.find(':'),
                _ => host.rfind(':'),
            };
            check_port(&host[port.unwrap_or(host.len())..])?;
            unescape(host, Part::Host)
        }
        Some(0) => {
            let end = host.rfind(']').ok_or("missing ']' in host")?;
            let (name, port) = (&host[1..end], &host[end + 1..]);
            check_port(port)?;
            let (address, zone) = name.split_at(name.find("%25").unwrap_or(name.len()));
            let mut name = unescape(address, Part::Host)?;
            let is = |parse: fn(&str) -> bool| str::from_utf8(&name).is_ok_and(parse);
            if is(|name| name.parse::<Ipv4Addr>().is_ok()) && zone.is_empty() {
                return Err("invalid IP-literal".into());
            }
            let is_ipv6 = is(|name| name.parse::<Ipv6Addr>().is_ok());
            name.extend(unescape(zone, Part::Zone)?);
            // Go says which of its rules the address breaks.
            if !is_ipv6 || zone == "%25" {
                let name = go_quote_bytes(&name);
                return Err(format!(
                    "invalid host: ParseAddr({name}): unable to parse IP"
                ));
            }
            Ok([b"[", name.as_slice(), b"]", port.as_bytes()].concat())
        }
        Some(_) => Err("invalid IP-literal".into()),
    }
}

/// `unescape`.
fn unescape(text: &str, part: Part) -> Result<Vec<u8>, String> {
    let in_host = matches!(part, Part::Host | Part::Zone);
    let mut plain = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((&byte, after)) = rest.split_first() {
        if byte != b'%' {
            if in_host && byte.is_ascii() && !part.is_plain(byte) {
                let byte = go_quote_bytes(&[byte]);
                return Err(format!("invalid character {byte} in host name"));
            }
            plain.push(byte);
            rest = after;
            continue;
        }
        let escape = &rest[..rest.len().min(3)];
        let digit = |i: usize| escape.get(i).and_then(|&b| char::from(b).to_digit(16));
        let value = digit(1)
            .zip(digit(2))
            .map(|(high, low)| (high << 4 | low) as u8);
        let allowed = |value: u8| match part {
            // Only for what is no ASCII, and for the sign that starts a zone.
            Part::Host => value >= 0x80 || value == b'%',
            Part::Zone => value == b'%' || value == b' ' || part.is_plain(value),
            _ => true,
        };
        let Some(value) = value.filter(|&value| allowed(value)) else {
            return Err(format!("invalid URL escape {}", go_quote_bytes(escape)));
        };
        plain.push(value);
        rest = &rest[3..];
    }
    Ok(plain)
}

/// `escape`.
fn escape(plain: &[u8], part: Part) -> String {
    let escaped = plain.iter().map(|&byte| match part.is_plain(byte) {
        true => char::from(byte).to_string(),
        false => format!("%{byte:02X}"),
    });
    escaped.collect()
}

/// What `URL.EscapedPath` and `URL.EscapedFragment` make of a part of a parsed URL: they leave it
/// alone if it is valid, and otherwise escape it anew.
fn escape_again(text: &str, part: Part) -> Result<String, String> {
    let plain = unescape(text, part)?;
    let valid = |b: u8| part.is_plain(b) || b"!$&'()*+,;=:@[]%".contains(&b);
    Ok(match text.bytes().all(valid) {
        true => text.to_owned(),
        false => escape(&plain, part),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What Go 1.26 says about each of them. `zenon-app` compares many more.
    #[test]
    fn a_url_is_read_and_written_like_in_go() {
        for (raw, shown, request, host, port) in [
            ("HTTP://H", "http://H", "/", "H", ""),
            ("wss://h:1/x?y#z", "wss://h:1/x?y#z", "/x?y", "h", "1"),
            ("http://h/a b", "http://h/a%20b", "/a%20b", "h", ""),
            ("http://h/a%2Fb", "http://h/a%2Fb", "/a%2Fb", "h", ""),
            ("http://[::1]:1", "http://[::1]:1", "/", "::1", "1"),
            ("http:x:1", "http:x:1", "x:1", "", ""),
        ] {
            let url = GoUrl::parse(raw).unwrap();
            assert_eq!(url.without_credentials(), shown);
            assert_eq!(url.request_uri(), request);
            assert_eq!(url.host_and_port(), (host, port));
            assert_eq!(url.credentials, None);
        }
        let url = GoUrl::parse("http://u%40v:p%3aq@h").unwrap();
        assert_eq!(url.credentials.as_deref(), Some(&b"u@v:p:q"[..]));
        assert_eq!(url.without_credentials(), "http://h");
        for (raw, reason) in [
            (
                "127.0.0.1:1",
                "first path segment in URL cannot contain colon",
            ),
            ("http://h:x", "invalid port \":x\" after host"),
            ("http://h/%zz", "invalid URL escape \"%zz\""),
            ("http://u:p q@h", "net/url: invalid userinfo"),
        ] {
            assert_eq!(GoUrl::parse(raw).unwrap_err(), reason);
        }
    }
}
