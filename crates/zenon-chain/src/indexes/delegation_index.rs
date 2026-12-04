//! O(1) incremental active-pillar and ZNN delegation weight index (`DelegationIndex`, rank `L6`).
//!
//! Replaces full-DB prefix scans across `PILLAR_CONTRACT` and `[0x08] || backer` ZNN balances
//! every 300s election tick (`ComputePillarDelegations`) with an incrementally maintained index:
//! - `active_pillars: HashMap<GoString, PillarEntry>` (`revoke_time == 0`)
//! - `backer_to_pillar: HashMap<Address, GoString>` + `pillar_backers: HashMap<GoString, HashSet<Address>>`
//! - delegator-scoped `znn_balances: HashMap<Address, U256>`
//! - materialized `pillar_weights: HashMap<GoString, I512>` (`docs/NUMERIC_BOUNDS.md` Site #71)
//! - bounded `512`-height `VecDeque<DelegationUndo>` ring + `4`-entry epoch delegation LRU cache.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use zenon_abi::abi::GoString;
use zenon_abi::definition::pillars::{
    parse_delegation_info, parse_pillar_info, PillarInfo, DELEGATION_INFO_KEY_PREFIX,
    PILLAR_INFO_KEY_PREFIX,
};
use zenon_common::bytes::bytes_to_u256;
use zenon_common::lru::LruMap;
use zenon_common::math::{I512, U256};
use zenon_common::sync::{lock_rank, RwLock};
use zenon_common::types::{
    sort_pdd_by_weight, Address, Hash, HashHeight, PillarDelegation, PillarDelegationDetail,
    ADDRESS_SIZE, HASH_SIZE, PILLAR_CONTRACT,
};
use zenon_store::{FrontierView, Patch, StateView, TableId};

use super::{
    can_unwind_ring, contract_var_prefix, CONTRACT_STORAGE_PREFIX_LEN, CONTRACT_VAR_PREFIX_LEN,
};
use crate::error::ChainError;

/// Maximum rollback depth rewound in-place via the undo ring before full bootstrap fallback.
pub const DELEGATION_UNDO_DEPTH: usize = 512;

/// Number of recent epoch delegation snapshots retained in [`DelegationIndex`].
pub const DELEGATION_EPOCH_CACHE_CAP: usize = 4;

const ACCOUNT_ZNN_BALANCE_TAG: u8 = 8;
const ZNN_BALANCE_KEY_LEN: usize = 1 + ADDRESS_SIZE;
const PILLAR_INFO_NOM_PREFIX: [u8; CONTRACT_VAR_PREFIX_LEN] =
    contract_var_prefix(PILLAR_CONTRACT, PILLAR_INFO_KEY_PREFIX[0]);
const DELEGATION_INFO_NOM_PREFIX: [u8; CONTRACT_VAR_PREFIX_LEN] =
    contract_var_prefix(PILLAR_CONTRACT, DELEGATION_INFO_KEY_PREFIX[0]);

/// Active pillar metadata tracked by [`DelegationIndex`] (active iff `revoke_time == 0`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PillarEntry {
    pub name: GoString,
    pub stake_address: Address,
    pub producer_address: Address,
    pub withdraw_address: Address,
}

impl From<&PillarInfo> for PillarEntry {
    #[inline]
    fn from(info: &PillarInfo) -> Self {
        Self {
            name: info.name.clone(),
            stake_address: info.stake_address,
            producer_address: info.block_producing_address,
            withdraw_address: info.reward_withdraw_address,
        }
    }
}

enum UndoOp {
    ActivePillar {
        name: GoString,
        prev: Option<PillarEntry>,
    },
    PillarKey {
        key_hash: Hash,
        prev: Option<GoString>,
    },
    Backer {
        backer: Address,
        prev_pillar: Option<GoString>,
        prev_balance: Option<U256>,
    },
}

struct DelegationUndo {
    height: u64,
    prev_frontier_id: HashHeight,
    ops: Vec<UndoOp>,
}

struct DelegationState {
    frontier_id: HashHeight,
    reorg_generation: u64,
    active_pillars: HashMap<GoString, PillarEntry>,
    pillar_key_to_name: HashMap<Hash, GoString>,
    backer_to_pillar: HashMap<Address, GoString>,
    pillar_backers: HashMap<GoString, HashSet<Address>>,
    znn_balances: HashMap<Address, U256>,
    pillar_weights: HashMap<GoString, I512>,
    undo: VecDeque<DelegationUndo>,
    epoch_delegations: LruMap<u64, Arc<[PillarDelegationDetail]>>,
}

impl DelegationState {
    fn new() -> Self {
        Self {
            frontier_id: HashHeight::ZERO,
            reorg_generation: 0,
            active_pillars: HashMap::new(),
            pillar_key_to_name: HashMap::new(),
            backer_to_pillar: HashMap::new(),
            pillar_backers: HashMap::new(),
            znn_balances: HashMap::new(),
            pillar_weights: HashMap::new(),
            undo: VecDeque::new(),
            epoch_delegations: LruMap::new(DELEGATION_EPOCH_CACHE_CAP),
        }
    }

    fn set_backer_state(
        &mut self,
        backer: Address,
        next_pillar: Option<GoString>,
        next_balance: Option<U256>,
        undo_ops: Option<&mut Vec<UndoOp>>,
    ) {
        let prev_pillar = self.backer_to_pillar.remove(&backer);
        let prev_balance = self.znn_balances.remove(&backer);
        if let Some(ref old_pillar) = prev_pillar {
            let old_bal = prev_balance.unwrap_or(U256::ZERO);
            if let Some(set) = self.pillar_backers.get_mut(old_pillar) {
                set.remove(&backer);
                if set.is_empty() {
                    self.pillar_backers.remove(old_pillar);
                }
            }
            adjust_pillar_weight(&mut self.pillar_weights, old_pillar, old_bal, false);
        }
        if let Some(ref new_pillar) = next_pillar {
            let new_bal = next_balance.unwrap_or(U256::ZERO);
            self.backer_to_pillar.insert(backer, new_pillar.clone());
            self.znn_balances.insert(backer, new_bal);
            self.pillar_backers
                .entry(new_pillar.clone())
                .or_default()
                .insert(backer);
            adjust_pillar_weight(&mut self.pillar_weights, new_pillar, new_bal, true);
        }
        if let Some(ops) = undo_ops {
            ops.push(UndoOp::Backer {
                backer,
                prev_pillar,
                prev_balance,
            });
        }
    }

    fn apply_undo_ops(&mut self, ops: Vec<UndoOp>) {
        for op in ops.into_iter().rev() {
            match op {
                UndoOp::ActivePillar { name, prev } => match prev {
                    Some(e) => {
                        self.active_pillars.insert(name, e);
                    }
                    None => {
                        self.active_pillars.remove(&name);
                    }
                },
                UndoOp::PillarKey { key_hash, prev } => match prev {
                    Some(n) => {
                        self.pillar_key_to_name.insert(key_hash, n);
                    }
                    None => {
                        self.pillar_key_to_name.remove(&key_hash);
                    }
                },
                UndoOp::Backer {
                    backer,
                    prev_pillar,
                    prev_balance,
                } => self.set_backer_state(backer, prev_pillar, prev_balance, None),
            }
        }
    }

    fn compute_pillar_delegations(&self) -> Vec<PillarDelegationDetail> {
        let mut details = Vec::with_capacity(self.active_pillars.len());
        for (raw_name, entry) in &self.active_pillars {
            let weight = self
                .pillar_weights
                .get(raw_name)
                .copied()
                .unwrap_or(I512::ZERO);
            let mut backers = HashMap::new();
            if let Some(addrs) = self.pillar_backers.get(raw_name) {
                backers.reserve(addrs.len());
                for &addr in addrs {
                    let bal = self.znn_balances.get(&addr).copied().unwrap_or(U256::ZERO);
                    backers.insert(addr, I512::from_uint(bal.widen::<8>()));
                }
            }
            details.push(PillarDelegationDetail {
                delegation: PillarDelegation {
                    name: entry.name.to_string(),
                    producing: entry.producer_address,
                    weight,
                },
                backers,
            });
        }
        sort_pdd_by_weight(&mut details);
        details
    }
}

/// O(1) incremental pillar & delegation weight index protected by an `L6` leaf [`RwLock`].
pub struct DelegationIndex {
    state: RwLock<DelegationState>,
}

impl Default for DelegationIndex {
    fn default() -> Self {
        Self::new()
    }
}

impl DelegationIndex {
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: RwLock::with_rank(DelegationState::new(), lock_rank::L6),
        }
    }

    /// Returns the exact canonical `(hash, height)` currently reflected by this index.
    #[inline]
    #[must_use]
    pub fn frontier_id(&self) -> HashHeight {
        self.state.read().frontier_id
    }

    #[inline]
    #[must_use]
    pub fn frontier_height(&self) -> u64 {
        self.state.read().frontier_id.height
    }

    #[inline]
    #[must_use]
    pub fn active_pillar_count(&self) -> usize {
        self.state.read().active_pillars.len()
    }

    #[must_use]
    pub fn active_pillars(&self) -> Vec<PillarEntry> {
        self.state.read().active_pillars.values().cloned().collect()
    }

    #[must_use]
    pub fn get_active_pillar(&self, name: &GoString) -> Option<PillarEntry> {
        self.state.read().active_pillars.get(name).cloned()
    }

    #[inline]
    #[must_use]
    pub fn backer_count(&self) -> usize {
        self.state.read().backer_to_pillar.len()
    }

    /// Computes sorted [`PillarDelegationDetail`] weights from in-RAM materialized state.
    #[must_use]
    pub fn compute_pillar_delegations(&self) -> Vec<PillarDelegationDetail> {
        self.state.read().compute_pillar_delegations()
    }

    /// Atomically verifies `frontier_id == expected` and computes sorted [`PillarDelegationDetail`]
    /// weights under the **exact same `L6` read lock**, preventing ABA sibling-reorg bleed.
    ///
    /// Returns `None` if the index's canonical `(hash, height)` does not equal `expected`.
    #[must_use]
    pub fn compute_pillar_delegations_if_frontier(
        &self,
        expected: HashHeight,
    ) -> Option<Vec<PillarDelegationDetail>> {
        let guard = self.state.read();
        if guard.frontier_id != expected {
            return None;
        }
        Some(guard.compute_pillar_delegations())
    }

    /// Computes sorted [`PillarDelegationDetail`] weights at exact canonical `id` under a **single
    /// `L6` read lock** without mutating the index (100% ABA-safe):
    ///
    /// - When `frontier_id == *id`: returns `compute_pillar_delegations()` in O(1).
    /// - When `id` matches a recent ancestor `prev_frontier_id` in the bounded `512`-height
    ///   `undo` ring (e.g. `H - 1` tick boundaries): walks back the exact `1..=K` reverse deltas
    ///   onto a lightweight temporary delta overlay (zero overlay allocations when all `K`
    ///   momentums had empty delegation deltas!) while verifying exact `(hash, height)` match.
    /// - Returns `None` if `id` is not at frontier or in the canonical undo ring (including any
    ///   sibling-fork hash at the same height).
    #[must_use]
    pub fn compute_pillar_delegations_at_id(
        &self,
        id: &HashHeight,
    ) -> Option<Vec<PillarDelegationDetail>> {
        let guard = self.state.read();
        if guard.frontier_id == *id {
            return Some(guard.compute_pillar_delegations());
        }
        if id.height == 0 || id.height >= guard.frontier_id.height {
            return None;
        }
        if !can_unwind_ring(&guard.undo, guard.frontier_id.height, id.height, |u| {
            (u.height, u.prev_frontier_id.height)
        }) {
            return None;
        }

        let mut steps = 0usize;
        let mut any_ops = false;
        let mut matched = false;
        for u in guard.undo.iter().rev() {
            steps += 1;
            if !u.ops.is_empty() {
                any_ops = true;
            }
            if u.prev_frontier_id.height == id.height {
                matched = u.prev_frontier_id == *id;
                break;
            }
        }
        if !matched {
            return None;
        }
        if !any_ops {
            return Some(guard.compute_pillar_delegations());
        }

        // Reconstruct exact state at `id` by overlaying the reverse `UndoOp`s onto `guard`
        // without mutating or cloning full maps.
        let mut active_pillars_ov: HashMap<&GoString, Option<&PillarEntry>> = HashMap::new();
        let mut backers_ov: HashMap<Address, Option<(&GoString, U256)>> = HashMap::new();
        for u in guard.undo.iter().rev().take(steps) {
            for op in u.ops.iter().rev() {
                match op {
                    UndoOp::ActivePillar { name, prev } => {
                        active_pillars_ov.insert(name, prev.as_ref());
                    }
                    UndoOp::PillarKey { .. } => {}
                    UndoOp::Backer {
                        backer,
                        prev_pillar,
                        prev_balance,
                    } => {
                        backers_ov.insert(
                            *backer,
                            prev_pillar
                                .as_ref()
                                .map(|p| (p, prev_balance.unwrap_or(U256::ZERO))),
                        );
                    }
                }
            }
        }

        let mut weight_deltas: HashMap<&GoString, I512> = HashMap::new();
        let mut removed_backers: HashMap<&GoString, HashSet<Address>> = HashMap::new();
        let mut added_backers: HashMap<&GoString, Vec<(Address, U256)>> = HashMap::new();
        for (&backer, &target_state) in &backers_ov {
            if let Some(cur_pillar) = guard.backer_to_pillar.get(&backer) {
                let cur_bal = guard
                    .znn_balances
                    .get(&backer)
                    .copied()
                    .unwrap_or(U256::ZERO);
                let delta = I512::from_uint(cur_bal.widen::<8>());
                let entry = weight_deltas.entry(cur_pillar).or_insert(I512::ZERO);
                *entry = entry
                    .checked_sub(delta)
                    .expect("delegation undo weight delta sub fits in I512");
                removed_backers
                    .entry(cur_pillar)
                    .or_default()
                    .insert(backer);
            }
            if let Some((tgt_pillar, tgt_bal)) = target_state {
                let delta = I512::from_uint(tgt_bal.widen::<8>());
                let entry = weight_deltas.entry(tgt_pillar).or_insert(I512::ZERO);
                *entry = entry
                    .checked_add(delta)
                    .expect("delegation undo weight delta add fits in I512");
                added_backers
                    .entry(tgt_pillar)
                    .or_default()
                    .push((backer, tgt_bal));
            }
        }

        let mut details = Vec::with_capacity(guard.active_pillars.len() + active_pillars_ov.len());
        let build_detail = |raw_name: &GoString, entry: &PillarEntry| -> PillarDelegationDetail {
            let base_w = guard
                .pillar_weights
                .get(raw_name)
                .copied()
                .unwrap_or(I512::ZERO);
            let delta_w = weight_deltas.get(raw_name).copied().unwrap_or(I512::ZERO);
            let weight = base_w
                .checked_add(delta_w)
                .expect("delegation weight fits in I512");
            let removed = removed_backers.get(raw_name);
            let added = added_backers.get(raw_name);
            let mut backers = HashMap::new();
            if let Some(addrs) = guard.pillar_backers.get(raw_name) {
                backers.reserve(addrs.len() + added.map_or(0, Vec::len));
                for &addr in addrs {
                    if removed.is_some_and(|r| r.contains(&addr)) {
                        continue;
                    }
                    let bal = guard.znn_balances.get(&addr).copied().unwrap_or(U256::ZERO);
                    backers.insert(addr, I512::from_uint(bal.widen::<8>()));
                }
            }
            if let Some(adds) = added {
                for &(addr, bal) in adds {
                    backers.insert(addr, I512::from_uint(bal.widen::<8>()));
                }
            }
            PillarDelegationDetail {
                delegation: PillarDelegation {
                    name: entry.name.to_string(),
                    producing: entry.producer_address,
                    weight,
                },
                backers,
            }
        };

        for (raw_name, entry) in &guard.active_pillars {
            if !active_pillars_ov.contains_key(raw_name) {
                details.push(build_detail(raw_name, entry));
            }
        }
        for (&raw_name, &ov_entry) in &active_pillars_ov {
            if let Some(entry) = ov_entry {
                details.push(build_detail(raw_name, entry));
            }
        }

        sort_pdd_by_weight(&mut details);
        Some(details)
    }

    #[must_use]
    pub fn get_cached_epoch_delegations(
        &self,
        epoch: u64,
    ) -> Option<Arc<[PillarDelegationDetail]>> {
        self.state.write().epoch_delegations.get(&epoch).cloned()
    }

    /// Returns cached epoch delegations or invokes `compute` outside the `L6` lock, caching only
    /// if no reorg intervened during `compute`.
    pub fn get_or_compute_epoch_delegations<F>(
        &self,
        epoch: u64,
        compute: F,
    ) -> Result<Arc<[PillarDelegationDetail]>, ChainError>
    where
        F: FnOnce() -> Result<Vec<PillarDelegationDetail>, ChainError>,
    {
        let gen = {
            let mut guard = self.state.write();
            if let Some(cached) = guard.epoch_delegations.get(&epoch) {
                return Ok(Arc::clone(cached));
            }
            guard.reorg_generation
        };
        let computed: Arc<[PillarDelegationDetail]> = compute()?.into();
        let mut guard = self.state.write();
        if guard.reorg_generation == gen {
            guard.epoch_delegations.put(epoch, Arc::clone(&computed));
        }
        Ok(computed)
    }

    /// Rebuilds the entire index from `view` at exact canonical `frontier_id`.
    pub fn bootstrap_from_view_id(
        &self,
        view: &FrontierView,
        frontier_id: HashHeight,
    ) -> Result<(), ChainError> {
        self.bootstrap_from_state_view_id(StateView::Frontier(view), frontier_id)
    }

    /// Rebuilds the entire index from `view` at `frontier_height` (capturing `view.frontier()`
    /// when its height matches `frontier_height`).
    pub fn bootstrap_from_view(
        &self,
        view: &FrontierView,
        frontier_height: u64,
    ) -> Result<(), ChainError> {
        let frontier_id = if view.frontier().height == frontier_height {
            view.frontier()
        } else {
            HashHeight::new(Hash::ZERO, frontier_height)
        };
        self.bootstrap_from_view_id(view, frontier_id)
    }

    /// Rebuilds the entire index from any [`StateView`] at `frontier_height` (I/O outside `L6`).
    pub fn bootstrap_from_state_view(
        &self,
        view: StateView<'_>,
        frontier_height: u64,
    ) -> Result<(), ChainError> {
        let frontier_id = match view {
            StateView::Frontier(fv) if fv.frontier().height == frontier_height => fv.frontier(),
            StateView::Staged(sv) if sv.frontier().height == frontier_height => sv.frontier(),
            StateView::Pinned(pv) if pv.frontier().height == frontier_height => pv.frontier(),
            _ => HashHeight::new(Hash::ZERO, frontier_height),
        };
        self.bootstrap_from_state_view_id(view, frontier_id)
    }

    /// Rebuilds the entire index from any [`StateView`] at exact canonical `frontier_id`
    /// (I/O outside `L6`).
    pub fn bootstrap_from_state_view_id(
        &self,
        view: StateView<'_>,
        frontier_id: HashHeight,
    ) -> Result<(), ChainError> {
        let mut fresh = DelegationState::new();
        fresh.frontier_id = frontier_id;

        for item in view.prefix_iter(TableId::NomState, &PILLAR_INFO_NOM_PREFIX)? {
            let (key, val) = item?;
            let Some(key_hash) = (!val.is_empty())
                .then(|| parse_pillar_info_key(&key))
                .flatten()
            else {
                continue;
            };
            let info = parse_pillar_info(&val)?;
            fresh.pillar_key_to_name.insert(key_hash, info.name.clone());
            if info.revoke_time == 0 {
                fresh
                    .active_pillars
                    .insert(info.name.clone(), PillarEntry::from(&info));
            }
        }

        for item in view.prefix_iter(TableId::NomState, &DELEGATION_INFO_NOM_PREFIX)? {
            let (key, val) = item?;
            if val.is_empty() || parse_delegation_info_key(&key).is_none() {
                continue;
            }
            let info = parse_delegation_info(&key[CONTRACT_STORAGE_PREFIX_LEN..], &val)?;
            let bal = read_znn_balance(view, info.backer)?;
            fresh.set_backer_state(info.backer, Some(info.name), Some(bal), None);
        }

        let mut guard = self.state.write();
        fresh.reorg_generation = guard.reorg_generation.wrapping_add(1);
        *guard = fresh;
        Ok(())
    }

    /// Convenience wrapper over [`Self::apply_patch_id`] accepting `&FrontierView` and exact `id`.
    pub fn apply_patch_from_frontier_id(
        &self,
        id: HashHeight,
        patch: &Patch,
        base_view: &FrontierView,
    ) -> Result<(), ChainError> {
        self.apply_patch_id(id, patch, StateView::Frontier(base_view))
    }

    /// Convenience wrapper over [`Self::apply_patch`] accepting `&FrontierView`.
    pub fn apply_patch_from_frontier(
        &self,
        height: u64,
        patch: &Patch,
        base_view: &FrontierView,
    ) -> Result<(), ChainError> {
        self.apply_patch(height, patch, StateView::Frontier(base_view))
    }

    /// Incrementally applies momentum `height`'s `NomState` [`Patch`] atomically (compatibility
    /// wrapper passing `HashHeight::new(Hash::ZERO, height)`).
    pub fn apply_patch(
        &self,
        height: u64,
        patch: &Patch,
        base_view: StateView<'_>,
    ) -> Result<(), ChainError> {
        self.apply_patch_id(HashHeight::new(Hash::ZERO, height), patch, base_view)
    }

    /// Incrementally applies momentum `id`'s `NomState` [`Patch`] atomically (all parsing and
    /// `base_view` ZNN reads occur outside the `L6` write lock), recording exact canonical `id`
    /// and `prev_frontier_id` for ABA-safe lookups and reorg unwinds.
    pub fn apply_patch_id(
        &self,
        id: HashHeight,
        patch: &Patch,
        base_view: StateView<'_>,
    ) -> Result<(), ChainError> {
        enum Delta {
            PillarPut(Hash, PillarInfo),
            PillarDel(Hash),
            DelegPut(Address, GoString),
            DelegDel(Address),
            Znn(Address, U256),
        }

        let mut deltas = Vec::new();
        let mut deleg_targets = Vec::new();
        let mut znn_seen = HashSet::new();

        for (key, val) in patch.iter() {
            if let Some(addr) = parse_znn_balance_key(key) {
                let bal = match val {
                    Some(b) if !b.is_empty() => decode_znn_balance(b)?,
                    _ => U256::ZERO,
                };
                znn_seen.insert(addr);
                deltas.push(Delta::Znn(addr, bal));
            } else if let Some(kh) = parse_pillar_info_key(key) {
                match val {
                    Some(b) if !b.is_empty() => {
                        deltas.push(Delta::PillarPut(kh, parse_pillar_info(b)?))
                    }
                    _ => deltas.push(Delta::PillarDel(kh)),
                }
            } else if let Some(backer) = parse_delegation_info_key(key) {
                match val {
                    Some(b) if !b.is_empty() => {
                        let info = parse_delegation_info(&key[CONTRACT_STORAGE_PREFIX_LEN..], b)?;
                        if !znn_seen.contains(&info.backer) {
                            deleg_targets.push(info.backer);
                        }
                        deltas.push(Delta::DelegPut(info.backer, info.name));
                    }
                    _ => deltas.push(Delta::DelegDel(backer)),
                }
            }
        }

        // Snapshot pre-momentum ZNN balances (from RAM or `base_view`) outside the L6 write lock.
        let mut fetched_balances = HashMap::new();
        if !deleg_targets.is_empty() {
            let mut need_disk = Vec::new();
            {
                let guard = self.state.read();
                for addr in deleg_targets {
                    if fetched_balances.contains_key(&addr) {
                        continue;
                    }
                    if let Some(&bal) = guard.znn_balances.get(&addr) {
                        fetched_balances.insert(addr, bal);
                    } else {
                        need_disk.push(addr);
                    }
                }
            }
            for addr in need_disk {
                if let std::collections::hash_map::Entry::Vacant(e) = fetched_balances.entry(addr) {
                    e.insert(read_znn_balance(base_view, addr)?);
                }
            }
        }

        let mut guard = self.state.write();
        let prev_frontier_id = guard.frontier_id;
        let mut ops = Vec::with_capacity(deltas.len());
        let mut patch_znn = HashMap::new();

        for delta in deltas {
            match delta {
                Delta::PillarPut(kh, info) => {
                    let prev_kn = guard.pillar_key_to_name.insert(kh, info.name.clone());
                    if let Some(ref old) = prev_kn {
                        if *old != info.name {
                            let prev_old = guard.active_pillars.remove(old);
                            ops.push(UndoOp::ActivePillar {
                                name: old.clone(),
                                prev: prev_old,
                            });
                        }
                    }
                    ops.push(UndoOp::PillarKey {
                        key_hash: kh,
                        prev: prev_kn,
                    });
                    let prev_entry = if info.revoke_time == 0 {
                        guard
                            .active_pillars
                            .insert(info.name.clone(), PillarEntry::from(&info))
                    } else {
                        guard.active_pillars.remove(&info.name)
                    };
                    ops.push(UndoOp::ActivePillar {
                        name: info.name,
                        prev: prev_entry,
                    });
                }
                Delta::PillarDel(kh) => {
                    if let Some(old_name) = guard.pillar_key_to_name.remove(&kh) {
                        ops.push(UndoOp::PillarKey {
                            key_hash: kh,
                            prev: Some(old_name.clone()),
                        });
                        let prev = guard.active_pillars.remove(&old_name);
                        ops.push(UndoOp::ActivePillar {
                            name: old_name,
                            prev,
                        });
                    }
                }
                Delta::DelegPut(backer, name) => {
                    let bal = patch_znn
                        .get(&backer)
                        .copied()
                        .or_else(|| guard.znn_balances.get(&backer).copied())
                        .or_else(|| fetched_balances.get(&backer).copied())
                        .unwrap_or(U256::ZERO);
                    guard.set_backer_state(backer, Some(name), Some(bal), Some(&mut ops));
                }
                Delta::DelegDel(backer) => {
                    if guard.backer_to_pillar.contains_key(&backer) {
                        guard.set_backer_state(backer, None, None, Some(&mut ops));
                    }
                }
                Delta::Znn(addr, bal) => {
                    patch_znn.insert(addr, bal);
                    if let Some(pillar) = guard.backer_to_pillar.get(&addr).cloned() {
                        guard.set_backer_state(addr, Some(pillar), Some(bal), Some(&mut ops));
                    }
                }
            }
        }

        guard.frontier_id = id;
        guard.undo.push_back(DelegationUndo {
            height: id.height,
            prev_frontier_id,
            ops,
        });
        while guard.undo.len() > DELEGATION_UNDO_DEPTH {
            guard.undo.pop_front();
        }
        Ok(())
    }

    /// Rewinds to exact canonical `target_id` via the 512-height undo ring, invalidating cached
    /// epoch snapshots and falling back to `bootstrap_from_view_id` on deeper reorgs or hash
    /// divergence.
    pub fn unwind_to_id(
        &self,
        target_id: HashHeight,
        base_view: &FrontierView,
    ) -> Result<(), ChainError> {
        self.unwind_to_state_view_id(target_id, StateView::Frontier(base_view))
    }

    /// Rewinds to `target_height` via the 512-height undo ring, invalidating cached epoch snapshots
    /// and falling back to `bootstrap_from_view` on deeper reorgs.
    pub fn unwind_to(
        &self,
        target_height: u64,
        base_view: &FrontierView,
    ) -> Result<(), ChainError> {
        let target_id = if base_view.frontier().height == target_height {
            base_view.frontier()
        } else {
            HashHeight::new(Hash::ZERO, target_height)
        };
        self.unwind_to_id(target_id, base_view)
    }

    /// Rewinds to `target_height` via the 512-height undo ring, falling back to `base_view`.
    pub fn unwind_to_state_view(
        &self,
        target_height: u64,
        base_view: StateView<'_>,
    ) -> Result<(), ChainError> {
        let target_id = match base_view {
            StateView::Frontier(fv) if fv.frontier().height == target_height => fv.frontier(),
            StateView::Staged(sv) if sv.frontier().height == target_height => sv.frontier(),
            _ => HashHeight::new(Hash::ZERO, target_height),
        };
        self.unwind_to_state_view_id(target_id, base_view)
    }

    /// Rewinds to exact canonical `target_id` via the 512-height undo ring, falling back to
    /// [`Self::bootstrap_from_state_view_id`] if the ring cannot reach `target_id` with an exact
    /// hash match.
    pub fn unwind_to_state_view_id(
        &self,
        target_id: HashHeight,
        base_view: StateView<'_>,
    ) -> Result<(), ChainError> {
        let unwound = {
            let mut guard = self.state.write();
            if target_id == guard.frontier_id {
                return Ok(());
            }
            let ring_reaches_target_id = target_id.height < guard.frontier_id.height
                && can_unwind_ring(
                    &guard.undo,
                    guard.frontier_id.height,
                    target_id.height,
                    |u| (u.height, u.prev_frontier_id.height),
                )
                && guard
                    .undo
                    .iter()
                    .rev()
                    .find(|u| u.prev_frontier_id.height == target_id.height)
                    .is_some_and(|u| u.prev_frontier_id == target_id);
            if ring_reaches_target_id {
                while guard
                    .undo
                    .back()
                    .is_some_and(|b| b.height > target_id.height)
                {
                    let undo = guard.undo.pop_back().expect("checked back");
                    guard.apply_undo_ops(undo.ops);
                    guard.frontier_id = undo.prev_frontier_id;
                }
                debug_assert_eq!(guard.frontier_id, target_id);
                guard.reorg_generation = guard.reorg_generation.wrapping_add(1);
                guard.epoch_delegations.clear();
                true
            } else {
                false
            }
        };
        if unwound {
            Ok(())
        } else {
            self.bootstrap_from_state_view_id(base_view, target_id)
        }
    }
}

#[inline]
fn adjust_pillar_weight(
    weights: &mut HashMap<GoString, I512>,
    pillar: &GoString,
    delta: U256,
    add: bool,
) {
    let d = I512::from_uint(delta.widen::<8>());
    if add {
        let e = weights.entry(pillar.clone()).or_insert(I512::ZERO);
        *e = e.checked_add(d).expect("delegation weight fits in I512");
    } else if let Some(e) = weights.get_mut(pillar) {
        *e = e
            .checked_sub(d)
            .expect("delegation weight sub fits in I512");
        if e.is_zero() {
            weights.remove(pillar);
        }
    }
}

#[inline]
fn decode_znn_balance(bytes: &[u8]) -> Result<U256, ChainError> {
    bytes_to_u256(bytes)
        .ok_or_else(|| ChainError::Other("delegation index: ZNN balance exceeds U256 width".into()))
}

fn read_znn_balance(view: StateView<'_>, addr: Address) -> Result<U256, ChainError> {
    let mut key = [0u8; ZNN_BALANCE_KEY_LEN];
    key[0] = ACCOUNT_ZNN_BALANCE_TAG;
    key[1..].copy_from_slice(addr.bytes());
    match view.get(TableId::NomState, &key)? {
        Some(bytes) if !bytes.is_empty() => decode_znn_balance(&bytes),
        _ => Ok(U256::ZERO),
    }
}

#[inline]
fn parse_znn_balance_key(key: &[u8]) -> Option<Address> {
    (key.len() == ZNN_BALANCE_KEY_LEN && key[0] == ACCOUNT_ZNN_BALANCE_TAG)
        .then(|| Address::from_bytes(&key[1..]).ok())
        .flatten()
}

#[inline]
fn parse_pillar_info_key(key: &[u8]) -> Option<Hash> {
    let rest = key.strip_prefix(&PILLAR_INFO_NOM_PREFIX)?;
    (rest.len() == HASH_SIZE)
        .then(|| Hash::from_bytes(rest).ok())
        .flatten()
}

#[inline]
fn parse_delegation_info_key(key: &[u8]) -> Option<Address> {
    let rest = key.strip_prefix(&DELEGATION_INFO_NOM_PREFIX)?;
    (rest.len() == ADDRESS_SIZE)
        .then(|| Address::from_bytes(rest).ok())
        .flatten()
}

#[cfg(test)]
mod tests {
    use crate::indexes::test_util::TestStore;
    use zenon_abi::abi::AbiValue;
    use zenon_abi::definition::pillars::{
        get_delegation_info_key, get_delegations_list, get_pillar_info_key, get_pillars_list,
        ABI_PILLARS, ANY_PILLAR_TYPE, DELEGATION_INFO_VARIABLE_NAME, PILLAR_INFO_VARIABLE_NAME,
    };
    use zenon_common::bytes::u256_to_bytes;
    use zenon_common::storage::{KvError, KvIter as StorageKvIter, KvRead, PrefixedKv};
    use zenon_common::types::HashHeight;
    use zenon_store::{
        MemEngine, MomentumCommitInput, StateBackend, StateSnapshot, VersionedStore, WriteBatch,
    };
    use zenon_testkit::{check_prop, prop_assert_eq};

    use super::*;

    fn test_addr(seed: u8) -> Address {
        let mut b = [0u8; ADDRESS_SIZE];
        b[19] = seed;
        b[10] = seed.wrapping_mul(31);
        Address(b)
    }

    fn znn_balance_key(addr: Address) -> [u8; ZNN_BALANCE_KEY_LEN] {
        let mut buf = [0u8; ZNN_BALANCE_KEY_LEN];
        buf[0] = ACCOUNT_ZNN_BALANCE_TAG;
        buf[1..].copy_from_slice(addr.bytes());
        buf
    }

    fn encode_pillar_info(info: &PillarInfo) -> Vec<u8> {
        ABI_PILLARS
            .pack_variable(
                PILLAR_INFO_VARIABLE_NAME,
                &[
                    AbiValue::from(info.name.clone()),
                    AbiValue::from(info.block_producing_address),
                    AbiValue::from(info.reward_withdraw_address),
                    AbiValue::from(info.stake_address),
                    AbiValue::from(info.amount),
                    AbiValue::from(info.registration_time),
                    AbiValue::from(info.revoke_time),
                    AbiValue::from(info.give_block_reward_percentage),
                    AbiValue::from(info.give_delegate_reward_percentage),
                    AbiValue::from(info.pillar_type),
                ],
            )
            .unwrap()
    }

    fn encode_delegation(name: &GoString) -> Vec<u8> {
        ABI_PILLARS
            .pack_variable(
                DELEGATION_INFO_VARIABLE_NAME,
                &[AbiValue::from(name.clone())],
            )
            .unwrap()
    }

    fn nom_pillar_key(name: &GoString) -> Vec<u8> {
        let mut k = vec![3];
        k.extend_from_slice(PILLAR_CONTRACT.bytes());
        k.push(4);
        k.extend_from_slice(&get_pillar_info_key(name));
        k
    }

    fn nom_delegation_key(backer: Address) -> Vec<u8> {
        let mut k = vec![3];
        k.extend_from_slice(PILLAR_CONTRACT.bytes());
        k.push(4);
        k.extend_from_slice(&get_delegation_info_key(backer));
        k
    }

    fn make_pillar(name: &str, producer: Address, revoke_time: i64) -> PillarInfo {
        PillarInfo {
            name: GoString::from(name),
            block_producing_address: producer,
            reward_withdraw_address: producer,
            stake_address: producer,
            amount: I512::from_u64(15_000),
            registration_time: 100,
            revoke_time,
            give_block_reward_percentage: 0,
            give_delegate_reward_percentage: 50,
            pillar_type: 1,
        }
    }

    /// Independent reference oracle using `zenon_abi::definition::pillars` directly over any `StateView`.
    fn brute_force_compute_view(view: StateView<'_>) -> Vec<PillarDelegationDetail> {
        struct NomStateRead<'a>(StateView<'a>);
        impl KvRead for NomStateRead<'_> {
            fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
                self.0
                    .get(TableId::NomState, key)
                    .map_err(|e| KvError::Other(e.to_string()))
            }
            fn iter_prefix(&self, prefix: &[u8]) -> Result<StorageKvIter<'_>, KvError> {
                let it = self
                    .0
                    .prefix_iter(TableId::NomState, prefix)
                    .map_err(|e| KvError::Other(e.to_string()))?;
                Ok(Box::new(
                    it.map(|r| r.map_err(|e| KvError::Other(e.to_string()))),
                ))
            }
        }

        let mut prefix = vec![3];
        prefix.extend_from_slice(PILLAR_CONTRACT.bytes());
        prefix.push(4);
        let kv = PrefixedKv::new(NomStateRead(view), prefix);
        let active = get_pillars_list(&kv, true, ANY_PILLAR_TYPE).unwrap();
        let delegations = get_delegations_list(&kv).unwrap();

        let mut backers_by_pillar: HashMap<GoString, HashMap<Address, I512>> = HashMap::new();
        for d in delegations {
            let bal = read_znn_balance(view, d.backer).unwrap();
            backers_by_pillar
                .entry(d.name)
                .or_default()
                .insert(d.backer, I512::from_uint(bal.widen::<8>()));
        }

        let mut details: Vec<PillarDelegationDetail> = active
            .into_iter()
            .map(|p| {
                let backers = backers_by_pillar.remove(&p.name).unwrap_or_default();
                let mut weight = I512::ZERO;
                for &v in backers.values() {
                    weight = weight.checked_add(v).unwrap();
                }
                PillarDelegationDetail {
                    delegation: PillarDelegation {
                        name: p.name.to_string(),
                        producing: p.block_producing_address,
                        weight,
                    },
                    backers,
                }
            })
            .collect();
        sort_pdd_by_weight(&mut details);
        details
    }

    fn brute_force_compute(view: &FrontierView) -> Vec<PillarDelegationDetail> {
        brute_force_compute_view(StateView::Frontier(view))
    }

    fn commit_height(store: &mut VersionedStore, h: u64, nom_patch: Patch) {
        let hh = HashHeight::new(Hash::new(&h.to_be_bytes()), h);
        store
            .stage_momentum(MomentumCommitInput::nom_only(hh, vec![], nom_patch))
            .unwrap();
        store.drain().unwrap();
    }

    #[test]
    fn same_momentum_balance_before_and_after_delegate_and_epoch_lru() {
        let mut ts = TestStore::open();
        let store = &mut ts.store;
        let idx = DelegationIndex::new();
        let p_a = test_addr(1);
        let b1 = test_addr(11);
        let b2 = test_addr(12);

        let mut p1 = Patch::new();
        let alpha = make_pillar("Alpha", p_a, 0);
        p1.put(&nom_pillar_key(&alpha.name), &encode_pillar_info(&alpha));
        p1.put(&znn_balance_key(b1), &u256_to_bytes(U256::from_u64(500)));
        p1.put(&nom_delegation_key(b1), &encode_delegation(&alpha.name));
        p1.put(&nom_delegation_key(b2), &encode_delegation(&alpha.name));
        p1.put(&znn_balance_key(b2), &u256_to_bytes(U256::from_u64(300)));

        let base0 = store.frontier_view();
        idx.apply_patch_from_frontier(1, &p1, &base0).unwrap();
        commit_height(store, 1, p1);

        let got = idx.compute_pillar_delegations();
        assert_eq!(got, brute_force_compute(&store.frontier_view()));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].delegation.weight, I512::from_u64(800));
        assert_eq!(got[0].backers.get(&b1), Some(&I512::from_u64(500)));
        assert_eq!(got[0].backers.get(&b2), Some(&I512::from_u64(300)));

        let mut compute_calls = 0usize;
        for epoch in 0..5u64 {
            let snap = idx
                .get_or_compute_epoch_delegations(epoch, || {
                    compute_calls += 1;
                    Ok(got.clone())
                })
                .unwrap();
            assert_eq!(snap.len(), 1);
        }
        assert_eq!(compute_calls, 5);
        assert!(idx.get_cached_epoch_delegations(0).is_none());
        assert!(idx.get_cached_epoch_delegations(4).is_some());

        let _ = idx
            .get_or_compute_epoch_delegations(4, || {
                compute_calls += 1;
                Ok(vec![])
            })
            .unwrap();
        assert_eq!(compute_calls, 5);

        let mut p2 = Patch::new();
        let alpha_rev = make_pillar("Alpha", p_a, 999);
        p2.put(
            &nom_pillar_key(&alpha_rev.name),
            &encode_pillar_info(&alpha_rev),
        );
        let base1 = store.frontier_view();
        idx.apply_patch_from_frontier(2, &p2, &base1).unwrap();
        commit_height(store, 2, p2);
        assert!(idx.compute_pillar_delegations().is_empty());

        store.pop_to(1).unwrap();
        idx.unwind_to(1, &store.frontier_view()).unwrap();
        assert_eq!(idx.compute_pillar_delegations(), got);
        assert!(idx.get_cached_epoch_delegations(4).is_none());
    }

    #[test]
    fn same_momentum_undelegate_then_redelegate_and_deep_unwind_fallback() {
        let mut ts = TestStore::open();
        let store = &mut ts.store;
        let idx = DelegationIndex::new();
        let p_a = test_addr(1);
        let p_b = test_addr(2);
        let b1 = test_addr(11);

        let mut p1 = Patch::new();
        let alpha = make_pillar("Alpha", p_a, 0);
        let beta = make_pillar("Beta", p_b, 0);
        p1.put(&nom_pillar_key(&alpha.name), &encode_pillar_info(&alpha));
        p1.put(&nom_pillar_key(&beta.name), &encode_pillar_info(&beta));
        p1.put(&znn_balance_key(b1), &u256_to_bytes(U256::from_u64(750)));
        p1.put(&nom_delegation_key(b1), &encode_delegation(&alpha.name));
        let base0 = store.frontier_view();
        idx.apply_patch_from_frontier(1, &p1, &base0).unwrap();
        commit_height(store, 1, p1);
        let snap1 = store.frontier_view();

        let mut p2 = Patch::new();
        p2.delete(&nom_delegation_key(b1));
        p2.put(&nom_delegation_key(b1), &encode_delegation(&beta.name));
        idx.apply_patch_from_frontier(2, &p2, &snap1).unwrap();
        commit_height(store, 2, p2);

        let got2 = idx.compute_pillar_delegations();
        assert_eq!(got2, brute_force_compute(&store.frontier_view()));
        assert_eq!(got2[0].delegation.name, "Beta");
        assert_eq!(got2[0].delegation.weight, I512::from_u64(750));
        assert_eq!(got2[1].delegation.name, "Alpha");
        assert_eq!(got2[1].delegation.weight, I512::ZERO);

        let mut bad = Patch::new();
        bad.put(&nom_pillar_key(&alpha.name), &[0xff, 0x00]);
        assert!(idx.apply_patch(3, &bad, StateView::Empty).is_err());
        assert_eq!(idx.frontier_height(), 2);
        assert_eq!(idx.compute_pillar_delegations(), got2);

        let empty = Patch::new();
        for h in 3..=(DELEGATION_UNDO_DEPTH as u64 + 5) {
            idx.apply_patch(h, &empty, StateView::Empty).unwrap();
        }
        idx.unwind_to(1, &snap1).unwrap();
        assert_eq!(idx.frontier_height(), 1);
        assert_eq!(
            idx.compute_pillar_delegations(),
            brute_force_compute(&snap1)
        );
    }

    #[test]
    fn prop_delegation_index_matches_full_state_scan_across_mutations_and_reorgs() {
        check_prop(
            "prop_delegation_index_matches_full_state_scan_across_mutations_and_reorgs",
            |g| {
                let engine = MemEngine::new();
                let mut snapshots: Vec<Arc<dyn StateSnapshot>> = vec![engine.snapshot().unwrap()];
                let mut rollbacks: Vec<WriteBatch> = Vec::new();
                let idx = DelegationIndex::new();

                let pillar_names = ["P0", "P1", "P2", "P3"];
                let backers = [
                    test_addr(1),
                    test_addr(2),
                    test_addr(3),
                    test_addr(4),
                    test_addr(5),
                ];

                let steps = g.range_u64(4..=18);
                let mut height = 0u64;

                for _ in 0..steps {
                    if height >= 2 && g.range_u64(0..=5) == 0 {
                        let target = g.range_u64(1..=(height - 1));
                        while height > target {
                            let rb = rollbacks.pop().unwrap();
                            engine.commit_batch(rb).unwrap();
                            snapshots.pop();
                            height -= 1;
                        }
                        let snap = snapshots.last().unwrap();
                        let view = StateView::Snapshot(&**snap);
                        idx.unwind_to_state_view(target, view).unwrap();
                        prop_assert_eq!(idx.frontier_height(), height);
                        prop_assert_eq!(
                            idx.compute_pillar_delegations(),
                            brute_force_compute_view(view)
                        );
                        continue;
                    }

                    height += 1;
                    let mut patch = Patch::new();
                    for _ in 0..g.range_u64(0..=5) {
                        match g.range_u64(0..=4) {
                            0 => {
                                let pi = g.range_u64(0..=3) as usize;
                                let prod = test_addr(50 + g.range_u64(0..=3) as u8);
                                let info = make_pillar(pillar_names[pi], prod, 0);
                                patch.put(&nom_pillar_key(&info.name), &encode_pillar_info(&info));
                            }
                            1 => {
                                let pi = g.range_u64(0..=3) as usize;
                                let name = GoString::from(pillar_names[pi]);
                                if g.range_u64(0..=1) == 0 {
                                    let info = make_pillar(pillar_names[pi], test_addr(50), 12345);
                                    patch.put(&nom_pillar_key(&name), &encode_pillar_info(&info));
                                } else {
                                    patch.delete(&nom_pillar_key(&name));
                                }
                            }
                            2 => {
                                let bi = g.range_u64(0..=4) as usize;
                                let pi = g.range_u64(0..=3) as usize;
                                let name = GoString::from(pillar_names[pi]);
                                patch.put(
                                    &nom_delegation_key(backers[bi]),
                                    &encode_delegation(&name),
                                );
                            }
                            3 => {
                                let bi = g.range_u64(0..=4) as usize;
                                patch.delete(&nom_delegation_key(backers[bi]));
                            }
                            _ => {
                                let bi = g.range_u64(0..=4) as usize;
                                let bal = match g.range_u64(0..=3) {
                                    0 => U256::ZERO,
                                    1 => U256::from_u64(g.range_u64(1..=10_000)),
                                    2 => U256::from_u64(u64::MAX),
                                    _ => U256::from_u128(
                                        (u128::from(g.u64()) << 32) | u128::from(g.u64()),
                                    ),
                                };
                                patch.put(&znn_balance_key(backers[bi]), &u256_to_bytes(bal));
                            }
                        }
                    }

                    let base_snap = Arc::clone(snapshots.last().unwrap());
                    idx.apply_patch(height, &patch, StateView::Snapshot(&*base_snap))
                        .unwrap();

                    // Commit patch into MemEngine and record exact inverse rollback WriteBatch.
                    let mut fwd = WriteBatch::new();
                    let mut rb = WriteBatch::new();
                    let mut saved_orig = HashSet::new();
                    for (k, opt_v) in patch.iter() {
                        if saved_orig.insert(k.to_vec()) {
                            match base_snap.get(TableId::NomState, k).unwrap() {
                                Some(old) => rb.put(TableId::NomState, k.to_vec(), old),
                                None => rb.delete(TableId::NomState, k.to_vec()),
                            }
                        }
                        match opt_v {
                            Some(v) => fwd.put(TableId::NomState, k.to_vec(), v.to_vec()),
                            None => fwd.delete(TableId::NomState, k.to_vec()),
                        }
                    }
                    engine.commit_batch(fwd).unwrap();
                    let after_snap = engine.snapshot().unwrap();
                    rollbacks.push(rb);
                    snapshots.push(Arc::clone(&after_snap));

                    prop_assert_eq!(idx.frontier_height(), height);
                    prop_assert_eq!(
                        idx.compute_pillar_delegations(),
                        brute_force_compute_view(StateView::Snapshot(&*after_snap))
                    );
                }
                Ok(())
            },
        );
    }

    #[test]
    fn compute_pillar_delegations_if_frontier_rejects_sibling_hash_and_restores_id_on_unwind() {
        let mut ts = TestStore::open();
        let store = &mut ts.store;
        let idx = DelegationIndex::new();
        assert_eq!(idx.frontier_id(), HashHeight::ZERO);

        let p_a = test_addr(1);
        let b1 = test_addr(11);
        let hh1 = HashHeight::new(Hash::new(b"branch-common-1"), 1);
        let hh2_a = HashHeight::new(Hash::new(b"branch-a-2"), 2);
        let hh2_b = HashHeight::new(Hash::new(b"branch-b-2"), 2);

        let mut p1 = Patch::new();
        let alpha = make_pillar("Alpha", p_a, 0);
        p1.put(&nom_pillar_key(&alpha.name), &encode_pillar_info(&alpha));
        p1.put(&znn_balance_key(b1), &u256_to_bytes(U256::from_u64(500)));
        p1.put(&nom_delegation_key(b1), &encode_delegation(&alpha.name));

        let base0 = store.frontier_view();
        idx.apply_patch_from_frontier_id(hh1, &p1, &base0).unwrap();
        store
            .stage_momentum(MomentumCommitInput::nom_only(hh1, vec![], p1))
            .unwrap();
        store.drain().unwrap();
        assert_eq!(idx.frontier_id(), hh1);

        let mut p2_a = Patch::new();
        p2_a.put(&znn_balance_key(b1), &u256_to_bytes(U256::from_u64(900)));
        let base1 = store.frontier_view();
        idx.apply_patch_from_frontier_id(hh2_a, &p2_a, &base1)
            .unwrap();
        store
            .stage_momentum(MomentumCommitInput::nom_only(hh2_a, vec![], p2_a))
            .unwrap();
        store.drain().unwrap();

        // Exact (height, hash) matches; same-height sibling hash and stale height return None.
        assert_eq!(idx.frontier_id(), hh2_a);
        let got_a = idx
            .compute_pillar_delegations_if_frontier(hh2_a)
            .expect("exact frontier_id must hit");
        assert_eq!(got_a[0].delegation.weight, I512::from_u64(900));
        assert!(idx.compute_pillar_delegations_if_frontier(hh2_b).is_none());
        assert!(idx.compute_pillar_delegations_if_frontier(hh1).is_none());

        // Unwind via undo ring restores exact hh1 (hash + height) atomically!
        store.pop_to(1).unwrap();
        let restored1 = store.frontier_view();
        idx.unwind_to_id(hh1, &restored1).unwrap();
        assert_eq!(idx.frontier_id(), hh1);
        let got1 = idx
            .compute_pillar_delegations_if_frontier(hh1)
            .expect("unwound hh1 must hit");
        assert_eq!(got1[0].delegation.weight, I512::from_u64(500));
        assert!(idx.compute_pillar_delegations_if_frontier(hh2_a).is_none());

        // Apply sibling branch B at same height 2: hh2_a MUST return None, hh2_b hits.
        let mut p2_b = Patch::new();
        p2_b.put(&znn_balance_key(b1), &u256_to_bytes(U256::from_u64(1200)));
        idx.apply_patch_from_frontier_id(hh2_b, &p2_b, &restored1)
            .unwrap();
        assert_eq!(idx.frontier_id(), hh2_b);
        assert!(idx.compute_pillar_delegations_if_frontier(hh2_a).is_none());
        let got_b = idx
            .compute_pillar_delegations_if_frontier(hh2_b)
            .expect("sibling branch B must hit");
        assert_eq!(got_b[0].delegation.weight, I512::from_u64(1200));
    }

    #[test]
    fn compute_pillar_delegations_at_id_matches_store_and_rejects_sibling_aba() {
        let mut ts = TestStore::open();
        let store = &mut ts.store;
        let idx = DelegationIndex::new();

        let p_a = test_addr(1);
        let p_b = test_addr(2);
        let p_c = test_addr(3);
        let b1 = test_addr(11);
        let b2 = test_addr(12);
        let b3 = test_addr(13);

        let hh1 = HashHeight::new(Hash::new(b"at-id-h1"), 1);
        let hh2 = HashHeight::new(Hash::new(b"at-id-h2"), 2);
        let hh3 = HashHeight::new(Hash::new(b"at-id-h3"), 3);
        let hh4 = HashHeight::new(Hash::new(b"at-id-h4"), 4);

        // h1: Alpha(b1=500, b2=300), Beta(0)
        let mut p1 = Patch::new();
        let alpha = make_pillar("Alpha", p_a, 0);
        let beta = make_pillar("Beta", p_b, 0);
        p1.put(&nom_pillar_key(&alpha.name), &encode_pillar_info(&alpha));
        p1.put(&nom_pillar_key(&beta.name), &encode_pillar_info(&beta));
        p1.put(&znn_balance_key(b1), &u256_to_bytes(U256::from_u64(500)));
        p1.put(&nom_delegation_key(b1), &encode_delegation(&alpha.name));
        p1.put(&znn_balance_key(b2), &u256_to_bytes(U256::from_u64(300)));
        p1.put(&nom_delegation_key(b2), &encode_delegation(&alpha.name));
        let base0 = store.frontier_view();
        idx.apply_patch_from_frontier_id(hh1, &p1, &base0).unwrap();
        store
            .stage_momentum(MomentumCommitInput::nom_only(hh1, vec![], p1))
            .unwrap();
        store.drain().unwrap();
        let expected_h1 = brute_force_compute(&store.frontier_view());

        // h2: b1 switches to Beta with 900, b2 undelegates, b3 delegates to Alpha with 200, Gamma registered.
        let mut p2 = Patch::new();
        let gamma = make_pillar("Gamma", p_c, 0);
        p2.put(&nom_pillar_key(&gamma.name), &encode_pillar_info(&gamma));
        p2.put(&znn_balance_key(b1), &u256_to_bytes(U256::from_u64(900)));
        p2.put(&nom_delegation_key(b1), &encode_delegation(&beta.name));
        p2.delete(&nom_delegation_key(b2));
        p2.put(&znn_balance_key(b3), &u256_to_bytes(U256::from_u64(200)));
        p2.put(&nom_delegation_key(b3), &encode_delegation(&alpha.name));
        let base1 = store.frontier_view();
        idx.apply_patch_from_frontier_id(hh2, &p2, &base1).unwrap();
        store
            .stage_momentum(MomentumCommitInput::nom_only(hh2, vec![], p2))
            .unwrap();
        store.drain().unwrap();
        let expected_h2 = brute_force_compute(&store.frontier_view());

        // h3: Alpha revoked, b1 balance updated to 1100.
        let mut p3 = Patch::new();
        let alpha_rev = make_pillar("Alpha", p_a, 1_700_000_000);
        p3.put(
            &nom_pillar_key(&alpha_rev.name),
            &encode_pillar_info(&alpha_rev),
        );
        p3.put(&znn_balance_key(b1), &u256_to_bytes(U256::from_u64(1100)));
        let base2 = store.frontier_view();
        idx.apply_patch_from_frontier_id(hh3, &p3, &base2).unwrap();
        store
            .stage_momentum(MomentumCommitInput::nom_only(hh3, vec![], p3))
            .unwrap();
        store.drain().unwrap();
        let expected_h3 = brute_force_compute(&store.frontier_view());

        // h4: empty delegation delta (tests zero-alloc empty-ops fast path for H - 1!).
        let base3 = store.frontier_view();
        idx.apply_patch_from_frontier_id(hh4, &Patch::new(), &base3)
            .unwrap();
        store
            .stage_momentum(MomentumCommitInput::nom_only(hh4, vec![], Patch::new()))
            .unwrap();
        store.drain().unwrap();
        let expected_h4 = brute_force_compute(&store.frontier_view());

        // All 4 heights (H, H-1 empty-ops, H-2 pillar revoke + bal delta, H-3 multi-backer switch)
        // must match brute_force_compute identically WITHOUT mutating live frontier!
        assert_eq!(
            idx.compute_pillar_delegations_at_id(&hh4),
            Some(expected_h4.clone())
        );
        assert_eq!(
            idx.compute_pillar_delegations_at_id(&hh3),
            Some(expected_h3)
        );
        assert_eq!(
            idx.compute_pillar_delegations_at_id(&hh2),
            Some(expected_h2)
        );
        assert_eq!(
            idx.compute_pillar_delegations_at_id(&hh1),
            Some(expected_h1)
        );
        assert_eq!(idx.frontier_id(), hh4);
        assert_eq!(idx.compute_pillar_delegations(), expected_h4);

        // ABA safety: sibling hashes at H, H-1, H-2, H-3, plus height 0 and H+1 MUST return None.
        for bad in [
            HashHeight::ZERO,
            HashHeight::new(Hash::new(b"wrong-h1"), 1),
            HashHeight::new(Hash::new(b"wrong-h2"), 2),
            HashHeight::new(Hash::new(b"wrong-h3"), 3),
            HashHeight::new(Hash::new(b"wrong-h4"), 4),
            HashHeight::new(Hash::new(b"future-h5"), 5),
        ] {
            assert!(
                idx.compute_pillar_delegations_at_id(&bad).is_none(),
                "expected None for non-canonical {bad:?}"
            );
        }
    }
}
