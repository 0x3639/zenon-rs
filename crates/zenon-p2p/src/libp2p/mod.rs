//! Libp2p networking stack (`/znn/eth/1` stream framing + `/znn/kad/1.0.0` DHT + persistent
//! `PeerDb`) (`p2p/libp2p/`).

pub mod bootstrap;
pub mod identity;
pub mod peer;
pub mod peerdb;
pub mod server;
pub mod stream_rw;

pub use bootstrap::{parse_bootstrap_peer, parse_bootstrap_peers, AddrInfo};
pub use identity::{
    ecdsa_to_libp2p_keypair, node_id_from_peer_id, peer_id_from_ecdsa, peer_id_from_node_id,
    pubkey_to_node_id,
};
pub use peer::{Libp2pPeer, Libp2pProtoHandshake, PeerConn};
pub use peerdb::{
    observed_origin, record_group, subnet_key, PeerDb, PeerDbRecord, PEER_DB_CLEANUP_CYCLE,
    PEER_DB_MAX_ADDRS_PER_PEER, PEER_DB_MAX_AGE, PEER_DB_MAX_FAIL_COUNT, PEER_DB_MAX_RECORDS,
    PEER_DB_TENURE, PEER_DB_VERSION, RELAYED_ORIGIN, UNOBSERVED_GROUP,
};
pub use server::{
    node_to_addr_info, parse_listen_addr, parse_multiaddr_ip_port, zoned_ip6, Libp2pServer,
    Libp2pServerConfig, Libp2pServerHandle, KAD_PROTO_ID, PROTO_ID,
};
pub use stream_rw::{
    StreamMeta, StreamRw, TokioCompatStream, INITIAL_PAYLOAD_BUFFER, MAX_MESSAGE_SIZE,
};
