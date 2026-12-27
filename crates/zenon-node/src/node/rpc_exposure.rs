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
/// (`node.rpcExposureWarnings`). The HTTP server trims its CORS origins and virtual hosts, the
/// WebSocket server does not trim its origins.
pub fn compute_rpc_exposure_warnings(exposures: &[ListenerExposure]) -> Vec<RpcExposureWarning> {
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
            if e.cors.iter().any(|entry| entry.trim() == "*") {
                warnings.push(RpcExposureWarning {
                    msg: "HTTP-RPC accepts any browser origin",
                    key: "cors",
                    val: "*".to_string(),
                });
            }
            if e.vhosts.iter().any(|entry| entry.trim() == "*") {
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
            if e.origins.iter().any(|entry| entry == "*") {
                warnings.push(RpcExposureWarning {
                    msg: "WS-RPC accepts any browser origin",
                    key: "origins",
                    val: "*".to_string(),
                });
            }
        }
    }
    warnings
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wildcard_is_warned_about_where_it_counts() {
        let star = |entry: &str| vec!["localhost".to_owned(), entry.to_owned()];
        let keys = |entry: &str| -> Vec<&'static str> {
            let listener = ListenerExposure {
                addr: Some(([127, 0, 0, 1], 1).into()),
                http_on: true,
                ws_on: true,
                cors: star(entry),
                vhosts: star(entry),
                origins: star(entry),
            };
            let warnings = compute_rpc_exposure_warnings(&[listener]);
            warnings.into_iter().map(|warning| warning.key).collect()
        };
        assert_eq!(keys("*"), ["cors", "vhosts", "origins"]);
        // The HTTP server trims its entries, the WebSocket server takes them as they are.
        assert_eq!(keys(" *\t"), ["cors", "vhosts"]);
        assert!(keys("*.example").is_empty());
    }
}
