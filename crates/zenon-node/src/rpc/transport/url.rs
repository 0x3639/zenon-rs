//! `http://` / `ws://` endpoint URL parser (scheme, optional userinfo, host or bracketed IPv6
//! literal, port, path and query) without IDNA tables, and the Go string helpers that the servers
//! compare hosts and headers with.

use std::fmt;

/// Supported URL schemes. `https`/`wss` parse but cannot be dialed (no TLS in this stack).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scheme {
    Http,
    Https,
    Ws,
    Wss,
}

impl Scheme {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
            Self::Ws => "ws",
            Self::Wss => "wss",
        }
    }

    #[must_use]
    pub const fn default_port(self) -> u16 {
        match self {
            Self::Http | Self::Ws => 80,
            Self::Https | Self::Wss => 443,
        }
    }
}

/// URL parse error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrlError(pub String);

impl fmt::Display for UrlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for UrlError {}

/// A parsed endpoint URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedUrl {
    pub scheme: Scheme,
    pub username: String,
    pub password: Option<String>,
    /// Host without IPv6 brackets.
    pub host: String,
    pub port: u16,
    /// Whether the URL spelled out a non-default port.
    pub explicit_port: bool,
    /// Path (at least `/`) plus `?query` if present.
    pub path_and_query: String,
}

fn is_ipv6(host: &str) -> bool {
    host.contains(':')
}

impl ParsedUrl {
    fn host_for_authority(&self) -> String {
        if is_ipv6(&self.host) {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        }
    }

    /// `host:port` suitable for `TcpStream::connect`.
    #[must_use]
    pub fn dial_addr(&self) -> String {
        format!("{}:{}", self.host_for_authority(), self.port)
    }

    /// `Host` header value (port omitted when it is the scheme default).
    #[must_use]
    pub fn host_header(&self) -> String {
        if self.explicit_port {
            self.dial_addr()
        } else {
            self.host_for_authority()
        }
    }

    /// Whether the URL carried `user[:password]@`.
    #[must_use]
    pub fn has_userinfo(&self) -> bool {
        !self.username.is_empty() || self.password.is_some()
    }

    /// The URL without userinfo.
    #[must_use]
    pub fn without_userinfo(&self) -> String {
        format!(
            "{}://{}{}",
            self.scheme.as_str(),
            self.host_header(),
            self.path_and_query
        )
    }
}

/// Parses an absolute `http`, `https`, `ws` or `wss` URL.
pub fn parse_url(input: &str) -> Result<ParsedUrl, UrlError> {
    let input = input.trim();
    let (scheme, rest) = input
        .split_once("://")
        .ok_or_else(|| UrlError(format!("invalid URL {input:?}: missing scheme")))?;
    let scheme = match scheme.to_ascii_lowercase().as_str() {
        "http" => Scheme::Http,
        "https" => Scheme::Https,
        "ws" => Scheme::Ws,
        "wss" => Scheme::Wss,
        other => return Err(UrlError(format!("unsupported URL scheme {other:?}"))),
    };
    let rest = rest.split('#').next().unwrap_or("");
    let auth_end = rest.find(['/', '?']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(auth_end);
    let (userinfo, hostport) = match authority.rsplit_once('@') {
        Some((u, h)) => (Some(u), h),
        None => (None, authority),
    };
    let (username, password) = match userinfo {
        None => (String::new(), None),
        Some(u) => match u.split_once(':') {
            Some((name, pass)) => (name.to_owned(), Some(pass.to_owned())),
            None => (u.to_owned(), None),
        },
    };
    let (host, port_str) = if let Some(after) = hostport.strip_prefix('[') {
        let (h, after) = after
            .split_once(']')
            .ok_or_else(|| UrlError(format!("invalid URL {input:?}: missing ']'")))?;
        h.parse::<std::net::Ipv6Addr>()
            .map_err(|_| UrlError(format!("invalid IPv6 host in {input:?}")))?;
        let port = match after {
            "" => None,
            p => Some(
                p.strip_prefix(':')
                    .ok_or_else(|| UrlError(format!("invalid port in {input:?}")))?,
            ),
        };
        (h.to_owned(), port)
    } else {
        match hostport.rsplit_once(':') {
            Some((h, p)) => (h.to_owned(), Some(p)),
            None => (hostport.to_owned(), None),
        }
    };
    if host.is_empty() {
        return Err(UrlError(format!("invalid URL {input:?}: empty host")));
    }
    if !is_ipv6(&host)
        && !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'))
    {
        return Err(UrlError(format!("invalid host {host:?}")));
    }
    let (port, explicit_port) = match port_str {
        None | Some("") => (scheme.default_port(), false),
        Some(p) => {
            let port: u16 = p
                .parse()
                .map_err(|_| UrlError(format!("invalid port {p:?}")))?;
            (port, port != scheme.default_port())
        }
    };
    let path_and_query = if tail.is_empty() {
        "/".to_owned()
    } else if tail.starts_with('?') {
        format!("/{tail}")
    } else {
        tail.to_owned()
    };
    Ok(ParsedUrl {
        scheme,
        username,
        password,
        host: host.to_ascii_lowercase(),
        port,
        explicit_port,
        path_and_query,
    })
}

/// Go `strings.EqualFold`.
pub(crate) fn equal_fold(a: &str, b: &str) -> bool {
    // By way of upper case, as some letters have two lower-case forms.
    fn fold(c: char) -> char {
        let mut upper = c.to_uppercase();
        let upper = upper.next().filter(|_| upper.len() == 0).unwrap_or(c);
        let mut lower = upper.to_lowercase();
        lower.next().filter(|_| lower.len() == 0).unwrap_or(upper)
    }
    a.chars().map(fold).eq(b.chars().map(fold))
}

/// Exact port of Go `net.SplitHostPort`: returns `None` on every error Go reports (missing
/// port, too many colons, missing `]`, misplaced brackets).
pub(crate) fn split_host_port(hostport: &str) -> Option<(&str, &str)> {
    let bytes = hostport.as_bytes();
    let i = hostport.rfind(':')?;
    let (host, j, k);
    if bytes.first() == Some(&b'[') {
        let end = hostport.find(']')?;
        if end + 1 == hostport.len() {
            return None; // missing port
        }
        if end + 1 == i {
            // `[host]:port`
        } else if bytes[end + 1] == b':' {
            return None; // too many colons
        } else {
            return None; // missing port
        }
        host = &hostport[1..end];
        j = 1;
        k = end + 1;
    } else {
        host = &hostport[..i];
        if host.contains(':') {
            return None; // too many colons
        }
        // Go leaves j, k = 0, 0 here: no bracket may appear anywhere.
        j = 0;
        k = 0;
    }
    if hostport[j..].contains('[') || hostport[k..].contains(']') {
        return None;
    }
    Some((host, &hostport[i + 1..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_endpoints() {
        let u = parse_url("ws://alice:secret@127.0.0.1:35998/").unwrap();
        assert_eq!(u.scheme, Scheme::Ws);
        assert_eq!(u.username, "alice");
        assert_eq!(u.password.as_deref(), Some("secret"));
        assert_eq!(u.dial_addr(), "127.0.0.1:35998");
        assert_eq!(u.without_userinfo(), "ws://127.0.0.1:35998/");

        let u = parse_url("http://[::1]:8545/rpc?x=1").unwrap();
        assert_eq!(u.host, "::1");
        assert_eq!(u.dial_addr(), "[::1]:8545");
        assert_eq!(u.path_and_query, "/rpc?x=1");

        let u = parse_url("http://localhost").unwrap();
        assert_eq!(u.port, 80);
        assert_eq!(u.host_header(), "localhost");
        assert_eq!(u.without_userinfo(), "http://localhost/");

        assert!(parse_url("localhost:8545").is_err());
        assert!(parse_url("ftp://x/").is_err());
        assert!(parse_url("http://:80/").is_err());
        assert!(parse_url("http://host:99999/").is_err());
    }
}
