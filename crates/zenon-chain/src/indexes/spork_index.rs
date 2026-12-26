//! O(1) materialized protocol-spork index (`SporkIndex`, rank `L6`).
//!
//! - `frontier_mask: AtomicU64`: lock-free raw active bitmask at the current frontier (`~2 ns`,
//!   zero allocations, NO legacy implication ladder).
//! - `table: RwLock<SporkTable>` (`L6`): full map of defined sporks with delayed-activation
//!   `cache_active_height` (matching `ChainCache` & Bend `pool_recency` B2/B5) + 512-height undo ring.
//! - `libp2p_tx: tokio::sync::watch::Sender<bool>`: notifies P2P listeners on `LIBP2P_SPORK`
//!   frontier transitions strictly after releasing `L6`.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use tokio::sync::watch;
use zenon_abi::abi::{AbiValue, FromAbiValue};
use zenon_abi::definition::{Spork, ABI_SPORK, SPORK_INFO_PREFIX, SPORK_INFO_VARIABLE_NAME};
use zenon_common::bytes::try_bytes_to_uint64;
use zenon_common::params::ProtocolParams;
use zenon_common::sync::{lock_rank, RwLock};
use zenon_common::types::{Hash, HASH_SIZE, SPORK_CONTRACT};
use zenon_store::{FrontierView, Patch, StateView, TableId};

use super::{can_unwind_ring, contract_var_prefix, CONTRACT_VAR_PREFIX_LEN};
use crate::error::ChainError;

/// Maximum rollback depth rewound in-place via the undo ring before full bootstrap fallback.
pub const SPORK_UNDO_DEPTH: usize = 512;

/// Bit positions in [`SporkIndex::frontier_mask`] and [`SporkIndex::effective_embedded_mask`].
pub const BIT_ACCELERATOR: u64 = 1 << 0;
pub const BIT_HTLC: u64 = 1 << 1;
pub const BIT_PTLC: u64 = 1 << 2;
pub const BIT_BRIDGE_AND_LIQUIDITY: u64 = 1 << 3;
pub const BIT_LIBP2P: u64 = 1 << 4;
pub const BIT_DYNAMIC_PLASMA: u64 = 1 << 5;
pub const BIT_EMBEDDED_REFUND: u64 = 1 << 6;
pub const BIT_EPOCH_REWARD_TERMS: u64 = 1 << 7;

const SPORK_NOM_PREFIX: [u8; CONTRACT_VAR_PREFIX_LEN] =
    contract_var_prefix(SPORK_CONTRACT, SPORK_INFO_PREFIX);
const SPORK_CACHE_PREFIX: [u8; 2] = [4, 0];
const SPORK_CACHE_KEY_LEN: usize = 2 + HASH_SIZE + 8;

/// Materialized entry for one on-chain spork with its earliest `ChainCache` activation height.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SporkEntry {
    pub spork: Spork,
    /// Earliest height where `activated == true` was written (`u64::MAX` if inactive; `0` when
    /// bootstrapped from `NomState` with no `TableId::ChainCache` records).
    pub cache_active_height: u64,
}

impl SporkEntry {
    /// Returns `true` iff enforced and cache-active at `height` (enforcing `height > 1`).
    #[inline]
    pub fn is_active_at(&self, expected_id: &Hash, height: u64) -> bool {
        height > 1
            && self.spork.activated
            && self.spork.id == *expected_id
            && self.spork.enforcement_height <= height
            && self.cache_active_height <= height
    }
}

struct SporkUndo {
    height: u64,
    prev_frontier_height: u64,
    changes: Vec<(Hash, Option<SporkEntry>)>,
}

struct SporkTable {
    frontier_height: u64,
    sporks: HashMap<Hash, SporkEntry>,
    undo: VecDeque<SporkUndo>,
}

impl SporkTable {
    fn new() -> Self {
        Self {
            frontier_height: 0,
            sporks: HashMap::new(),
            undo: VecDeque::new(),
        }
    }

    fn compute_raw_mask(&self, height: u64, params: &ProtocolParams) -> u64 {
        let mut mask = 0u64;
        for (id, entry) in &self.sporks {
            if entry.is_active_at(id, height) {
                if let Some(bit) = spork_bit_for_params(params, id) {
                    mask |= bit;
                }
            }
        }
        mask
    }
}

/// O(1) materialized protocol-spork index (`L6` leaf lock + lock-free atomic frontier mask).
pub struct SporkIndex {
    params: Arc<ProtocolParams>,
    frontier_mask: AtomicU64,
    frontier_height: AtomicU64,
    table: RwLock<SporkTable>,
    libp2p_tx: watch::Sender<bool>,
}

impl Default for SporkIndex {
    fn default() -> Self {
        Self::new(Arc::new(ProtocolParams::default()))
    }
}

impl SporkIndex {
    /// Creates an empty [`SporkIndex`] bound to `params`.
    #[must_use]
    pub fn new(params: Arc<ProtocolParams>) -> Self {
        let (libp2p_tx, _) = watch::channel(false);
        Self {
            params,
            frontier_mask: AtomicU64::new(0),
            frontier_height: AtomicU64::new(0),
            table: RwLock::with_rank(SporkTable::new(), lock_rank::L6),
            libp2p_tx,
        }
    }

    #[inline]
    #[must_use]
    pub fn spork_bit_for(&self, id: &Hash) -> Option<u64> {
        spork_bit_for_params(&self.params, id)
    }

    /// Closes the legacy embedded implication ladder (`Htlc -> BridgeAndLiquidity -> Accelerator`).
    #[inline]
    #[must_use]
    pub const fn apply_legacy_implication_ladder(mut mask: u64) -> u64 {
        if (mask & BIT_HTLC) != 0 {
            mask |= BIT_BRIDGE_AND_LIQUIDITY;
        }
        if (mask & BIT_BRIDGE_AND_LIQUIDITY) != 0 {
            mask |= BIT_ACCELERATOR;
        }
        mask
    }

    #[inline]
    #[must_use]
    pub fn frontier_height(&self) -> u64 {
        self.frontier_height.load(Ordering::Acquire)
    }

    /// Raw active spork bitmask at the current frontier (1 atomic load, 0 locks, NO implication ladder).
    #[inline]
    #[must_use]
    pub fn frontier_mask(&self) -> u64 {
        self.frontier_mask.load(Ordering::Acquire)
    }

    /// Lock-free check (`~2 ns`, `0` allocs) whether raw spork `bit` is active at the frontier.
    #[inline]
    #[must_use]
    pub fn is_frontier_active(&self, bit: u64) -> bool {
        (self.frontier_mask.load(Ordering::Acquire) & bit) != 0
    }

    /// Raw spork check at `height` (height <= 1 -> `false`; enforces `enforcement_height` and
    /// `cache_active_height` without applying the legacy implication ladder).
    #[inline]
    #[must_use]
    pub fn is_spork_active(&self, id: &Hash, height: u64) -> bool {
        self.table
            .read()
            .sporks
            .get(id)
            .is_some_and(|e| e.is_active_at(id, height))
    }

    /// Embedded-contract spork mask at `height` WITH the legacy implication ladder (`height <= 1 -> 0`).
    #[must_use]
    pub fn effective_embedded_mask(&self, height: u64) -> u64 {
        let raw = self.table.read().compute_raw_mask(height, &self.params);
        Self::apply_legacy_implication_ladder(raw)
    }

    /// Subscribes to `LIBP2P_SPORK` frontier activation transitions.
    #[must_use]
    pub fn watch_libp2p_activation(&self) -> watch::Receiver<bool> {
        self.libp2p_tx.subscribe()
    }

    /// Returns all currently defined sporks sorted deterministically by `id`.
    #[must_use]
    pub fn all_sporks(&self) -> Vec<Spork> {
        let mut out: Vec<Spork> = self
            .table
            .read()
            .sporks
            .values()
            .map(|e| e.spork.clone())
            .collect();
        out.sort_by(|a, b| a.id.bytes().cmp(b.id.bytes()));
        out
    }

    /// Returns all spork IDs enforced at `height` (sorted ascending by `id`, empty for `height <= 1`).
    #[must_use]
    pub fn enforced_spork_ids_at(&self, height: u64) -> Vec<Hash> {
        if height <= 1 {
            return Vec::new();
        }
        let mut out: Vec<Hash> = self
            .table
            .read()
            .sporks
            .iter()
            .filter_map(|(id, e)| e.is_active_at(id, height).then_some(*id))
            .collect();
        out.sort_by(|a, b| a.bytes().cmp(b.bytes()));
        out
    }

    /// Returns `true` iff every active spork at `height` is implemented in `params`.
    #[must_use]
    pub fn got_all_active_sporks_implemented(&self, height: u64, params: &ProtocolParams) -> bool {
        self.check_active_sporks_implemented(height, params)
            .1
            .is_empty()
    }

    /// Detailed check matching Go `chain.GotAllActiveSporksImplemented` -> `(just_now, unimplemented)`.
    #[must_use]
    pub fn check_active_sporks_implemented(
        &self,
        height: u64,
        params: &ProtocolParams,
    ) -> (Option<Spork>, Vec<Spork>) {
        check_entries_implemented(self.table.read().sporks.values(), height, params)
    }

    /// Runs [`Self::check_active_sporks_implemented`] against the table as it would be after
    /// applying `patch` at `height`, without changing the index. Lets the momentum pool reject a
    /// momentum before publishing it (`validateSingleSporkBeforeCommitLocked`).
    pub fn probe_patch(
        &self,
        height: u64,
        patch: &Patch,
        params: &ProtocolParams,
    ) -> Result<(Option<Spork>, Vec<Spork>), ChainError> {
        let parsed = parse_spork_patch(patch)?;
        if parsed.is_empty() {
            return Ok(self.check_active_sporks_implemented(height, params));
        }
        let mut sporks = self.table.read().sporks.clone();
        for (key_id, next) in parsed {
            merge_spork_entry(&mut sporks, key_id, next, height);
        }
        Ok(check_entries_implemented(sporks.values(), height, params))
    }

    /// Rebuilds the index from `view` at `frontier_height` (recovering `cache_active_height` from
    /// `TableId::ChainCache` when populated).
    pub fn bootstrap_from_view(
        &self,
        view: &FrontierView,
        frontier_height: u64,
    ) -> Result<(), ChainError> {
        self.bootstrap_from_state_view(StateView::Frontier(view), frontier_height)
    }

    /// Rebuilds the index from any [`StateView`] at `frontier_height`.
    pub fn bootstrap_from_state_view(
        &self,
        view: StateView<'_>,
        frontier_height: u64,
    ) -> Result<(), ChainError> {
        let mut sporks = HashMap::new();
        for item in view.prefix_iter(TableId::NomState, &SPORK_NOM_PREFIX)? {
            let (key, val) = item?;
            let Some(key_id) = (!val.is_empty())
                .then(|| parse_spork_storage_key(&key))
                .flatten()
            else {
                continue;
            };
            let spork = parse_spork_record(&key_id, &val)?;
            let cache_active_height = if spork.activated {
                find_cache_active_height(view, &key_id, frontier_height)?
            } else {
                u64::MAX
            };
            sporks.insert(
                key_id,
                SporkEntry {
                    spork,
                    cache_active_height,
                },
            );
        }

        let new_mask = {
            let mut guard = self.table.write();
            guard.frontier_height = frontier_height;
            guard.sporks = sporks;
            guard.undo.clear();
            let mask = guard.compute_raw_mask(frontier_height, &self.params);
            self.frontier_height
                .store(frontier_height, Ordering::Release);
            self.frontier_mask.store(mask, Ordering::Release);
            mask
        };
        self.notify_libp2p(new_mask);
        Ok(())
    }

    /// Incrementally applies momentum `height`'s `NomState` [`Patch`] atomically.
    pub fn apply_patch(&self, height: u64, patch: &Patch) -> Result<(), ChainError> {
        let parsed = parse_spork_patch(patch)?;

        let new_mask = {
            let mut guard = self.table.write();
            let prev_frontier_height = guard.frontier_height;
            let mut changes = Vec::with_capacity(parsed.len());
            for (key_id, next_spork) in parsed {
                let prev = merge_spork_entry(&mut guard.sporks, key_id, next_spork, height);
                changes.push((key_id, prev));
            }
            guard.frontier_height = height;
            guard.undo.push_back(SporkUndo {
                height,
                prev_frontier_height,
                changes,
            });
            while guard.undo.len() > SPORK_UNDO_DEPTH {
                guard.undo.pop_front();
            }
            let mask = guard.compute_raw_mask(height, &self.params);
            self.frontier_height.store(height, Ordering::Release);
            self.frontier_mask.store(mask, Ordering::Release);
            mask
        };
        self.notify_libp2p(new_mask);
        Ok(())
    }

    /// Rewinds to `target_height` via the 512-height undo ring, falling back to `bootstrap_from_view`.
    pub fn unwind_to(
        &self,
        target_height: u64,
        base_view: &FrontierView,
    ) -> Result<(), ChainError> {
        self.unwind_to_state_view(target_height, StateView::Frontier(base_view))
    }

    /// Rewinds to `target_height` via the 512-height undo ring, falling back to `base_view`.
    pub fn unwind_to_state_view(
        &self,
        target_height: u64,
        base_view: StateView<'_>,
    ) -> Result<(), ChainError> {
        let maybe_mask = {
            let mut guard = self.table.write();
            if target_height >= guard.frontier_height {
                return Ok(());
            }
            if can_unwind_ring(&guard.undo, guard.frontier_height, target_height, |u| {
                (u.height, u.prev_frontier_height)
            }) {
                while guard.undo.back().is_some_and(|b| b.height > target_height) {
                    let undo = guard.undo.pop_back().expect("checked back");
                    for (id, prev) in undo.changes.into_iter().rev() {
                        match prev {
                            Some(e) => {
                                guard.sporks.insert(id, e);
                            }
                            None => {
                                guard.sporks.remove(&id);
                            }
                        }
                    }
                    guard.frontier_height = undo.prev_frontier_height;
                }
                let mask = guard.compute_raw_mask(target_height, &self.params);
                self.frontier_height.store(target_height, Ordering::Release);
                self.frontier_mask.store(mask, Ordering::Release);
                Some(mask)
            } else {
                None
            }
        };
        match maybe_mask {
            Some(mask) => {
                self.notify_libp2p(mask);
                Ok(())
            }
            None => self.bootstrap_from_state_view(base_view, target_height),
        }
    }

    #[inline]
    fn notify_libp2p(&self, raw_mask: u64) {
        let active = (raw_mask & BIT_LIBP2P) != 0;
        self.libp2p_tx.send_if_modified(|cur| {
            let changed = *cur != active;
            *cur = active;
            changed
        });
    }
}

#[inline]
fn spork_bit_for_params(params: &ProtocolParams, id: &Hash) -> Option<u64> {
    let ids = &params.spork_ids;
    [
        (&ids.accelerator.spork_id, BIT_ACCELERATOR),
        (&ids.htlc.spork_id, BIT_HTLC),
        (&ids.ptlc.spork_id, BIT_PTLC),
        (&ids.bridge_and_liquidity.spork_id, BIT_BRIDGE_AND_LIQUIDITY),
        (&ids.libp2p.spork_id, BIT_LIBP2P),
        (&ids.dynamic_plasma.spork_id, BIT_DYNAMIC_PLASMA),
        (&ids.embedded_refund.spork_id, BIT_EMBEDDED_REFUND),
        (&ids.epoch_reward_terms.spork_id, BIT_EPOCH_REWARD_TERMS),
    ]
    .into_iter()
    .find_map(|(known, bit)| (*known == *id).then_some(bit))
}

#[inline]
fn parse_spork_storage_key(key: &[u8]) -> Option<Hash> {
    let rest = key.strip_prefix(&SPORK_NOM_PREFIX)?;
    (rest.len() == HASH_SIZE)
        .then(|| Hash::from_bytes(rest).ok())
        .flatten()
}

/// Decodes every spork write in a `NomState` patch (`None` = the entry is deleted).
fn parse_spork_patch(patch: &Patch) -> Result<Vec<(Hash, Option<Spork>)>, ChainError> {
    let mut parsed = Vec::new();
    for (key, val) in patch.iter() {
        if let Some(key_id) = parse_spork_storage_key(key) {
            let spork = match val {
                Some(bytes) if !bytes.is_empty() => Some(parse_spork_record(&key_id, bytes)?),
                _ => None,
            };
            parsed.push((key_id, spork));
        }
    }
    Ok(parsed)
}

/// Applies one spork write made at `height`, returning the entry it replaced.
fn merge_spork_entry(
    sporks: &mut HashMap<Hash, SporkEntry>,
    key_id: Hash,
    next: Option<Spork>,
    height: u64,
) -> Option<SporkEntry> {
    let Some(spork) = next else {
        return sporks.remove(&key_id);
    };
    let cache_active_height = if spork.activated {
        match sporks.get(&key_id) {
            Some(prev) if prev.spork.activated => prev.cache_active_height.min(height),
            _ => height,
        }
    } else {
        u64::MAX
    };
    sporks.insert(
        key_id,
        SporkEntry {
            spork,
            cache_active_height,
        },
    )
}

fn check_entries_implemented<'a>(
    entries: impl Iterator<Item = &'a SporkEntry>,
    height: u64,
    params: &ProtocolParams,
) -> (Option<Spork>, Vec<Spork>) {
    if height == 0 {
        return (None, Vec::new());
    }
    let mut entries: Vec<&SporkEntry> = entries.collect();
    entries.sort_by(|a, b| a.spork.id.bytes().cmp(b.spork.id.bytes()));
    let (mut just_now, mut unimplemented) = (None, Vec::new());
    for entry in entries {
        let s = &entry.spork;
        if s.activated && entry.cache_active_height <= height {
            if s.enforcement_height <= height && !params.is_spork_implemented(&s.id) {
                unimplemented.push(s.clone());
            }
            if s.enforcement_height == height {
                just_now = Some(s.clone());
            }
        }
    }
    (just_now, unimplemented)
}

/// Decodes the spork stored under `key_id`, which has to be its own id.
fn parse_spork_record(key_id: &Hash, data: &[u8]) -> Result<Spork, ChainError> {
    let spork = try_parse_spork_info(data)?;
    if spork.id != *key_id {
        return Err(ChainError::Other(format!(
            "chain: invalid spork record encoding: key id {key_id} != payload id {}",
            spork.id
        )));
    }
    Ok(spork)
}

fn try_parse_spork_info(data: &[u8]) -> Result<Spork, ChainError> {
    let vals = ABI_SPORK
        .unpack_variable(SPORK_INFO_VARIABLE_NAME, data)
        .map_err(|e| ChainError::Other(format!("spork index: decode sporkInfo: {e}")))?;
    let [id, name, description, activated, enforcement_height]: [AbiValue; 5] = vals
        .try_into()
        .map_err(|_| ChainError::Other("spork index: unexpected sporkInfo field count".into()))?;
    let map_err = |e| ChainError::Other(format!("spork index: bad field: {e}"));
    Ok(Spork {
        id: Hash::from_abi(id).map_err(map_err)?,
        name: FromAbiValue::from_abi(name).map_err(map_err)?,
        description: FromAbiValue::from_abi(description).map_err(map_err)?,
        activated: bool::from_abi(activated).map_err(map_err)?,
        enforcement_height: u64::from_abi(enforcement_height).map_err(map_err)?,
    })
}

fn find_cache_active_height(
    view: StateView<'_>,
    spork_id: &Hash,
    frontier_height: u64,
) -> Result<u64, ChainError> {
    let mut prefix = [0u8; 2 + HASH_SIZE];
    prefix[..2].copy_from_slice(&SPORK_CACHE_PREFIX);
    prefix[2..].copy_from_slice(spork_id.bytes());

    let mut active_since: Option<u64> = None;
    for item in view.prefix_iter(TableId::ChainCache, &prefix)? {
        let (key, val) = item?;
        if key.len() != SPORK_CACHE_KEY_LEN {
            continue;
        }
        let Some(h) = try_bytes_to_uint64(&key[2 + HASH_SIZE..]) else {
            continue;
        };
        if h > frontier_height {
            break;
        }
        if val.is_empty() {
            active_since = None;
            continue;
        }
        let spork = try_parse_spork_info(&val)?;
        if spork.activated && spork.id == *spork_id {
            active_since.get_or_insert(h);
        } else {
            active_since = None;
        }
    }
    Ok(active_since.unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indexes::test_util::TestStore;
    use zenon_abi::abi::GoString;
    use zenon_common::types::{
        HashHeight, ACCELERATOR_SPORK, BRIDGE_AND_LIQUIDITY_SPORK, DYNAMIC_PLASMA_SPORK,
        HTLC_SPORK, LIBP2P_SPORK,
    };
    use zenon_store::MomentumCommitInput;

    fn make_spork(id: Hash, activated: bool, enforcement_height: u64) -> Spork {
        Spork {
            id,
            name: GoString::from("test-spork"),
            description: GoString::from("desc"),
            activated,
            enforcement_height,
        }
    }

    fn spork_nom_key(id: Hash) -> Vec<u8> {
        let mut key = SPORK_NOM_PREFIX.to_vec();
        key.extend_from_slice(id.bytes());
        key
    }

    fn spork_cache_key(id: Hash, height: u64) -> Vec<u8> {
        let mut key = Vec::with_capacity(SPORK_CACHE_KEY_LEN);
        key.extend_from_slice(&SPORK_CACHE_PREFIX);
        key.extend_from_slice(id.bytes());
        key.extend_from_slice(&height.to_be_bytes());
        key
    }

    #[test]
    fn height_one_guard_and_delayed_activation_parity() {
        let idx = SporkIndex::default();
        let dp = DYNAMIC_PLASMA_SPORK.spork_id;

        let mut p1 = Patch::new();
        p1.put(&spork_nom_key(dp), &make_spork(dp, true, 0).data());
        idx.apply_patch(1, &p1).unwrap();
        assert_eq!(idx.frontier_height(), 1);
        assert_eq!(idx.frontier_mask(), 0);
        assert!(!idx.is_frontier_active(BIT_DYNAMIC_PLASMA));
        assert!(!idx.is_spork_active(&dp, 1));
        assert_eq!(idx.effective_embedded_mask(1), 0);

        idx.apply_patch(2, &Patch::new()).unwrap();
        assert!(idx.is_frontier_active(BIT_DYNAMIC_PLASMA));
        assert!(idx.is_spork_active(&dp, 2));
        assert!(!idx.is_spork_active(&dp, 1));

        let htlc = HTLC_SPORK.spork_id;
        let mut p95 = Patch::new();
        p95.put(&spork_nom_key(htlc), &make_spork(htlc, true, 90).data());
        idx.apply_patch(95, &p95).unwrap();

        assert!(!idx.is_spork_active(&htlc, 90));
        assert!(!idx.is_spork_active(&htlc, 92));
        assert!(!idx.is_spork_active(&htlc, 94));
        assert!(idx.is_spork_active(&htlc, 95));
        assert!(idx.is_spork_active(&htlc, 100));
    }

    #[test]
    fn spork_stored_under_another_id_is_refused() {
        let (key, id) = (HTLC_SPORK.spork_id, DYNAMIC_PLASMA_SPORK.spork_id);
        let refused =
            format!("chain: invalid spork record encoding: key id {key} != payload id {id}");
        let mut patch = Patch::new();
        patch.put(&spork_nom_key(key), &make_spork(id, true, 0).data());

        let idx = SporkIndex::default();
        idx.apply_patch(1, &Patch::new()).unwrap();
        assert_eq!(idx.apply_patch(2, &patch).unwrap_err().to_string(), refused);
        assert_eq!(idx.frontier_height(), 1);
        assert!(idx.enforced_spork_ids_at(2).is_empty());

        let mut ts = TestStore::open();
        ts.store
            .stage_momentum(MomentumCommitInput {
                identifier: HashHeight::new(Hash::new(b"m1"), 1),
                momentum_proto: vec![],
                nom_patch: patch,
                chain_cache_patch: Patch::new(),
                consensus_ops: vec![],
                meta_ops: vec![],
            })
            .unwrap();
        ts.store.drain().unwrap();
        let view = ts.store.frontier_view();
        assert_eq!(
            idx.bootstrap_from_view(&view, 1).unwrap_err().to_string(),
            refused
        );
    }

    #[test]
    fn raw_vs_legacy_implication_ladder_separation() {
        let idx = SporkIndex::default();
        let htlc = HTLC_SPORK.spork_id;
        let bridge = BRIDGE_AND_LIQUIDITY_SPORK.spork_id;
        let accel = ACCELERATOR_SPORK.spork_id;

        let mut p = Patch::new();
        p.put(&spork_nom_key(htlc), &make_spork(htlc, true, 10).data());
        idx.apply_patch(10, &p).unwrap();

        assert!(idx.is_frontier_active(BIT_HTLC));
        assert!(!idx.is_frontier_active(BIT_BRIDGE_AND_LIQUIDITY));
        assert!(!idx.is_frontier_active(BIT_ACCELERATOR));
        assert!(idx.is_spork_active(&htlc, 10));
        assert!(!idx.is_spork_active(&bridge, 10));
        assert!(!idx.is_spork_active(&accel, 10));

        let eff = idx.effective_embedded_mask(10);
        assert_eq!(eff & BIT_HTLC, BIT_HTLC);
        assert_eq!(eff & BIT_BRIDGE_AND_LIQUIDITY, BIT_BRIDGE_AND_LIQUIDITY);
        assert_eq!(eff & BIT_ACCELERATOR, BIT_ACCELERATOR);

        assert_eq!(
            SporkIndex::apply_legacy_implication_ladder(BIT_BRIDGE_AND_LIQUIDITY),
            BIT_BRIDGE_AND_LIQUIDITY | BIT_ACCELERATOR
        );
    }

    #[test]
    fn unwind_to_and_watch_libp2p_and_implemented_check() {
        let params = Arc::new(ProtocolParams::default());
        let idx = SporkIndex::new(Arc::clone(&params));
        let mut rx = idx.watch_libp2p_activation();
        assert!(!*rx.borrow());

        let libp2p = LIBP2P_SPORK.spork_id;
        let unknown = Hash::new(b"future-unimplemented-spork");

        idx.apply_patch(1, &Patch::new()).unwrap();
        let mut p2 = Patch::new();
        p2.put(&spork_nom_key(libp2p), &make_spork(libp2p, true, 4).data());
        idx.apply_patch(2, &p2).unwrap();
        assert!(!*rx.borrow());
        idx.apply_patch(3, &Patch::new()).unwrap();
        assert!(!*rx.borrow());
        assert!(!rx.has_changed().unwrap());

        idx.apply_patch(4, &Patch::new()).unwrap();
        assert!(rx.has_changed().unwrap());
        assert!(*rx.borrow_and_update());
        assert!(idx.is_frontier_active(BIT_LIBP2P));

        let mut p5 = Patch::new();
        p5.put(
            &spork_nom_key(unknown),
            &make_spork(unknown, true, 5).data(),
        );
        idx.apply_patch(5, &p5).unwrap();
        assert!(!idx.got_all_active_sporks_implemented(5, &params));
        assert!(idx.got_all_active_sporks_implemented(4, &params));

        idx.unwind_to_state_view(3, StateView::Empty).unwrap();
        assert_eq!(idx.frontier_height(), 3);
        assert!(idx.got_all_active_sporks_implemented(3, &params));
        assert!(!idx.is_frontier_active(BIT_LIBP2P));
        assert!(rx.has_changed().unwrap());
        assert!(!*rx.borrow_and_update());
    }

    #[test]
    fn bootstrap_from_view_recovers_delayed_cache_active_height_and_deep_unwind() {
        let mut ts = TestStore::open();
        let store = &mut ts.store;
        let htlc = HTLC_SPORK.spork_id;

        for h in 1..=5u64 {
            let mut nom_patch = Patch::new();
            let mut cache_patch = Patch::new();
            if h == 5 {
                let bytes = make_spork(htlc, true, 3).data();
                nom_patch.put(&spork_nom_key(htlc), &bytes);
                cache_patch.put(&spork_cache_key(htlc, h), &bytes);
            }
            let hh = HashHeight::new(Hash::new(&h.to_be_bytes()), h);
            store
                .stage_momentum(MomentumCommitInput {
                    identifier: hh,
                    momentum_proto: vec![],
                    nom_patch,
                    chain_cache_patch: cache_patch,
                    consensus_ops: vec![],
                    meta_ops: vec![],
                })
                .unwrap();
            store.drain().unwrap();
        }

        let view = store.frontier_view();
        let idx = SporkIndex::default();
        idx.bootstrap_from_view(&view, 5).unwrap();

        assert_eq!(idx.frontier_height(), 5);
        assert!(idx.is_frontier_active(BIT_HTLC));
        assert!(!idx.is_spork_active(&htlc, 3));
        assert!(!idx.is_spork_active(&htlc, 4));
        assert!(idx.is_spork_active(&htlc, 5));

        store.pop_to(4).unwrap();
        let view4 = store.frontier_view();
        idx.unwind_to(4, &view4).unwrap();
        assert_eq!(idx.frontier_height(), 4);
        assert!(!idx.is_frontier_active(BIT_HTLC));
        assert!(!idx.is_spork_active(&htlc, 4));
    }

    #[test]
    fn malformed_spork_patch_is_atomic() {
        let idx = SporkIndex::default();
        let dp = DYNAMIC_PLASMA_SPORK.spork_id;
        let mut bad = Patch::new();
        bad.put(&spork_nom_key(dp), &[0xde, 0xad, 0xbe]);
        assert!(idx.apply_patch(2, &bad).is_err());
        assert_eq!(idx.frontier_height(), 0);
        assert_eq!(idx.frontier_mask(), 0);
    }
}
