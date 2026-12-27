//! Which web pages may open a WebSocket: the `WSOrigins` rules of go-zenon-v1
//! (`WSServer.isAllowedOrigin`). A client that is no browser sends no `Origin` and is always served.

use std::net::IpAddr;

use zenon_common::go_net::go_split_host_port;
use zenon_common::letter_case::{equal_fold, to_lower};
use zenon_common::zdebug;

use crate::rpc::transport::http::{header, HeaderMap, HostUrl};
use crate::rpc::transport::text::{text_of, trim_space};

/// Decides by the `Origin` header whether a WebSocket handshake is served.
#[derive(Clone, Debug)]
pub struct WsOriginValidator {
    rules: Vec<String>,
}

impl WsOriginValidator {
    /// Rules that are all empty count as none. Pages of this machine are then admitted.
    pub fn new(rules: &[String]) -> Self {
        let rules = match rules.iter().all(String::is_empty) {
            true => Vec::new(),
            false => rules.to_vec(),
        };
        Self { rules }
    }

    /// Checks the first `Origin` header of a request.
    pub fn check_headers(&self, headers: &HeaderMap) -> bool {
        let Some(origin) = headers.get(header::ORIGIN) else {
            return true;
        };
        let origin = origin.as_bytes();
        let allowed = self.allows(origin);
        if !allowed {
            zdebug!(target: zenon_common::logs::targets::RPC, origin = %text_of(origin), "Rejected WebSocket connection");
        }
        allowed
    }

    fn allows(&self, origin: &[u8]) -> bool {
        if self.rules.is_empty() {
            return origin.is_empty() || is_local_page(trim_space(origin));
        }
        self.rules.iter().any(|rule| rule == "*")
            || Origin::parse(origin)
                .is_some_and(|origin| self.rules.iter().any(|rule| origin.matches(rule)))
    }
}

/// `http://localhost` or `http://<name of this machine>`, on any port. An address does not count: a
/// foreign page can be made to have one.
fn is_local_page(origin: &[u8]) -> bool {
    let Some(url) = HostUrl::parse(origin) else {
        return false;
    };
    let bare = !url.has_user
        && [url.path, url.query, url.fragment]
            .iter()
            .all(String::is_empty);
    if url.scheme != "http" || !bare || url.host.starts_with('[') {
        return false;
    }
    let host = match url.host.contains(':') {
        true => match go_split_host_port(&url.host) {
            Ok((host, port)) if is_port(port) => host,
            _ => return false,
        },
        false => &url.host,
    };
    if host.is_empty() || host.parse::<IpAddr>().is_ok() {
        return false;
    }
    equal_fold(host, "localhost")
        || crate::os_info::host_name()
            .is_some_and(|name| !name.is_empty() && equal_fold(host, &name))
}

/// An origin or a rule taken apart. The scheme and the port are empty if it has none.
struct Origin {
    scheme: String,
    host: String,
    port: String,
}

impl Origin {
    /// Reads an `Origin` header. Without a scheme everything after the host is ignored too.
    fn parse(origin: &[u8]) -> Option<Self> {
        if trim_space(origin) != origin {
            return None;
        }
        if origin.windows(3).any(|w| w == b"://") {
            return Self::parse_url(origin);
        }
        let host = origin.split(|b| matches!(b, b'/' | b'?' | b'#')).next()?;
        let mut parsed = Self::parse_bare(&text_of(host))?;
        parsed.host = to_lower(&parsed.host);
        Some(parsed)
    }

    fn parse_url(url: &[u8]) -> Option<Self> {
        let parsed = HostUrl::parse(url).filter(|parsed| !parsed.has_user)?;
        let host = parsed.host.as_str();
        if host.trim() != host || host.contains([' ', '\t', '\r', '\n', '/', '?', '#', '@']) {
            return None;
        }
        let (host, port) = match host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
            Some(address) => (address, ""),
            None => split_port(host)?,
        };
        Some(Self {
            scheme: parsed.scheme,
            host: to_lower(host),
            port: port.to_owned(),
        })
        .filter(|origin| !origin.host.is_empty())
    }

    /// Reads `host` or `host:port`, where the host is no IPv6 address.
    fn parse_bare(host: &str) -> Option<Self> {
        let not_in_a_host = [' ', '\t', '\r', '\n', '/', '?', '#', '@', '[', ']'];
        if host.trim() != host || host.contains(not_in_a_host) {
            return None;
        }
        let (host, port) = split_port(host)?;
        (!host.is_empty()).then(|| Self {
            scheme: String::new(),
            host: host.to_owned(),
            port: port.to_owned(),
        })
    }

    /// Whether `rule` admits this origin. A rule without a scheme or without a port admits any, and
    /// one without a scheme has to name the host in lower case.
    fn matches(&self, rule: &str) -> bool {
        if rule.trim() != rule || equal_fold(rule, "none") {
            return false;
        }
        let parsed = match rule.contains("://") {
            true => Self::parse_url(rule.as_bytes()).filter(|rule| rule.scheme == self.scheme),
            false => Self::parse_bare(rule.strip_suffix('/').unwrap_or(rule)),
        };
        parsed.is_some_and(|rule| {
            rule.host == self.host && (rule.port.is_empty() || rule.port == self.port)
        })
    }
}

/// Splits `host:port`. Refuses a port that no server can have.
fn split_port(host: &str) -> Option<(&str, &str)> {
    if !host.contains(':') {
        return Some((host, ""));
    }
    let split = go_split_host_port(host).ok();
    split.filter(|(_, port)| is_port(port))
}

/// A number that Go `strconv.Atoi` reads as a port, such as `+80`.
fn is_port(port: &str) -> bool {
    port.parse::<i64>()
        .is_ok_and(|port| (1..=65535).contains(&port))
}
