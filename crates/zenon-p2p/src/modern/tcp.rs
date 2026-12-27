//! TCP sockets that listen on a port and dial from the same one, like go-libp2p's
//! (`p2p/net/reuseport`, `p2p/transport/tcp`). Remotes then see the connections of a node behind a
//! NAT come from the address at which it can be reached, and tell it so by Identify.

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};

use tokio::net::{TcpListener, TcpSocket, TcpStream};
use zenon_common::go_net::ipv6_options;

use crate::discover::node::normalize_ip;

/// Connections the kernel keeps until they are accepted, as `TcpListener::bind` has it.
const BACKLOG: u32 = 1024;

/// A socket at `addr`. If it is to be `shared`, others of its kind can have the same port
/// (`reuseport.Control`).
#[allow(deprecated)] // For listeners of the standard library, which are bound when one gets them.
fn bind(addr: SocketAddr, shared: bool) -> io::Result<TcpSocket> {
    let socket = match addr {
        SocketAddr::V4(_) => TcpSocket::new_v4()?,
        SocketAddr::V6(_) => {
            let socket = TcpSocket::new_v6()?;
            // Go does so for `tcp6` whatever the system sets, and does not mind if it refuses
            // (`setDefaultSockopts`).
            let _ = ipv6_options(&socket)?.set_only_v6(true);
            socket
        }
    };
    // This is what shares the port on Windows. Elsewhere it spares us the wait for old connections.
    if shared || cfg!(not(windows)) {
        socket.set_reuseaddr(true)?;
    }
    #[cfg(unix)]
    if shared {
        socket.set_reuseport(true)?;
    }
    socket.bind(addr)?;
    Ok(socket)
}

/// Listens at `addr`, so that [`connect`] can use the port where the system allows it. An IPv4-mapped
/// one is the IPv4 address.
pub(super) fn listen(mut addr: SocketAddr) -> io::Result<TcpListener> {
    addr.set_ip(normalize_ip(addr.ip()));
    let listen = |shared| bind(addr, shared)?.listen(BACKLOG);
    listen(true).or_else(|_| listen(false))
}

/// Connects to `to` from our listen address if that can be the source, and from a random port when
/// it cannot or when this fails (`reuseDial`). It is taken while another connection to `to` has it.
pub(super) async fn connect(to: SocketAddr, listen_addr: SocketAddr) -> io::Result<TcpStream> {
    if leads_to(listen_addr, to) {
        let reuse = async { bind(listen_addr, true)?.connect(to).await };
        match reuse.await {
            Err(err) if err.kind() != io::ErrorKind::TimedOut => {}
            done => return done,
        }
    }
    TcpStream::connect(to).await
}

/// Whether a connection to `to` may come from `listen_addr` (`dialer.DialContext`).
fn leads_to(listen_addr: SocketAddr, to: SocketAddr) -> bool {
    let from = listen_addr.ip();
    if from.is_unspecified() || from.is_loopback() {
        from.is_ipv4() == to.is_ipv4() && (from.is_unspecified() || to.ip().is_loopback())
    } else {
        source_for(to).is_ok_and(|source| source == from)
    }
}

/// The address the system gives to packets for `to`. Asking sends none.
fn source_for(to: SocketAddr) -> io::Result<IpAddr> {
    let any = match to {
        SocketAddr::V4(_) => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        SocketAddr::V6(_) => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
    };
    let socket = UdpSocket::bind((any, 0))?;
    socket.connect(to)?;
    Ok(socket.local_addr()?.ip())
}

/// Sets what go-libp2p sets on every connection. One that is closed is reset, so that its two
/// addresses do not stay taken (`TIME_WAIT`) and the peer can be dialed again from the listen port.
pub(super) fn configure(tcp: &TcpStream) {
    let _ = tcp.set_nodelay(true);
    let _ = tcp.set_zero_linger();
}

#[cfg(test)]
mod tests {
    use zenon_common::go_net::{is_only_ipv6, opens_socket};

    use super::*;

    /// Go's sockets for `tcp6` take no IPv4, whatever the system does with others.
    #[tokio::test]
    async fn an_ipv6_socket_is_for_ipv6_only() {
        let any: SocketAddr = "[::]:0".parse().unwrap();
        if !opens_socket(any.ip()) {
            return; // This machine has no IPv6.
        }
        let listener = listen(any).unwrap();
        assert!(is_only_ipv6(&listener).unwrap());
        // Those to dial from the listen port, and to listen at one that cannot be shared.
        for shared in [true, false] {
            let socket = bind(any, shared).unwrap();
            assert!(is_only_ipv6(&socket).unwrap(), "{shared}");
        }
    }

    /// The choices of go-libp2p's `reuseport.dialer`.
    #[test]
    fn the_listen_address_is_used_where_it_can_be_the_source() {
        for (listen, to, want) in [
            ("0.0.0.0:7", "198.51.100.1:9", true),
            ("0.0.0.0:7", "127.0.0.1:9", true),
            ("0.0.0.0:7", "[::1]:9", false),
            ("[::]:7", "[3fff::1]:9", true),
            ("[::]:7", "127.0.0.1:9", false),
            ("127.0.0.1:7", "127.0.0.1:9", true),
            ("127.0.0.1:7", "198.51.100.1:9", false),
            ("127.0.0.1:7", "[::1]:9", false),
            ("[::1]:7", "[::1]:9", true),
            ("[::1]:7", "127.0.0.1:9", false),
            ("192.0.2.1:7", "127.0.0.1:9", false),
            ("192.0.2.1:7", "[::1]:9", false),
        ] {
            let used = leads_to(listen.parse().unwrap(), to.parse().unwrap());
            assert_eq!(used, want, "{listen} to {to}");
        }
        // Whatever address this host has towards others, if any.
        let to = "198.51.100.1:9".parse().unwrap();
        if let Ok(ours) = source_for(to) {
            assert!(leads_to(SocketAddr::new(ours, 7), to));
        }
    }
}
