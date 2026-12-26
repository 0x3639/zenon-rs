//! Legacy devp2p Kademlia UDPv4 discovery (`p2p/discover/`).

mod bucket;
pub mod clock;
pub mod database;
mod networks;
pub mod node;
mod relay;
pub mod table;
#[cfg(test)]
mod testing;
mod throttle;
pub mod udp;

pub(crate) use bucket::BUCKET_SIZE;
pub use database::NodeDb;
pub use node::{
    distcmp, hash_at_distance, hex_id, logdist, must_hex_id, must_parse_node, parse_node,
    privkey_id, pubkey_id, recover_node_id, sign_hash, Node, NodeId,
};
pub use table::Table;
pub use udp::{listen_udp, DiscoverError, VERSION};
