//! The `host:port` addresses of Go's `net` package, and where it listens for them.

use std::fmt::Display;
use std::future::Future;
use std::io::{self, ErrorKind};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
#[cfg(unix)]
use std::os::fd::AsFd as AsHandle;
#[cfg(windows)]
use std::os::windows::io::AsSocket as AsHandle;

use tokio::net::{lookup_host, TcpListener, TcpSocket};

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

/// `net.Listen` and `net.ListenPacket` on `network` for the address of a setting, with `bind` for
/// the socket. Of the addresses that a host has, Go takes an IPv4 one if there is any. No host, or
/// an unspecified address of either family, stands for all addresses of both: `bind` gets `[::]`,
/// for which it has to take IPv4 as well.
pub async fn go_listen<S, F>(
    network: &str,
    address: &str,
    bind: impl Fn(SocketAddr) -> F,
) -> io::Result<S>
where
    F: Future<Output = io::Result<S>>,
{
    let failed = |why| io::Error::other(format!("listen {network}: {why}"));
    let (host, port) = go_split_host_port(address).map_err(failed)?;
    let port = if port.is_empty() { "0" } else { port };
    let Ok(port) = port.parse::<u16>() else {
        return Err(failed(format!("address {port}: invalid port")));
    };
    let host = if host.is_empty() { "0.0.0.0" } else { host };
    let addrs: Vec<SocketAddr> = lookup_host((host, port)).await?.collect();
    let ipv4 = addrs.iter().find(|addr| addr.ip().to_canonical().is_ipv4());
    let Some(mut addr) = ipv4.or(addrs.first()).copied() else {
        return Err(failed(format!("lookup {host}: no such host")));
    };
    addr.set_ip(addr.ip().to_canonical());
    if addr.ip().is_unspecified() {
        let both = bind((Ipv6Addr::UNSPECIFIED, port).into()).await;
        if !both.as_ref().is_err_and(is_family_unavailable) {
            return both;
        }
        addr.set_ip(Ipv4Addr::UNSPECIFIED.into());
    }
    bind(addr).await
}

/// Whether a socket has failed because the port cannot be had, which Windows says with
/// `PermissionDenied` of the ranges that it keeps.
pub fn is_taken(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        ErrorKind::AddrInUse | ErrorKind::PermissionDenied
    )
}

/// Whether a socket has failed because the machine has no addresses of its family. Any other error,
/// also that something has run out, says nothing about that.
pub fn is_family_unavailable(err: &io::Error) -> bool {
    let kinds = [ErrorKind::AddrNotAvailable, ErrorKind::Unsupported];
    let code = err.raw_os_error();
    kinds.contains(&err.kind()) || code.is_some_and(|code| NO_SUCH_FAMILY.contains(&code))
}

/// `EAFNOSUPPORT` and `EPROTONOSUPPORT`, for which Rust has no kind.
const NO_SUCH_FAMILY: [i32; 2] = if cfg!(windows) {
    [10047, 10043]
} else if cfg!(any(target_os = "linux", target_os = "android")) {
    [97, 93]
} else {
    [47, 43]
};

/// A TCP listener for [`go_listen`].
pub async fn bind_tcp(addr: SocketAddr) -> io::Result<TcpListener> {
    if addr.ip() != Ipv6Addr::UNSPECIFIED {
        return TcpListener::bind(addr).await;
    }
    listen_on_all(TcpSocket::new_v6()?, addr)
}

/// Listens on `[::]`, for IPv4 as well: Go clears `IPV6_V6ONLY` whatever the system sets
/// (`setDefaultSockopts`), and does not mind if the system refuses. The rest is as
/// `TcpListener::bind` has it.
#[allow(deprecated)] // For listeners of the standard library, which are bound when one gets them.
fn listen_on_all(socket: TcpSocket, addr: SocketAddr) -> io::Result<TcpListener> {
    let _ = ipv6_options(&socket)?.set_only_v6(false);
    #[cfg(not(windows))]
    socket.set_reuseaddr(true)?;
    socket.bind(addr)?;
    socket.listen(128)
}

/// Whether a socket on `[::]` leaves IPv4 out, which is up to the system where nothing is done
/// about it (`net.ipv6.bindv6only` of Linux; Windows and FreeBSD do).
#[allow(deprecated)]
pub fn is_only_ipv6(socket: &impl AsHandle) -> io::Result<bool> {
    ipv6_options(socket)?.only_v6()
}

/// Access to `IPV6_V6ONLY` of any socket. The standard library has it for its TCP listeners alone,
/// but asks no handle what it belongs to. This takes a second handle, which there may not be.
fn ipv6_options(socket: &impl AsHandle) -> io::Result<std::net::TcpListener> {
    #[cfg(unix)]
    let handle = socket.as_fd().try_clone_to_owned()?;
    #[cfg(windows)]
    let handle = socket.as_socket().try_clone_to_owned()?;
    Ok(handle.into())
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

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

    /// The sockets asked for by a server on `address`, and what it gets where one of IPv6 fails
    /// with `ipv6`.
    async fn listened_on(
        address: &str,
        ipv6: impl Fn() -> io::Error,
    ) -> (Vec<String>, Result<(), String>) {
        let asked = RefCell::new(Vec::new());
        let bound = go_listen("tcp", address, async |addr: SocketAddr| {
            asked.borrow_mut().push(addr.to_string());
            match addr.is_ipv6() {
                true => Err(ipv6()),
                false => Ok(()),
            }
        });
        let bound = bound.await.map_err(|err| err.to_string());
        (asked.into_inner(), bound)
    }

    /// Go asks the system once whether it has IPv6 (`supportsIPv4map`). After any other error, one
    /// about the port or because something ran out, IPv4 alone would be less than was asked for.
    #[tokio::test]
    async fn all_addresses_are_those_of_ipv4_on_a_machine_without_ipv6() {
        // `EMFILE`, `ENFILE`, `ENOMEM` and `ENOBUFS`.
        let lacking = if cfg!(windows) {
            [10024, 4, 14, 10055]
        } else if cfg!(any(target_os = "linux", target_os = "android")) {
            [24, 23, 12, 105]
        } else {
            [24, 23, 12, 55]
        };
        for address in ["0.0.0.0:7", "[::]:7", ":7", "[::ffff:0.0.0.0]:7"] {
            let both = (vec!["[::]:7".to_owned(), "0.0.0.0:7".to_owned()], Ok(()));
            for missing in [ErrorKind::AddrNotAvailable, ErrorKind::Unsupported] {
                assert_eq!(listened_on(address, || missing.into()).await, both);
            }
            for missing in NO_SUCH_FAMILY {
                let missing = || io::Error::from_raw_os_error(missing);
                assert_eq!(listened_on(address, missing).await, both, "{}", missing());
            }
            for taken in [ErrorKind::AddrInUse, ErrorKind::PermissionDenied] {
                let got = listened_on(address, || taken.into()).await;
                assert_eq!(got, (vec!["[::]:7".to_owned()], Err(taken.to_string())));
            }
            for lacking in lacking {
                let lacking = || io::Error::from_raw_os_error(lacking);
                let got = listened_on(address, lacking).await;
                let want = Err(lacking().to_string());
                assert_eq!(got, (vec!["[::]:7".to_owned()], want));
            }
        }
        // One address stays what it is.
        let missing = ErrorKind::AddrNotAvailable;
        let got = listened_on("[::1]:7", || missing.into()).await;
        assert_eq!(got, (vec!["[::1]:7".to_owned()], Err(missing.to_string())));
    }

    /// The numbers are those of this system.
    #[test]
    #[cfg(unix)]
    fn a_family_that_the_system_does_not_have_has_a_number() {
        let texts = NO_SUCH_FAMILY.map(|code| io::Error::from_raw_os_error(code).to_string());
        assert!(texts[0].starts_with("Address family not supported by protocol"));
        assert!(texts[1].starts_with("Protocol not supported"), "{texts:?}");
    }

    /// Go does the same on a system where `[::]` does not take IPv4 by itself.
    #[tokio::test]
    #[allow(deprecated)]
    async fn all_addresses_include_those_of_ipv4() {
        let Ok(socket) = TcpSocket::new_v6() else {
            return; // This machine has no IPv6.
        };
        let options = ipv6_options(&socket).unwrap();
        options.set_only_v6(true).unwrap();
        assert!(is_only_ipv6(&socket).unwrap());
        let listener = listen_on_all(socket, "[::]:0".parse().unwrap()).unwrap();
        assert!(!is_only_ipv6(&listener).unwrap());
        let ipv4 = (Ipv4Addr::LOCALHOST, listener.local_addr().unwrap().port());
        let client = tokio::net::TcpStream::connect(ipv4).await.unwrap();
        let (_served, from) = listener.accept().await.unwrap();
        assert_eq!(from.port(), client.local_addr().unwrap().port());
    }

    /// Go takes any port if none is named (`parsePort`), and its errors name the network.
    #[tokio::test]
    async fn an_address_needs_no_port_but_a_good_one() {
        let got = listened_on("127.0.0.1:", || ErrorKind::Unsupported.into()).await;
        assert_eq!(got, (vec!["127.0.0.1:0".to_owned()], Ok(())));
        for (address, error) in [
            ("127.0.0.1:70000", "address 70000: invalid port"),
            ("[::1", "address [::1: missing ']' in address"),
        ] {
            for network in ["tcp", "udp"] {
                let bound = go_listen(network, address, async |_| Ok(())).await;
                let want = format!("listen {network}: {error}");
                assert_eq!(bound.unwrap_err().to_string(), want);
            }
        }
    }
}
