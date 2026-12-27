//! Legacy devp2p/RLPx networking stack (`p2p/legacy/`).

mod admission;
pub mod dial;
pub mod metrics;
pub mod nat;
pub mod peer;
mod recent;
pub mod rlpx;
pub mod server;

pub use peer::{
    LegacyPeer, ProtoHandshake, BASE_PROTOCOL_LENGTH, BASE_PROTOCOL_MAX_MSG_SIZE,
    BASE_PROTOCOL_VERSION, DISC_MSG, GET_PEERS_MSG, HANDSHAKE_MSG, PEERS_MSG, PING_MSG, PONG_MSG,
};
pub use rlpx::{
    decrypt, ecies_decrypt, ecies_encrypt, ecies_generate_shared_raw, import_public_key,
    initiator_enc_handshake, make_proto_handshake, new_rlpx_tcp, read_protocol_handshake,
    receiver_enc_handshake, split_rlpx_frame_rw, ErrInvalidPublicKey, Rlpx, RlpxFrameReader,
    RlpxFrameWriter, Secrets, HANDSHAKE_FRAME_SIZE, MAX_FRAME_SIZE, MAX_MESSAGE_SIZE,
};
pub use server::{Conn, LegacyServer, LegacyServerConfig, LegacyServerHandle, Transport};
