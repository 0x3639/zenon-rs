//! Protocol manager integration test suites (1:1 port of Go's non-mock
//! `protocol/*_test.go` suites).

pub(crate) mod announce_test;
mod blocks_reply_test;
mod deferred_txs_test;
mod disconnect_test;
mod gossip_screen_test;
pub mod handler_broadcast_test;
pub mod handler_budget_test;
pub mod handler_getblocks_test;
pub mod handler_lifecycle_test;
mod sync_test;
mod tx_batcher_test;

use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use tokio::sync::mpsc;
use zenon_chain::ChainError;
use zenon_common::cancel::CancellationToken;
use zenon_common::sync::{lock_rank, Mutex};
use zenon_common::types::Hash;
use zenon_nom::{AccountBlock, DetailedMomentum, Momentum};
use zenon_p2p::discover::NodeId;
use zenon_p2p::{
    BoxFuture, Cap, DiscReason, Msg, MsgReadWriter, MsgReader, MsgWriter, P2pError,
    Peer as P2pPeer, RemoteAddr,
};

use crate::clock::SteppedClock;
use crate::error::{Error, ProtocolError};
use crate::handler::ProtocolManager;
use crate::interfaces::{ChainBridge, ChainManager, GossipAdmission, InsertChainResult, TxPool};
use crate::peer::Peer;

pub fn hash_of(b: u8) -> Hash {
    let mut raw = [0u8; 32];
    raw[0] = b;
    Hash::from_bytes(&raw).unwrap()
}

pub fn node_id_of(b: u8) -> NodeId {
    let mut raw = [0u8; 64];
    raw[0] = b;
    NodeId(raw)
}

/// What a chain reports when this node cannot go on: a spork that it does not implement, and a
/// state that it could not restore.
pub(crate) fn fatal_chain_errors() -> [ProtocolError; 2] {
    let other = |msg: &str| Box::new(ChainError::Other(msg.into()));
    [
        ChainError::UnimplementedSporks {
            hash: Hash::ZERO,
            height: 2,
            spork_ids: Vec::new(),
            message: "unimplemented spork".into(),
        }
        .into(),
        ChainError::CanonicalStateUncertain {
            cause: other("insert failed"),
            rollback_err: other("rollback failed"),
        }
        .into(),
    ]
}

/// No-op [`ChainBridge`] (`stubChainBridge`).
#[derive(Default)]
pub struct StubChainBridge;

impl TxPool for StubChainBridge {
    fn add_account_blocks(
        &self,
        _blocks: &[AccountBlock],
        _cancel: &CancellationToken,
    ) -> GossipAdmission {
        GossipAdmission::default()
    }
}

impl ChainManager for StubChainBridge {
    fn has_block(&self, _hash: Hash) -> bool {
        false
    }
    fn get_block_hashes_from_hash(&self, _hash: Hash, _amount: u64) -> Result<Vec<Hash>, Error> {
        Ok(Vec::new())
    }
    fn get_block(&self, _hash: Hash) -> Result<Option<Arc<DetailedMomentum>>, Error> {
        Ok(None)
    }
    fn get_block_hashes_from_number(&self, _: u64, _: u64) -> Result<Vec<Hash>, Error> {
        Ok(Vec::new())
    }
    fn current_block(&self) -> Result<Momentum, Error> {
        Ok(Momentum::default())
    }
    fn status(&self) -> Result<(u64, Hash, Hash), Error> {
        Ok((0, Hash::ZERO, Hash::ZERO))
    }
    fn insert_chain(&self, _chain: &[Arc<DetailedMomentum>]) -> InsertChainResult {
        (0, None)
    }
    fn insert_chain_moved(&self, _chain: &[Arc<DetailedMomentum>]) -> (usize, bool, Option<Error>) {
        (0, false, None)
    }
}

/// Stub `p2p::Peer` with a fixed node ID and optional disconnect channel/hook.
pub struct StubP2pPeer {
    pub id: NodeId,
    pub addr: String,
    pub discs: Option<mpsc::UnboundedSender<DiscReason>>,
    pub on_disc: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl fmt::Debug for StubP2pPeer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StubP2pPeer").field("id", &self.id).finish()
    }
}

impl fmt::Display for StubP2pPeer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "stub-{}", self.id)
    }
}

impl StubP2pPeer {
    pub fn new(id_byte: u8) -> Arc<Self> {
        Arc::new(Self {
            id: node_id_of(id_byte),
            addr: "0.0.0.0:0".into(),
            discs: None,
            on_disc: Mutex::with_rank(None, lock_rank::L6),
        })
    }

    /// A peer connected from `addr`.
    pub fn at(id_byte: u8, addr: &str) -> Arc<Self> {
        Arc::new(Self {
            id: node_id_of(id_byte),
            addr: addr.into(),
            discs: None,
            on_disc: Mutex::with_rank(None, lock_rank::L6),
        })
    }

    pub fn with_disconnect(
        id_byte: u8,
        on_disc: Option<Box<dyn FnOnce() + Send>>,
    ) -> (Arc<Self>, mpsc::UnboundedReceiver<DiscReason>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (
            Arc::new(Self {
                id: node_id_of(id_byte),
                addr: "0.0.0.0:0".into(),
                discs: Some(tx),
                on_disc: Mutex::with_rank(on_disc, lock_rank::L6),
            }),
            rx,
        )
    }
}

impl P2pPeer for StubP2pPeer {
    fn id(&self) -> NodeId {
        self.id
    }
    fn name(&self) -> String {
        "stub".into()
    }
    fn caps(&self) -> Vec<Cap> {
        Vec::new()
    }
    fn remote_addr(&self) -> RemoteAddr {
        RemoteAddr::Custom {
            network: "tcp".into(),
            addr: self.addr.clone(),
        }
    }
    fn disconnect(&self, reason: DiscReason) {
        if let Some(tx) = &self.discs {
            let _ = tx.send(reason);
        }
        let cb = self.on_disc.lock().take();
        if let Some(f) = cb {
            f();
        }
    }
}

/// `MsgReadWriter` whose reads immediately error and writes succeed.
pub struct ErrorReadRw;

impl MsgReader for ErrorReadRw {
    fn read_msg(&self) -> BoxFuture<'_, Result<Msg, P2pError>> {
        Box::pin(async { Err(P2pError::other("no messages")) })
    }
}

impl MsgWriter for ErrorReadRw {
    fn write_msg(&self, _msg: Msg) -> BoxFuture<'_, Result<(), P2pError>> {
        Box::pin(async { Ok(()) })
    }
}

impl MsgReadWriter for ErrorReadRw {}

pub fn new_stub_peer(id_byte: u8) -> Arc<Peer> {
    Arc::new(Peer::new(
        1,
        1,
        StubP2pPeer::new(id_byte),
        Arc::new(ErrorReadRw),
    ))
}

/// Stub bridge with settable frontier height, moved flag, optional insert failure, and drain counter.
pub struct ReadinessBridge {
    pub height: AtomicU64,
    pub moved: AtomicBool,
    pub fail_insert: AtomicBool,
    pub drain_calls: AtomicU64,
    /// Whether the chain is halted, and a drain finds that out.
    pub halted: AtomicBool,
}

impl ReadinessBridge {
    pub fn new(height: u64) -> Arc<Self> {
        Arc::new(Self {
            height: AtomicU64::new(height),
            moved: AtomicBool::new(false),
            fail_insert: AtomicBool::new(false),
            drain_calls: AtomicU64::new(0),
            halted: AtomicBool::new(false),
        })
    }
}

impl TxPool for ReadinessBridge {
    fn add_account_blocks(
        &self,
        _blocks: &[AccountBlock],
        _cancel: &CancellationToken,
    ) -> GossipAdmission {
        GossipAdmission::default()
    }
}

impl ChainManager for ReadinessBridge {
    fn has_block(&self, _hash: Hash) -> bool {
        false
    }
    fn get_block_hashes_from_hash(&self, _hash: Hash, _amount: u64) -> Result<Vec<Hash>, Error> {
        Ok(Vec::new())
    }
    fn get_block(&self, _hash: Hash) -> Result<Option<Arc<DetailedMomentum>>, Error> {
        Ok(None)
    }
    fn get_block_hashes_from_number(&self, _: u64, _: u64) -> Result<Vec<Hash>, Error> {
        Ok(Vec::new())
    }
    fn current_block(&self) -> Result<Momentum, Error> {
        Ok(Momentum {
            height: self.height.load(Ordering::SeqCst),
            ..Default::default()
        })
    }
    fn status(&self) -> Result<(u64, Hash, Hash), Error> {
        let head = self.current_block()?;
        Ok((head.height, head.hash, Hash::ZERO))
    }
    fn insert_chain(&self, _chain: &[Arc<DetailedMomentum>]) -> InsertChainResult {
        if self.fail_insert.load(Ordering::SeqCst) {
            (0, Some(Error::msg("injected import failure")))
        } else {
            (0, None)
        }
    }
    fn insert_chain_moved(&self, _chain: &[Arc<DetailedMomentum>]) -> (usize, bool, Option<Error>) {
        let moved = self.moved.load(Ordering::SeqCst);
        let err = if self.fail_insert.load(Ordering::SeqCst) {
            Some(Error::msg("injected import failure"))
        } else {
            None
        };
        (0, moved, err)
    }
    fn drain_storage(&self) -> Result<(), Error> {
        self.drain_calls.fetch_add(1, Ordering::SeqCst);
        if self.halted.load(Ordering::SeqCst) {
            return Err(ChainError::Halted("disk full".into()).into());
        }
        Ok(())
    }
}

pub fn new_readiness_manager(
    min_peers: usize,
    height: u64,
    clock: &Arc<SteppedClock>,
) -> (Arc<ProtocolManager>, Arc<ReadinessBridge>) {
    let bridge = ReadinessBridge::new(height);
    let pm = ProtocolManager::new_with_clock(
        min_peers,
        1,
        Arc::clone(&bridge) as Arc<dyn ChainBridge>,
        clock.now_fn(),
    );
    (pm, bridge)
}
