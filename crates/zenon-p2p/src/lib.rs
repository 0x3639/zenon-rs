//! Peer-to-peer networking stack: legacy devp2p/RLPx, UDP discovery, the hand-rolled P2P-A
//! libp2p-protocol stack (`modern`), and the spork-gated dual-stack switcher (`p2p/`).

#![forbid(unsafe_code)]

pub mod config;
pub mod discover;
pub mod ip_group;
pub mod legacy;
pub mod message;
pub mod modern;
pub mod peer;
pub mod peer_error;
pub mod protocol;
pub mod server;
pub mod switcher;

#[cfg(test)]
mod peerstore_dir_tests;

pub use config::{
    generate_key, load_ecdsa, network_key, save_ecdsa, Net, P2pBackend, DEFAULT_BOOTSTRAP_PEERS,
    DEFAULT_HTTP_PORT, DEFAULT_LISTEN_HOST, DEFAULT_LISTEN_PORT, DEFAULT_MAX_PEERS,
    DEFAULT_MAX_PENDING_PEERS, DEFAULT_MIN_CONNECTED_PEERS, DEFAULT_MIN_PEERS,
    DEFAULT_NET_DIR_NAME, DEFAULT_NET_PRIVATE_KEY_FILE, DEFAULT_NODE_NAME,
    DEFAULT_PEERSTORE_DIR_NAME, DEFAULT_SEEDERS, DEFAULT_WS_PORT,
};
pub use message::{
    expect_msg, msg_pipe, send, send_empty_list, send_items, send_raw, BoxFuture, Msg, MsgPayload,
    MsgPipeRw, MsgReadWriter, MsgReader, MsgWriter, NetWrapper, RlpDecode, RlpEncode,
};
pub use peer::{Peer, PeerInfo, RemoteAddr};
pub use peer_error::{
    decode_disc_reason, decode_disc_reason_lenient, disc_reason_for_error, encode_disc_reason,
    DiscReason, P2pError, PeerError, PeerErrorCode,
};
pub use protocol::{sort_caps_by_name_and_version, Cap, Protocol, ProtocolRunFn};
pub use server::Server;
