//! Zenon-level libp2p-protocol backend on the hand-rolled P2P-A transport — the sole
//! post-`Libp2pSpork` network (`p2p/libp2p/{server,peer,stream_rw,peerdb,bootstrap,identity}.go`).

pub mod bootstrap;
mod hints;
pub mod identity;
pub mod peer;
pub mod peerdb;
pub mod server;
pub mod stream_rw;

pub use bootstrap::{parse_bootstrap_peer, parse_bootstrap_peers, AddrInfo};
pub use hints::DIAL_HINT_TTL;
pub use identity::{
    ecdsa_to_modern_identity, node_id_from_peer_id, peer_id_from_ecdsa, peer_id_from_node_id,
    peer_id_from_verifying_key, pubkey_to_node_id,
};
pub use peer::{ModernPeer, ModernProtoHandshake, PeerConn};
pub use peerdb::{
    observed_origin, record_group, subnet_key, PeerDb, PeerDbRecord, PEER_DB_CLEANUP_CYCLE,
    PEER_DB_MAX_ADDRS_PER_PEER, PEER_DB_MAX_FAIL_COUNT, PEER_DB_MAX_RECORDS, PEER_DB_TENURE,
    PEER_DB_VERSION, RELAYED_ORIGIN, UNOBSERVED_GROUP,
};
pub use server::{
    node_to_addr_info, parse_listen_addr, parse_listen_socket_addr, parse_multiaddr_ip_port,
    zoned_ip6, ModernBackend, ModernBackendConfig, ModernBackendHandle, KAD_PROTO_ID, PROTO_ID,
};
pub use stream_rw::{EthStreamIo, StreamMeta, StreamRw, INITIAL_PAYLOAD_BUFFER, MAX_MESSAGE_SIZE};
