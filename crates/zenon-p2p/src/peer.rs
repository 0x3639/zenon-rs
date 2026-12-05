//! Transport-neutral peer trait and endpoint address types (`p2p/peer.go`).

use std::fmt;
use std::net::{IpAddr, SocketAddr};

use crate::discover::NodeId;
use crate::modern::multiaddr::{Multiaddr, Protocol as MaProtocol};
use crate::peer_error::DiscReason;
use crate::protocol::Cap;

/// Remote endpoint of a peer connection (`net.Addr` equivalent across legacy TCP and libp2p multiaddr).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteAddr {
    Tcp(SocketAddr),
    Multiaddr(Multiaddr),
    Custom { network: String, addr: String },
}

impl RemoteAddr {
    pub fn network(&self) -> &str {
        match self {
            Self::Tcp(_) => "tcp",
            Self::Multiaddr(_) => "libp2p",
            Self::Custom { network, .. } => network.as_str(),
        }
    }

    pub fn ip(&self) -> Option<IpAddr> {
        match self {
            Self::Tcp(sa) => Some(sa.ip()),
            Self::Multiaddr(ma) => {
                for proto in ma.iter() {
                    match proto {
                        MaProtocol::Ip4(ip) => return Some(IpAddr::V4(ip)),
                        MaProtocol::Ip6(ip) => return Some(IpAddr::V6(ip)),
                        _ => {}
                    }
                }
                None
            }
            Self::Custom { addr, .. } => addr
                .parse::<SocketAddr>()
                .ok()
                .map(|s| s.ip())
                .or_else(|| addr.parse::<IpAddr>().ok()),
        }
    }

    pub fn port(&self) -> Option<u16> {
        match self {
            Self::Tcp(sa) => Some(sa.port()),
            Self::Multiaddr(ma) => {
                for proto in ma.iter() {
                    if let MaProtocol::Tcp(p) = proto {
                        return Some(p);
                    }
                }
                None
            }
            Self::Custom { addr, .. } => addr.parse::<SocketAddr>().ok().map(|s| s.port()),
        }
    }
}

impl fmt::Display for RemoteAddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Tcp(sa) => write!(f, "{sa}"),
            Self::Multiaddr(ma) => write!(f, "{ma}"),
            Self::Custom { addr, .. } => f.write_str(addr),
        }
    }
}

/// Summary snapshot of a peer's metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerInfo {
    pub id: NodeId,
    pub name: String,
    pub caps: Vec<Cap>,
    pub remote_addr: RemoteAddr,
}

/// Application-level view of a remote node (`p2p.Peer`).
///
/// Both `legacy::Peer` and `modern::backend::ModernPeer` implement this trait so `zenon-protocol`
/// and RPC handlers are transport-agnostic.
pub trait Peer: Send + Sync + fmt::Debug + fmt::Display {
    /// Returns the peer's Zenon node identity (64-byte uncompressed secp256k1 pubkey).
    fn id(&self) -> NodeId;

    /// Returns the peer-advertised node name from the protocol handshake.
    fn name(&self) -> String;

    /// Returns the capabilities advertised during the handshake.
    fn caps(&self) -> Vec<Cap>;

    /// Returns the remote endpoint of the connection.
    fn remote_addr(&self) -> RemoteAddr;

    /// Requests asynchronous termination of the connection with `reason`. Returns immediately.
    fn disconnect(&self, reason: DiscReason);

    /// Returns a snapshot of this peer's metadata.
    fn info(&self) -> PeerInfo {
        PeerInfo {
            id: self.id(),
            name: self.name(),
            caps: self.caps(),
            remote_addr: self.remote_addr(),
        }
    }
}
