//! Protocol-facing interfaces (`protocol/interfaces.go`): sync state reporting,
//! the [`ChainBridge`] adapter consumed by the protocol manager, and the
//! [`Broadcaster`] used by the pillar producer.

use std::fmt;
use std::sync::Arc;

use tokio::sync::Notify;
use zenon_chain::{ChainError, InsertGuard};
use zenon_common::cancel::CancellationToken;
use zenon_common::types::Hash;
use zenon_nom::{
    AccountBlock, AccountBlockTransaction, DetailedMomentum, Momentum, MomentumTransaction,
};
use zenon_vm::verifier::PreverifiedMomentum;

use crate::error::Error;
use crate::rebroadcast::DueBlocks;

/// How far momentum synchronisation with the network has progressed
/// (`protocol.SyncState`). Exposed over RPC (`stats.syncInfo`), so the numeric
/// values are part of the API.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(i32)]
pub enum SyncState {
    /// Zero value; never reported.
    #[default]
    Unknown = 0,
    /// The local frontier is behind the best peer's advertised height.
    Syncing = 1,
    /// The local frontier has caught up.
    SyncDone = 2,
    /// Fewer peers are connected than the configured minimum (overrides both).
    NotEnoughPeers = 3,
}

impl SyncState {
    /// The RPC numeric value.
    pub fn as_i32(self) -> i32 {
        self as i32
    }
}

impl fmt::Display for SyncState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", *self as i32)
    }
}

/// A snapshot of momentum synchronisation progress (`protocol.SyncInfo`).
///
/// `current_height` is the local frontier momentum height and `target_height`
/// is the frontier height advertised by the best-known peer, or 0 when no
/// peers are connected. JSON field names: `state`, `currentHeight`,
/// `targetHeight`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SyncInfo {
    pub state: SyncState,
    pub current_height: u64,
    pub target_height: u64,
}

/// Go `InsertChain` return value: `(index, err)`. On failure `index` is the
/// position of the momentum that failed (or the batch verdict position).
pub type InsertChainResult = (usize, Option<Error>);

/// What became of the account-blocks of a gossip message.
#[derive(Debug, Default)]
pub struct GossipAdmission {
    /// The positions of the blocks that are new in the pool.
    pub admitted: Vec<usize>,
    /// Why the first of the others was refused, for the log: it says nothing about the rest.
    pub refusal: Option<Error>,
    /// The first block it did not get to, because the chain is busy and it may not wait.
    pub put_off: Option<usize>,
}

/// Peer-gossiped account block exchange (`protocol.txPool`).
pub trait TxPool: Send + Sync {
    /// Validates and inserts peer-gossiped account blocks into the uncommitted
    /// pool. Every block is judged on its own: one that is stale, invalid or
    /// refused by the pool is skipped and the blocks behind it are still tried.
    ///
    /// Once `cancel` fires, nothing waits any more and the blocks not yet begun are left.
    fn add_account_blocks(
        &self,
        blocks: &[AccountBlock],
        cancel: &CancellationToken,
    ) -> GossipAdmission;
    /// [`TxPool::add_account_blocks`] for a thread that must not stall: where it would have to
    /// wait for a reorg or an import, it stops, and leaves the block and those behind it.
    fn try_account_blocks(
        &self,
        blocks: &[AccountBlock],
        cancel: &CancellationToken,
    ) -> GossipAdmission {
        self.add_account_blocks(blocks, cancel)
    }
    /// Whether a side chain is replacing momentums right now.
    fn reorg_running(&self) -> bool {
        false
    }

    /// The pending blocks of users that are due to be sent again.
    fn due_blocks(&self) -> DueBlocks {
        DueBlocks::default()
    }
    /// Records that some of `due` were sent: those a peer was `reached` with.
    fn sent_again(&self, _due: &DueBlocks, _reached: &dyn Fn(&Hash) -> bool) {}
    /// Notifies `wake`, and nobody else any more, after a momentum that leaves blocks of users
    /// pending.
    fn notify_after_momentum(&self, _wake: Option<Arc<Notify>>) {}
}

/// What became of the only momentum of a batch. It was imported if the chain moved. A copy of one that
/// the node has is not looked at: it can be altered, and must not be passed on as if it had been
/// imported (`ErrBatchAlreadyCanonical`).
pub(crate) fn imported_one((_, moved, err): (usize, bool, Option<Error>)) -> Result<(), Error> {
    match err {
        Some(err) => Err(err),
        None if moved => Ok(()),
        None => Err(Error::batch_inconclusive(Error::msg(
            "every momentum is already canonical",
        ))),
    }
}

/// Momentum serving and insertion (`protocol.chainManager`).
pub trait ChainManager: Send + Sync {
    fn has_block(&self, hash: Hash) -> bool;
    /// The hashes of up to `amount` momentums that end with the one `hash` names, oldest first.
    fn get_block_hashes_from_hash(&self, hash: Hash, amount: u64) -> Result<Vec<Hash>, Error>;
    /// The hashes of the momentums at the `amount` heights from `number` on, as far as the chain
    /// goes, newest first. One from height 0 stands for the newest ones, as many as fit a message.
    fn get_block_hashes_from_number(&self, number: u64, amount: u64) -> Result<Vec<Hash>, Error>;
    /// The momentum `hash` names the way a `BlocksMsg` carries it, genesis without content and
    /// account-blocks. `Ok(None)` is an unknown hash; one that cannot be read is an error.
    fn get_block(&self, hash: Hash) -> Result<Option<Arc<DetailedMomentum>>, Error>;
    fn current_block(&self) -> Result<Momentum, Error>;
    /// `(td, currentBlock, genesisBlock)` where `td` is the frontier height.
    fn status(&self) -> Result<(u64, Hash, Hash), Error>;
    /// Whether `DynamicPlasmaSpork` is active at the frontier; no if that can't be read
    /// (`isDynamicPlasmaActiveAtFrontier`).
    fn dynamic_plasma_active(&self) -> bool {
        false
    }

    fn insert_chain(&self, chain: &[Arc<DetailedMomentum>]) -> InsertChainResult;
    /// [`ChainManager::insert_chain`] that also reports whether the canonical
    /// frontier is different after the call, read under the insert lock the call
    /// holds: false for a batch the node already had and for a replacement that
    /// was rejected and restored, true when new momentums stayed on the chain,
    /// with or without a later error.
    fn insert_chain_moved(&self, chain: &[Arc<DetailedMomentum>]) -> (usize, bool, Option<Error>);
    /// Stage-2 pre-verified batch insertion preserving exact Go sentinel precedence while
    /// avoiding redundant hash/Ed25519/PoW recomputation on the Stage-4 writer thread.
    fn insert_preverified_chain(
        &self,
        items: &[PreverifiedMomentum],
    ) -> (usize, bool, Option<Error>) {
        let wrapped: Vec<Arc<DetailedMomentum>> =
            items.iter().map(|p| Arc::new(p.detailed.clone())).collect();
        self.insert_chain_moved(&wrapped)
    }
    /// Inserts a momentum that a peer merely passed on. Nobody answers for it, so before any work
    /// on its account-blocks, which is what `preverify` does, it has to turn out to be signed by
    /// the producer elected for its slot (`checkRelayed`).
    fn insert_relayed(
        &self,
        _detailed: &Arc<DetailedMomentum>,
        preverify: &dyn Fn() -> Vec<PreverifiedMomentum>,
    ) -> Result<(), Error> {
        imported_one(self.insert_preverified_chain(&preverify()))
    }
    /// Non-blocking Stage-3 MVCC snapshot prefetch hint warming `HotStateCache` before Stage 4.
    fn prefetch_hint(&self, _detailed: &DetailedMomentum) {}
    /// Stage-5 idle flush barrier: drains staged momentums durably to disk when sync is idle.
    fn drain_storage(&self) -> Result<(), Error> {
        Ok(())
    }
}

/// Adapts the chain for the protocol layer (`protocol.ChainBridge`).
///
/// The [`ChainManager`] side serves and inserts momentums — in eth/61 terms a
/// momentum is a block and `status` reports the frontier momentum height as the
/// total difficulty — while the [`TxPool`] side exchanges uncommitted account
/// blocks, the protocol's transactions.
pub trait ChainBridge: TxPool + ChainManager {}

impl<T: TxPool + ChainManager + ?Sized> ChainBridge for T {}

/// Puts an account block into the pool, in the way whoever made it needs, such as under the
/// admission ticket it was checked with.
pub type InsertAccountBlock<'a> = dyn Fn(AccountBlockTransaction) -> Result<(), ChainError> + 'a;

/// Makes a momentum on the frontier of the chain, whose insert lock the caller holds, or none if
/// that failed or took too long.
pub type BuildMomentum<'a> =
    dyn Fn(&InsertGuard<'_>) -> Option<(MomentumTransaction, DetailedMomentum)> + 'a;

/// How the rest of the node hands locally produced blocks to the network
/// (`protocol.Broadcaster`): blocks are inserted into the chain first and relayed
/// to peers only if the insertion succeeds. It also reports sync progress, since
/// producers must not act on a stale frontier.
pub trait Broadcaster: Send + Sync {
    fn sync_info(&self) -> SyncInfo;

    /// The producer's gate: false while too few peers are connected, while
    /// downloaded blocks are being imported, and while the node is behind a
    /// higher advertised height or a download session towards one is running,
    /// unless nothing has been imported for the stall window.
    fn ready_to_produce(&self) -> bool;

    /// Has `build` make a momentum of this node and inserts it into the chain, both
    /// under one hold of the insert lock, so that no other momentum comes between.
    /// Once inserted it is broadcast. Failures are logged; a canonical-state-uncertain
    /// failure invokes the fatal handler.
    fn create_momentum(&self, build: &BuildMomentum<'_>);

    /// Puts an account block produced by this node into the pool with `insert` and broadcasts
    /// it, returning the insert error to the caller.
    fn create_account_block(
        &self,
        transaction: AccountBlockTransaction,
        insert: &InsertAccountBlock<'_>,
    ) -> Result<(), ChainError>;
}
