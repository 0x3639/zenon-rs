//! Sends pending blocks of users again (go-zenon-v1 `internal/protocol/rebroadcast.go`).
//!
//! A block is passed on when it is admitted, and only then. A peer that connects later does not get
//! it that way, nor does one that refused it at the price it had then. So after a momentum the
//! blocks that could have been in it and were not go out again.

use std::collections::hash_map::RandomState;
use std::collections::HashSet;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use tokio::sync::Notify;
use zenon_chain::momentum::MomentumStore;
use zenon_chain::{
    AccountPool, AcknowledgementRequirement, CacheStoreAt, Chain, ChainError,
    MomentumEventListener, UncommittedHeadPeek, UncommittedHeadRef,
};
use zenon_common::params::DEFAULT_MAX_BASE_PLASMA_IN_MOMENTUM;
use zenon_common::storage::KvRead;
use zenon_common::sync::{lock_rank, Mutex};
use zenon_common::types::{Address, Hash, HashHeight, ZERO_ADDRESS};
use zenon_nom::{account_block_rlp_length, AccountBlock, DetailedMomentum, Momentum};
use zenon_pow::DynamicPlasma;

use crate::error::ProtocolError;
use crate::handler::ProtocolManager;
use crate::interfaces::SyncState;
use crate::peer::broadcast_fanout;
use crate::peer_broadcast::BroadcastMsg;
use crate::protocol::TX_MSG;
use crate::tx_batcher::{
    join, EncodedTx, MAX_LIST_HEADER_BYTES, TX_BATCH_MAX_BLOCKS, TX_BATCH_MAX_BYTES,
};

/// The momentums a block has been pending for before it is sent again
/// (`RebroadcastMinPendingMomentums`).
const MIN_PENDING_MOMENTUMS: u64 = 2;

/// The same before `DynamicPlasmaSpork` (`RebroadcastMinPendingMomentumsPreDP`).
const MIN_PENDING_MOMENTUMS_BEFORE_SPORK: u64 = 6;

/// The momentums between the first time a block is sent again and the second. The pause doubles
/// each time (`RebroadcastBaseCooldownMomentums`).
const BASE_COOLDOWN_MOMENTUMS: u64 = 3;

/// The longest pause (`RebroadcastMaxCooldownMomentums`).
const MAX_COOLDOWN_MOMENTUMS: u64 = 24;

/// How often the oldest pending block of an account is sent again (`MaxRebroadcastAttempts`).
const MAX_ATTEMPTS: u8 = 16;

/// What a message, and every block in it, counts for besides the blocks
/// (`outerRLPHeaderOverhead`).
const MESSAGE_HEADER_BYTES: usize = 5;

/// What one pass sends at most. It grows with the capacity of a momentum, which the plasma
/// contract can raise above the default (`rebroadcastPassLimits`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Limits {
    blocks_per_account: usize,
    blocks: usize,
    bytes: usize,
}

impl Limits {
    fn new(max_base_plasma: u64) -> Self {
        let scale = (max_base_plasma / DEFAULT_MAX_BASE_PLASMA_IN_MOMENTUM).clamp(1, 16) as usize;
        Self {
            blocks_per_account: 8 * scale.min(8),
            blocks: 64 * scale,
            bytes: 256 * 1024 * scale.min(4),
        }
    }
}

/// The pause after a block was sent again `attempts` times (`rebroadcastCooldown`).
fn cooldown(attempts: u8) -> u64 {
    match attempts {
        0 => 0,
        _ => (BASE_COOLDOWN_MOMENTUMS << (attempts - 1).min(10)).min(MAX_COOLDOWN_MOMENTUMS),
    }
}

/// How the price changed since the block was last looked at.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct PriceChange {
    /// It is lower now, whatever the block pays.
    dropped: bool,
    /// The block pays it now and did not before.
    reached: bool,
}

/// Whether the oldest pending block of an account is due at `frontier`
/// (`isHeadEligibleForRebroadcast`).
fn is_due(head: &UncommittedHeadPeek, frontier: u64, min_pending: u64, price: PriceChange) -> bool {
    let attempts = head.rebroadcast_attempts;
    let last_sent = head.rebroadcast_last_sent;
    if attempts >= MAX_ATTEMPTS {
        return false;
    }
    if attempts > 0 && price.reached && frontier > last_sent {
        return true;
    }
    // Below the height it was last sent at, a rollback has taken away the momentums of the pause.
    if attempts == 0 || frontier < last_sent {
        let pending = frontier.saturating_sub(head.admitted_at_height);
        return pending > 0 && (price.dropped || price.reached || pending >= min_pending);
    }
    frontier - last_sent >= cooldown(attempts)
}

/// What a block has to pay to get into the next momentum, and what it had to pay for the frontier.
#[derive(Debug, Clone, Copy)]
struct Prices {
    next: DynamicPlasma,
    previous: Option<DynamicPlasma>,
}

impl Prices {
    /// The prices at the frontier of `store`, or `None` if `DynamicPlasmaSpork` is not active
    /// there.
    fn at<S: KvRead>(
        chain: &Chain,
        store: &MomentumStore<S>,
        frontier: &Momentum,
    ) -> Result<Option<Self>, ChainError> {
        let spork = chain.params().spork_ids.dynamic_plasma.spork_id;
        if !chain.spork_index().is_spork_active(&spork, frontier.height) {
            return Ok(None);
        }
        let next = DynamicPlasma::new_with_params(frontier, chain.params());
        let parent = store
            .get_momentum_by_height(frontier.height - 1)?
            .filter(|parent| parent.hash == frontier.previous_hash);
        let previous = parent.map(|parent| DynamicPlasma::new_with_params(&parent, chain.params()));
        Ok(Some(Self { next, previous }))
    }
}

fn is_lower(price: &DynamicPlasma, than: &DynamicPlasma) -> bool {
    price.fusion_price() < than.fusion_price() || price.work_price() < than.work_price()
}

/// Pending blocks that are due.
#[derive(Debug, Default)]
pub struct DueBlocks {
    /// The oldest blocks of each account, in order.
    pub blocks: Vec<AccountBlock>,
    /// Whether a message may have more than one of them.
    batched: bool,
    /// The first block of each account, which the attempts are counted for.
    heads: Vec<UncommittedHeadRef>,
    height: u64,
}

struct Progress {
    /// The frontier of the last pass, and the price there.
    last: Option<(HashHeight, DynamicPlasma)>,
    /// The account that was sent last. The next pass begins with the one behind it.
    cursor: Address,
}

/// Chooses the pending blocks that are sent again (`txRebroadcaster`).
pub(crate) struct Rebroadcaster {
    chain: Arc<Chain>,
    /// A leaf lock.
    progress: Mutex<Progress>,
    listener: Mutex<Option<Arc<dyn MomentumEventListener>>>,
}

/// Wakes whoever sends the blocks that are due (`rebroadcastMomentumListener`).
struct MomentumWaker {
    pool: Arc<AccountPool>,
    wake: Arc<Notify>,
}

impl MomentumEventListener for MomentumWaker {
    fn insert_momentum(&self, _detailed: &DetailedMomentum) {
        if self.pool.has_any_uncommitted_user_blocks() {
            self.wake.notify_one();
        }
    }

    fn delete_momentum(&self, _detailed: &DetailedMomentum) {}
}

impl Rebroadcaster {
    pub(crate) fn new(chain: Arc<Chain>) -> Self {
        let progress = Progress {
            last: None,
            cursor: ZERO_ADDRESS,
        };
        Self {
            chain,
            progress: Mutex::with_rank(progress, lock_rank::L6),
            listener: Mutex::with_rank(None, lock_rank::L6),
        }
    }

    /// Notifies `wake`, and nobody else any more, after a momentum that leaves blocks of users
    /// pending.
    pub(crate) fn notify_after_momentum(&self, wake: Option<Arc<Notify>>) {
        let new = wake.map(|wake| {
            let pool = self.chain.account_pool();
            Arc::new(MomentumWaker { pool, wake }) as Arc<dyn MomentumEventListener>
        });
        let old = std::mem::replace(&mut *self.listener.lock(), new.clone());
        if let Some(old) = old {
            self.chain.unregister(&old);
        }
        if let Some(new) = new {
            self.chain.register(new);
        }
    }

    /// The blocks that are due at the frontier (`RebroadcastEligibleTxs`).
    pub(crate) fn due_blocks(&self) -> Result<DueBlocks, ChainError> {
        let pool = self.chain.account_pool();
        if !pool.has_any_uncommitted_user_blocks() || pool.reorg_window_open() {
            return Ok(DueBlocks::default());
        }
        let Some(store) = self.chain.get_frontier_momentum_store() else {
            return Ok(DueBlocks::default());
        };
        let Some(frontier) = store.get_frontier_momentum()? else {
            return Ok(DueBlocks::default());
        };
        let height = frontier.height;
        let prices = Prices::at(&self.chain, &store, &frontier)?;
        let (limits, min_pending) = match prices {
            Some(_) => {
                let max_base_plasma = store
                    .get_plasma_variables()
                    .map_or(0, |variables| variables.max_base_plasma_in_momentum);
                (Limits::new(max_base_plasma), MIN_PENDING_MOMENTUMS)
            }
            None => (Limits::new(0), MIN_PENDING_MOMENTUMS_BEFORE_SPORK),
        };

        let chain = Arc::clone(&self.chain);
        let cache_at: CacheStoreAt = Arc::new(move |id| chain.get_cache_store(id));
        let mut recency = AcknowledgementRequirement::new(
            Some(store.clone()),
            Some(cache_at),
            self.chain.params(),
        )?;

        // The prices the blocks were measured against before: one momentum ago, and in the last
        // pass, which may be longer ago. A second pass at the same frontier has seen no change.
        let next = DynamicPlasma::new_with_params(&frontier, self.chain.params());
        let (last, cursor) = {
            let mut progress = self.progress.lock();
            let last = progress.last.replace((frontier.identifier(), next));
            (last, progress.cursor)
        };
        let is_new = last.is_none_or(|(seen, _)| seen != frontier.identifier());
        let last = last.filter(|(seen, _)| seen.height < height);
        let before = match prices {
            Some(prices) if is_new => [prices.previous, last.map(|(_, price)| price)],
            _ => [None, None],
        };
        let dropped = before.iter().flatten().any(|price| is_lower(&next, price));

        let pays = |block: &AccountBlock| prices.is_none_or(|p| p.next.valid_price(block));
        // The pool may not have heard of this frontier yet, or it could not read what a block has
        // to acknowledge.
        let mut is_open = |block: &AccountBlock| {
            let is_recent = recency
                .as_mut()
                .is_none_or(|recency| recency.check(block).is_ok());
            let confirmed_at = store.get_block_confirmation_height(block.hash);
            is_recent && !confirmed_at.is_ok_and(|height| height != 0)
        };

        let addresses = pool.get_all_uncommitted_user_addresses();
        let start = addresses.partition_point(|address| *address <= cursor);
        let (behind, first) = addresses.split_at(start);
        let mut due = DueBlocks {
            batched: prices.is_some(),
            height,
            ..DueBlocks::default()
        };
        let mut bytes = MESSAGE_HEADER_BYTES;
        for &address in first.iter().chain(behind) {
            // Most accounts are not due: do not copy their blocks to find that out.
            let Some(head) = pool.peek_uncommitted_user_head(address) else {
                continue;
            };
            let screened = AccountBlock {
                address,
                hash: head.hash,
                momentum_acknowledged: head.momentum_acknowledged,
                fused_plasma: head.fused_plasma,
                difficulty: head.difficulty,
                base_plasma: head.base_plasma,
                ..AccountBlock::default()
            };
            let reached = before.iter().flatten().any(|p| !p.valid_price(&screened));
            let change = PriceChange { dropped, reached };
            if !is_due(&head, height, min_pending, change)
                || !pays(&screened)
                || !is_open(&screened)
            {
                continue;
            }

            let pending = pool.snapshot_uncommitted_user_blocks(address, limits.blocks_per_account);
            if pending
                .first()
                .is_none_or(|first| first.block.hash != head.hash)
            {
                continue;
            }
            let mut is_first = true;
            for pending in pending {
                let block = pending.block;
                if due.blocks.len() >= limits.blocks {
                    return Ok(due);
                }
                if !is_first && !(pays(&block) && is_open(&block)) {
                    break;
                }
                let Ok(size) = account_block_rlp_length(&block) else {
                    break;
                };
                let size = size + MESSAGE_HEADER_BYTES;
                if MESSAGE_HEADER_BYTES + size > limits.bytes {
                    break;
                }
                if bytes + size > limits.bytes {
                    return Ok(due);
                }
                bytes += size;
                if std::mem::take(&mut is_first) {
                    due.heads.push(UncommittedHeadRef {
                        address,
                        hash: head.hash,
                    });
                }
                due.blocks.push(block);
            }
        }
        Ok(due)
    }

    /// Counts an attempt for the accounts whose first block has reached a peer, and has the next
    /// pass begin behind the last of them.
    pub(crate) fn sent(&self, due: &DueBlocks, reached: &dyn Fn(&Hash) -> bool) {
        let heads: Vec<UncommittedHeadRef> = due
            .heads
            .iter()
            .filter(|head| reached(&head.hash))
            .copied()
            .collect();
        let Some(last) = heads.last() else {
            return;
        };
        self.progress.lock().cursor = last.address;
        self.chain
            .account_pool()
            .record_uncommitted_head_rebroadcasts(&heads, due.height, MAX_ATTEMPTS);
    }
}

impl ProtocolManager {
    /// Sends the pending blocks that are due to some of the peers, also to those that had them
    /// before, and returns how many reached one (`RebroadcastEligibleTxs`).
    pub fn rebroadcast_due_blocks(&self) -> usize {
        if self.peers.is_empty() {
            return 0;
        }
        let sync = self.sync_info();
        if sync.state == SyncState::Syncing
            && sync.target_height > sync.current_height.saturating_add(1)
        {
            return 0;
        }
        let due = self.txpool.due_blocks();
        let batched = due.batched && self.chainman.dynamic_plasma_active();
        let reached = self.send_again(&due.blocks, batched);
        self.txpool.sent_again(&due, &|hash| reached.contains(hash));
        reached.len()
    }

    /// Offers `blocks` to as many peers as get a new momentum in full, to others each time, and
    /// returns the ones a peer took. A peer whose queue is half full is left alone: it has the
    /// new blocks to read first (`rebroadcastTxsWithDelivery`).
    pub(crate) fn send_again(
        &self,
        blocks: &[AccountBlock],
        batched: bool,
    ) -> HashSet<Hash, RandomState> {
        let mut reached = HashSet::default();
        let txs: Vec<EncodedTx> = blocks.iter().filter_map(EncodedTx::new).collect();
        let messages = if batched {
            messages_by_estimate(&txs)
        } else {
            txs.chunks(1).map(join).collect()
        };
        if messages.is_empty() {
            return reached;
        }
        let mut peers = self.peers.all();
        let targets = broadcast_fanout(peers.len());
        let mut first = 0;
        if targets < peers.len() {
            peers.sort_unstable_by(|a, b| a.id.cmp(&b.id));
            let served = self.served_again.fetch_add(targets, Ordering::Relaxed);
            first = served % peers.len();
        }
        for peer in peers.iter().cycle().skip(first).take(targets) {
            for (hashes, message) in &messages {
                let message = BroadcastMsg::new(TX_MSG, Arc::clone(message));
                if !peer.offer_transactions(hashes, message) {
                    break;
                }
                reached.extend(hashes);
            }
        }
        reached
    }

    /// Runs [`Self::rebroadcast_due_blocks`] after every momentum that leaves blocks of users
    /// pending (`runTxRebroadcaster`).
    pub(crate) async fn rebroadcast_loop(self: Arc<Self>, wake: Arc<Notify>) {
        loop {
            tokio::select! {
                biased;
                () = self.quit_sync.cancelled() => return,
                () = wake.notified() => {}
            }
            let pm = Arc::clone(&self);
            let pass = tokio::task::spawn_blocking(move || pm.rebroadcast_due_blocks()).await;
            if let Err(join_err) = pass {
                if join_err.is_panic() {
                    (self.fatal)(
                        "protocol rebroadcast task panicked",
                        &ProtocolError::msg(format!("rebroadcast_due_blocks panicked: {join_err}")),
                    );
                    return;
                }
            }
        }
    }
}

/// One message for a pass of the usual size. A larger pass, which a raised capacity allows, is cut
/// by the estimated sizes of the blocks.
fn messages_by_estimate(txs: &[EncodedTx]) -> Vec<(Vec<Hash>, Arc<[u8]>)> {
    let mut messages = Vec::new();
    let mut rest = txs;
    while !rest.is_empty() {
        let mut count = rest.len();
        if txs.len() > TX_BATCH_MAX_BLOCKS {
            let mut bytes = MAX_LIST_HEADER_BYTES;
            count = rest
                .iter()
                .take(TX_BATCH_MAX_BLOCKS)
                .take_while(|tx| {
                    let is_first = bytes == MAX_LIST_HEADER_BYTES;
                    bytes += tx.estimated_bytes;
                    is_first || bytes <= TX_BATCH_MAX_BYTES
                })
                .count();
        }
        let (message, later) = rest.split_at(count);
        messages.push(join(message));
        rest = later;
    }
    messages
}

#[cfg(test)]
pub(crate) mod tests;
