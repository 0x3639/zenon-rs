//! Transport-neutral P2P server trait (`p2p/server.go`).

use std::sync::Arc;

use crate::discover::Node;
use crate::message::BoxFuture;
use crate::peer::Peer;
use crate::peer_error::P2pError;

/// Application-level view of the P2P networking layer (`p2p.Server`).
///
/// Implemented by `legacy::Server`, `modern::backend::ModernBackend`, and `switcher::Server`.
pub trait Server: Send + Sync {
    /// Starts the server, returning once listeners are ready or on startup failure.
    fn start(&self) -> BoxFuture<'_, Result<(), P2pError>>;

    /// Stops the server and all active peer connections, awaiting clean shutdown.
    fn stop(&self) -> BoxFuture<'_, ()>;

    /// Returns a snapshot of currently connected peers.
    fn peers(&self) -> Vec<Arc<dyn Peer>>;

    /// Returns the number of currently connected peers.
    fn peer_count(&self) -> usize;

    /// Attempts to dial `node` and keep it connected.
    fn add_peer(&self, node: Node);

    /// Returns the local node's endpoint information.
    fn self_node(&self) -> Node;

    /// Returns the nodes that a successor of this server may dial to find the network again, the
    /// most useful ones first. They are not to be trusted, some may be named twice, and a port may
    /// be 0 if it is not known.
    fn known_nodes(&self) -> Vec<Node> {
        Vec::new()
    }
}
