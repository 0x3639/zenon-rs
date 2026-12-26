//! RPC listener exposure warnings and CORS/origin wildcard checks (`node/rpc_exposure.go`).

use std::fmt;
use std::net::SocketAddr;

/// One exposure warning an operator running an RPC endpoint should know about
/// (`node.rpcExposureWarning`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RpcExposureWarning {
    pub msg: &'static str,
    pub key: &'static str,
    pub val: String,
}

impl fmt::Display for RpcExposureWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({} {})", self.msg, self.key, self.val)
    }
}

/// Snapshot of what one live RPC listener exposes (`node.listenerExposure`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ListenerExposure {
    pub addr: Option<SocketAddr>,
    pub http_on: bool,
    pub ws_on: bool,
    pub cors: Vec<String>,
    pub vhosts: Vec<String>,
    pub origins: Vec<String>,
}

/// Computes exposure warnings across a slice of live [`ListenerExposure`] snapshots
/// (`node.rpcExposureWarnings`), using `origin_rule_admits_any_host` for WebSocket origin
/// wildcard inspection.
pub fn compute_rpc_exposure_warnings<F>(
    exposures: &[ListenerExposure],
    origin_rule_admits_any_host: F,
) -> Vec<RpcExposureWarning>
where
    F: Fn(&str) -> bool,
{
    let mut warnings = Vec::new();
    for e in exposures {
        let Some(addr) = e.addr else {
            continue;
        };
        let public = !addr.ip().is_loopback();
        if e.http_on {
            if public {
                warnings.push(RpcExposureWarning {
                    msg: "HTTP-RPC listens on a non-loopback address and is reachable from other hosts",
                    key: "endpoint",
                    val: addr.to_string(),
                });
            }
            if has_wildcard(&e.cors) {
                warnings.push(RpcExposureWarning {
                    msg: "HTTP-RPC accepts any browser origin",
                    key: "cors",
                    val: "*".to_string(),
                });
            }
            if has_wildcard(&e.vhosts) {
                warnings.push(RpcExposureWarning {
                    msg: "HTTP-RPC answers any Host header, so a page that rebinds a DNS name to this address is same-origin with it",
                    key: "vhosts",
                    val: "*".to_string(),
                });
            }
        }
        if e.ws_on {
            if public {
                warnings.push(RpcExposureWarning {
                    msg: "WS-RPC listens on a non-loopback address and is reachable from other hosts",
                    key: "endpoint",
                    val: addr.to_string(),
                });
            }
            if has_wildcard(&e.origins) {
                warnings.push(RpcExposureWarning {
                    msg: "WS-RPC accepts any browser origin",
                    key: "origins",
                    val: "*".to_string(),
                });
            } else if let Some(rule) = first_match(&e.origins, &origin_rule_admits_any_host) {
                warnings.push(RpcExposureWarning {
                    msg:
                        "WS-RPC accepts browser origins on any host: the origin rule names no host",
                    key: "origins",
                    val: rule.to_string(),
                });
            }
        }
    }
    warnings
}

/// Returns `true` if `list` contains the exact wildcard `"*"`.
pub fn has_wildcard(list: &[String]) -> bool {
    list.iter().any(|item| item == "*")
}

/// Returns the first item in `list` for which `predicate` returns `true`.
pub fn first_match<F>(list: &[String], predicate: F) -> Option<&str>
where
    F: Fn(&str) -> bool,
{
    list.iter()
        .find(|item| predicate(item.as_str()))
        .map(String::as_str)
}
