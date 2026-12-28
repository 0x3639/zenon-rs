//! The `host:port` addresses of Go's `net` package, and where it listens for them.

use std::fmt::Display;
use std::future::Future;
use std::io::{self, ErrorKind};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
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
    listen_with(network, address, bind, opens_socket).await
}

async fn listen_with<S, F>(
    network: &str,
    address: &str,
    bind: impl Fn(SocketAddr) -> F,
    opens: impl Fn(IpAddr) -> bool,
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
        let ipv6 = Ipv6Addr::UNSPECIFIED;
        let both = bind((ipv6, port).into()).await;
        let missing = |err: &io::Error| is_family_unavailable(err, ipv6.into(), opens);
        if !both.as_ref().is_err_and(missing) {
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

/// Whether the machine has no addresses of the family of `ip`, for which a socket has failed with
/// `err`. `opens` says of which family the system gives a bare socket. Go does without one that it
/// refuses, whatever the error is (`ipStackCapabilities.probe`): a policy that forbids it can say
/// anything. If the system refuses both, something else is wrong or has run out.
pub fn is_family_unavailable(err: &io::Error, ip: IpAddr, opens: impl Fn(IpAddr) -> bool) -> bool {
    let other = match ip {
        IpAddr::V4(_) => Ipv6Addr::UNSPECIFIED.into(),
        IpAddr::V6(_) => Ipv4Addr::UNSPECIFIED.into(),
    };
    match err.kind() {
        ErrorKind::AddrNotAvailable => true,
        // It got as far as the port.
        ErrorKind::AddrInUse => false,
        // Asked before and after the other one, so that a descriptor that another thread takes or
        // gives back in between is no reason to do without `ip`.
        _ => !opens(ip) && opens(other) && !opens(ip),
    }
}

/// Whether the system gives a socket of the family of `ip`.
pub fn opens_socket(ip: IpAddr) -> bool {
    let socket = match ip {
        IpAddr::V4(_) => TcpSocket::new_v4(),
        IpAddr::V6(_) => TcpSocket::new_v6(),
    };
    socket.is_ok()
}

/// How many connections may wait to be accepted: as many as the system allows
/// (`maxListenerBacklog`), which makes less of a greater number. `TcpListener::bind` has 128.
pub const BACKLOG: u32 = i32::MAX as u32;

/// A TCP listener for [`go_listen`].
pub async fn bind_tcp(addr: SocketAddr) -> io::Result<TcpListener> {
    let socket = match addr {
        SocketAddr::V4(_) => TcpSocket::new_v4()?,
        SocketAddr::V6(_) => TcpSocket::new_v6()?,
    };
    listen(socket, addr)
}

/// Listens on `addr`, and on `[::]` for IPv4 as well: Go clears `IPV6_V6ONLY` whatever the system
/// sets (`setDefaultSockopts`), and does not mind if the system refuses. The rest is as
/// `TcpListener::bind` has it, but for the [`BACKLOG`].
#[allow(deprecated)] // For listeners of the standard library, which are bound when one gets them.
fn listen(socket: TcpSocket, addr: SocketAddr) -> io::Result<TcpListener> {
    if addr.ip() == Ipv6Addr::UNSPECIFIED {
        let _ = ipv6_options(&socket)?.set_only_v6(false);
    }
    #[cfg(not(windows))]
    socket.set_reuseaddr(true)?;
    socket.bind(addr)?;
    socket.listen(BACKLOG)
}

/// Whether a socket on `[::]` leaves IPv4 out, which is up to the system where nothing is done
/// about it (`net.ipv6.bindv6only` of Linux; Windows and FreeBSD do).
#[allow(deprecated)]
pub fn is_only_ipv6(socket: &impl AsHandle) -> io::Result<bool> {
    ipv6_options(socket)?.only_v6()
}

/// Access to `IPV6_V6ONLY` of any socket. The standard library has it for its TCP listeners alone,
/// but asks no handle what it belongs to. This takes a second handle, which there may not be.
pub fn ipv6_options(socket: &impl AsHandle) -> io::Result<std::net::TcpListener> {
    #[cfg(unix)]
    let handle = socket.as_fd().try_clone_to_owned()?;
    #[cfg(windows)]
    let handle = socket.as_socket().try_clone_to_owned()?;
    Ok(handle.into())
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    #[cfg(target_os = "linux")]
    use std::time::Duration;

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
    /// with `ipv6`, and `opens` are the families that the system gives a bare socket of.
    async fn listened_on(
        address: &str,
        ipv6: ErrorKind,
        opens: &[IpAddr],
    ) -> (Vec<String>, Result<(), ErrorKind>) {
        let asked = RefCell::new(Vec::new());
        let bind = async |addr: SocketAddr| {
            asked.borrow_mut().push(addr.to_string());
            match addr.is_ipv6() {
                true => Err(ipv6.into()),
                false => Ok(()),
            }
        };
        let bound = listen_with("tcp", address, bind, |ip| opens.contains(&ip)).await;
        (asked.into_inner(), bound.map_err(|err| err.kind()))
    }

    const IPV4: IpAddr = IpAddr::V4(Ipv4Addr::UNSPECIFIED);
    const IPV6: IpAddr = IpAddr::V6(Ipv6Addr::UNSPECIFIED);

    /// Go asks the system once whether it has IPv6 (`supportsIPv4map`), and a socket that it refuses
    /// says no, whatever the error. If something has run out or the port is taken, IPv4 alone would
    /// be less than what was asked for.
    #[tokio::test]
    async fn all_addresses_are_those_of_ipv4_on_a_machine_without_ipv6() {
        use ErrorKind::{AddrInUse, AddrNotAvailable, InvalidInput, OutOfMemory, PermissionDenied};
        for address in ["0.0.0.0:7", "[::]:7", ":7", "[::ffff:0.0.0.0]:7"] {
            for (error, opens) in [
                (AddrNotAvailable, &[IPV4, IPV6][..]),
                (PermissionDenied, &[IPV4]),
                (InvalidInput, &[IPV4]),
            ] {
                let both = vec!["[::]:7".to_owned(), "0.0.0.0:7".to_owned()];
                let got = listened_on(address, error, opens).await;
                assert_eq!(got, (both, Ok(())), "{error} {opens:?}");
            }
            for (error, opens) in [
                (AddrInUse, &[IPV4, IPV6][..]),
                // Something has run out since.
                (AddrInUse, &[IPV4]),
                (PermissionDenied, &[IPV4, IPV6]),
                // Only the second handle was missing.
                (OutOfMemory, &[IPV4, IPV6]),
                (OutOfMemory, &[]),
                (PermissionDenied, &[]),
                (PermissionDenied, &[IPV6]),
            ] {
                let got = listened_on(address, error, opens).await;
                let want = (vec!["[::]:7".to_owned()], Err(error));
                assert_eq!(got, want, "{error} {opens:?}");
            }
        }
        // One address stays what it is.
        let got = listened_on("[::1]:7", AddrNotAvailable, &[IPV4]).await;
        assert_eq!(got, (vec!["[::1]:7".to_owned()], Err(AddrNotAvailable)));
    }

    /// The first socket finds no descriptor, the second one does.
    #[test]
    fn a_descriptor_that_gets_free_hides_no_family() {
        for ip in [IPV4, IPV6] {
            let free = Cell::new(false);
            let err = ErrorKind::OutOfMemory.into();
            assert!(!is_family_unavailable(&err, ip, |_| free.replace(true)));
        }
    }

    /// The first socket gets the last descriptor, and then another thread has it.
    #[test]
    fn a_descriptor_that_is_taken_hides_no_family() {
        for ip in [IPV4, IPV6] {
            let free = Cell::new(true);
            let err = ErrorKind::OutOfMemory.into();
            assert!(!is_family_unavailable(&err, ip, |_| free.replace(false)));
        }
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
        let listener = listen(socket, "[::]:0".parse().unwrap()).unwrap();
        assert!(!is_only_ipv6(&listener).unwrap());
        let ipv4 = (Ipv4Addr::LOCALHOST, listener.local_addr().unwrap().port());
        let client = tokio::net::TcpStream::connect(ipv4).await.unwrap();
        let (_served, from) = listener.accept().await.unwrap();
        assert_eq!(from.port(), client.local_addr().unwrap().port());
    }

    /// Not only the 128 of `TcpListener::bind`. Other systems do not say how many they allow, and
    /// macOS has no more than that.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn as_many_connections_wait_as_the_system_allows() {
        const WAITING: usize = 200;
        let allowed = std::fs::read_to_string("/proc/sys/net/core/somaxconn").unwrap();
        if allowed.trim().parse::<usize>().unwrap() < WAITING {
            return;
        }
        for address in ["127.0.0.1:0", "0.0.0.0:0"] {
            let listener = go_listen("tcp", address, bind_tcp).await.unwrap();
            let to = (Ipv4Addr::LOCALHOST, listener.local_addr().unwrap().port());
            let mut waiting = Vec::new();
            while waiting.len() < WAITING {
                let connected = tokio::net::TcpStream::connect(to);
                let connected = tokio::time::timeout(Duration::from_secs(20), connected).await;
                let what = format!("{address} with {} waiting", waiting.len());
                waiting.push(connected.expect(&what).expect(&what));
            }
        }
    }

    /// Go takes any port if none is named (`parsePort`), and its errors name the network.
    #[tokio::test]
    async fn an_address_needs_no_port_but_a_good_one() {
        let got = listened_on("127.0.0.1:", ErrorKind::AddrInUse, &[IPV4, IPV6]).await;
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
