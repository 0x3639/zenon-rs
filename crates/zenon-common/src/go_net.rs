//! The `host:port` addresses of Go's `net` package.

use std::fmt::Display;

/// `net.JoinHostPort`: a host with a colon gets brackets, also if it has some.
pub fn go_join_host_port(host: &str, port: impl Display) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// `net.SplitHostPort`, with the text of its error.
pub fn go_split_host_port(address: &str) -> Result<(&str, &str), String> {
    const MISSING_PORT: &str = "missing port in address";
    const TOO_MANY_COLONS: &str = "too many colons in address";
    let error = |why: &str| {
        Err(match address {
            "" => why.to_owned(),
            _ => format!("address {address}: {why}"),
        })
    };

    let Some((before, port)) = address.rsplit_once(':') else {
        return error(MISSING_PORT);
    };
    let (host, unread) = if let Some(rest) = address.strip_prefix('[') {
        // The first `]` has to be just before the last colon.
        let Some((host, after)) = rest.split_once(']') else {
            return error("missing ']' in address");
        };
        if after.len() != port.len() + 1 {
            return error(match after.starts_with(':') {
                true => TOO_MANY_COLONS,
                false => MISSING_PORT,
            });
        }
        (host, after)
    } else if before.contains(':') {
        return error(TOO_MANY_COLONS);
    } else {
        (before, address)
    };
    if host.contains('[') || unread.contains('[') {
        return error("unexpected '[' in address");
    }
    if unread.contains(']') {
        return error("unexpected ']' in address");
    }
    Ok((host, port))
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    /// Against the answers of Go (`tools/go-v1-config/run.sh`).
    #[test]
    fn hosts_and_ports_are_joined_and_split_like_in_go() {
        let recorded: Value =
            serde_json::from_str(include_str!("../tests/fixtures/go_v1_hosts.json")).unwrap();
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();

        let addresses = recorded["addresses"].as_array().unwrap();
        assert!(addresses.len() > 30);
        for case in addresses {
            let address = text(&case["address"]);
            let want = match case["error"].as_str() {
                Some(error) => Err(error.to_owned()),
                None => Ok((text(&case["host"]), text(&case["port"]))),
            };
            let got = go_split_host_port(&address);
            let got = got.map(|(host, port)| (host.to_owned(), port.to_owned()));
            assert_eq!(got, want, "{address}");
        }

        let listeners = recorded["listeners"].as_array().unwrap();
        assert!(listeners.len() > 20);
        for case in listeners {
            assert_eq!(
                go_join_host_port(&text(&case["host"]), 0),
                text(&case["joined"])
            );
        }
    }
}
