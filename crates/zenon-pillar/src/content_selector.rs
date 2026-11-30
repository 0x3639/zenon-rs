//! Momentum content selection (`pillar/content_selector.go`).
//!
//! Chooses which uncommitted account blocks a new momentum confirms: contract blocks first
//! (whole, contiguous, first-seen order), then user blocks merged by Dynamic Plasma price across
//! addresses via a k-way merge over each address' current head, each address' chain kept in
//! height order. The ordered list is then cut at the momentum's plasma budget, contract-block
//! cap, RLP wire-size budget and protobuf content budget, keeping contract batches whole.
//!
//! The k-way merge uses a 1:1 port of Go's `container/heap` (`Init` / `Pop` / `Fix` with the
//! exact `up` / `down` sift order) rather than `std::collections::BinaryHeap`, so the emitted
//! order — including every tie — matches go-zenon block for block.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use alloy_rlp::Encodable;
use zenon_chain::{is_acknowledgement_rejection, AcknowledgementRequirement, ChainError};
use zenon_common::logs::targets;
use zenon_common::types::{is_embedded_address, Address, Hash};
use zenon_nom::{
    account_block_rlp_length, encode_momentum, AccountBlock, Momentum, MomentumContent,
    BLOCK_TYPE_CONTRACT_SEND,
};
use zenon_pow::{DpError, DynamicPlasma};
use zenon_protocol::MAX_DETAILED_MOMENTUM_WIRE_SIZE;
use zenon_vm::verifier::MAX_MOMENTUM_CONTENT_BYTES;

/// Returns the exact RLP-encoded size of `block`, including its descendant blocks, by measuring
/// rather than estimating (`blockWireSize`).
///
/// The selector cannot assume canonical field lengths for blocks it did not build itself
/// (issue #131 review). Returns `None` on encoding failure so the caller rejects the block
/// instead of treating it as zero-size.
pub(crate) fn block_wire_size(block: &AccountBlock) -> Option<usize> {
    account_block_rlp_length(block).ok()
}

/// Returns the RLP-encoded size of the `AccountHeader` entry that `block` contributes to the
/// `Momentum.Content` list (`contentEntrySize`).
///
/// It measures the actual header from the block rather than a synthetic worst-case entry, so
/// the budget tracks real bytes.
pub(crate) fn content_entry_size(block: &AccountBlock) -> usize {
    block.header().length()
}

/// Returns the protobuf-serialized size of `block` (`blockProtoSize`): the representation the
/// verifier's content byte bound measures against [`MAX_MOMENTUM_CONTENT_BYTES`].
///
/// For empty-data user sends the protobuf encoding can be larger than the RLP encoding, so the
/// selector tracks both budgets independently. Returns `None` on serialization failure.
pub(crate) fn block_proto_size(block: &AccountBlock) -> Option<usize> {
    block.serialize().ok().map(|data| data.len())
}

/// Bounds the RLP list-prefix growth that the byte budget cannot predict from per-block
/// measurements alone (`listPrefixAllowance`).
///
/// The final `DetailedMomentum` contains four nested lists (`DetailedMomentum`, `Momentum`,
/// `Content`, `AccountBlocks`). As entries are added each prefix can widen by up to 3 bytes
/// (from the 1-byte empty-list form to the 4-byte `0xF9` + 3-byte-length form used for payloads
/// `> 65535` bytes). 16 bytes covers all four lists with margin.
pub(crate) const LIST_PREFIX_ALLOWANCE: usize = 16;

/// Returns the RLP-encoded size of a fully populated momentum header with every field at its
/// maximum width and an empty `Content` list (`worstCaseMomentumHeaderSize`).
///
/// This is the worst-case baseline for the byte budget: any real momentum the producer signs is
/// at most this size, so starting the budget here guarantees the final `DetailedMomentum` fits
/// within [`MAX_DETAILED_MOMENTUM_WIRE_SIZE`]. Callers add [`LIST_PREFIX_ALLOWANCE`] for list
/// prefix growth when `Content` and `AccountBlocks` are populated.
pub(crate) fn worst_case_momentum_header_size() -> usize {
    let m = worst_case_momentum_header();
    encode_momentum(&m).len()
}

/// The fully populated worst-case momentum header measured by
/// [`worst_case_momentum_header_size`].
pub(crate) fn worst_case_momentum_header() -> Momentum {
    let mut first_ff = [0u8; 32];
    first_ff[0] = 0xff;
    Momentum {
        version: 2,
        chain_identifier: u64::MAX,
        hash: Hash(first_ff),
        previous_hash: Hash(first_ff),
        height: u64::MAX,
        timestamp_unix: u64::MAX,
        data: Vec::new(),
        content: MomentumContent::empty(),
        changes_hash: Hash(first_ff),
        public_key: vec![0u8; 32],
        signature: vec![0u8; 64],
        next_fusion_price: u64::MAX,
        next_work_price: u64::MAX,
        ..Default::default()
    }
}

/// Chooses which uncommitted account blocks a new momentum confirms (`pillar.ContentSelector`).
///
/// `content` orders the candidates (contract blocks first, then user blocks by Dynamic Plasma
/// price across addresses, each address' chain in height order) and cuts the list at the
/// momentum's plasma budget, block-count cap and wire-size budget, keeping contract batches
/// whole.
pub trait ContentSelector {
    fn content(&mut self, blocks: &[AccountBlock]) -> Vec<AccountBlock>;
}

/// The Dynamic Plasma content selector (`pillar.contentSelector`).
pub struct MomentumContentSelector {
    plasma: DynamicPlasma,
    /// The acknowledgement recency rule at the momentum's parent, or `None` when it does not
    /// apply there.
    acknowledgement: Option<AcknowledgementRequirement>,
}

/// Returns a [`ContentSelector`] that prices and budgets blocks with `plasma`, the Dynamic
/// Plasma instance built from the momentum being extended (`pillar.NewMomentumContentSelector`).
pub fn new_momentum_content_selector(plasma: DynamicPlasma) -> MomentumContentSelector {
    MomentumContentSelector {
        plasma,
        acknowledgement: None,
    }
}

/// [`new_momentum_content_selector`] that also leaves out every user block failing
/// acknowledgement, together with the account's blocks above it, before ordering the rest
/// (`pillar.NewMomentumContentSelectorWithAcknowledgement`).
///
/// A `None` acknowledgement selects exactly what [`new_momentum_content_selector`] does.
pub fn new_momentum_content_selector_with_acknowledgement(
    plasma: DynamicPlasma,
    acknowledgement: Option<AcknowledgementRequirement>,
) -> MomentumContentSelector {
    MomentumContentSelector {
        plasma,
        acknowledgement,
    }
}

impl ContentSelector for MomentumContentSelector {
    fn content(&mut self, blocks: &[AccountBlock]) -> Vec<AccountBlock> {
        let filtered;
        let blocks: &[AccountBlock] = match self.acknowledgement.as_mut() {
            Some(requirement) => {
                filtered = requirement.filter(blocks, Some(report_stale_acknowledgement));
                &filtered
            }
            None => blocks,
        };
        let sorted = self.sort_blocks_by_priority(blocks);
        self.filter_blocks_to_commit(&sorted)
            .into_iter()
            .cloned()
            .collect()
    }
}

/// Logs a pending account chain the producer leaves out of the momentum because its lowest
/// block fails, or cannot be checked against, the acknowledgement recency rule
/// (`reportStaleAcknowledgement`).
fn report_stale_acknowledgement(block: &AccountBlock, err: &ChainError) {
    if is_acknowledgement_rejection(err) {
        tracing::info!(
            target: targets::PILLAR,
            submodule = "content-selector",
            from = ?block.header(),
            reason = %err,
            "skipping account-blocks with stale momentum-acknowledged"
        );
        return;
    }
    tracing::warn!(
        target: targets::PILLAR,
        submodule = "content-selector",
        from = ?block.header(),
        reason = %err,
        "skipping account-blocks whose momentum-acknowledged can't be checked"
    );
}

/// A single address' height-ordered blocks, tracked by the k-way merge in
/// [`MomentumContentSelector::sort_blocks_by_priority`] (`addressGroup`).
struct AddressGroup<'a> {
    blocks: Vec<&'a AccountBlock>,
    pos: usize,
    /// First-seen index; the stable tie-break.
    order: usize,
}

/// Min-heap keyed by each group's current head price (via `compare_block_priority`), so the
/// highest-priced head is always at the root (`groupHeap`).
struct GroupHeap<'s, 'a> {
    cs: &'s MomentumContentSelector,
    groups: Vec<AddressGroup<'a>>,
}

impl go_heap::Interface for GroupHeap<'_, '_> {
    fn len(&self) -> usize {
        self.groups.len()
    }

    fn less(&self, i: usize, j: usize) -> bool {
        let (a, b) = (&self.groups[i], &self.groups[j]);
        match self
            .cs
            .compare_block_priority(a.blocks[a.pos], b.blocks[b.pos])
        {
            Ordering::Greater => true,
            Ordering::Less => false,
            Ordering::Equal => a.order < b.order,
        }
    }

    fn swap(&mut self, i: usize, j: usize) {
        self.groups.swap(i, j);
    }

    fn pop(&mut self) {
        self.groups.pop();
    }
}

impl MomentumContentSelector {
    /// Orders `blocks` by grouping them by address first (each group internally ordered by
    /// height, lowest first, so a block never precedes its own ancestor), emitting
    /// embedded-address groups first, whole and contiguous, in first-seen order, then merging
    /// the remaining (user) groups by price across addresses via a k-way merge over each
    /// group's current head (`sortBlocksByPriority`).
    ///
    /// A block's price is compared only against other addresses' current heads — never against
    /// a lower-priority block from its own chain — while the per-address
    /// ancestor-before-descendant order is preserved by construction.
    pub(crate) fn sort_blocks_by_priority<'a>(
        &self,
        blocks: &'a [AccountBlock],
    ) -> Vec<&'a AccountBlock> {
        let mut groups: HashMap<Address, Vec<&'a AccountBlock>> =
            HashMap::with_capacity(blocks.len());
        let mut order: Vec<Address> = Vec::with_capacity(blocks.len());
        for block in blocks {
            groups
                .entry(block.address)
                .or_insert_with(|| {
                    order.push(block.address);
                    Vec::new()
                })
                .push(block);
        }

        for address in &order {
            if let Some(group) = groups.get_mut(address) {
                // Stable sort (Go `sort.SliceStable`).
                group.sort_by_key(|a| a.height);
            }
        }

        let mut result: Vec<&'a AccountBlock> = Vec::with_capacity(blocks.len());

        let mut user_groups: Vec<AddressGroup<'a>> = Vec::new();
        for address in &order {
            let Some(group) = groups.remove(address) else {
                continue;
            };
            if is_embedded_address(*address) {
                result.extend(group);
                continue;
            }
            let order_index = user_groups.len();
            user_groups.push(AddressGroup {
                blocks: group,
                pos: 0,
                order: order_index,
            });
        }

        let mut gh = GroupHeap {
            cs: self,
            groups: user_groups,
        };
        go_heap::init(&mut gh);
        while go_heap::Interface::len(&gh) > 0 {
            let group = &mut gh.groups[0];
            result.push(group.blocks[group.pos]);
            group.pos += 1;
            if group.pos == group.blocks.len() {
                go_heap::pop(&mut gh);
            } else {
                go_heap::fix(&mut gh, 0);
            }
        }

        result
    }

    /// Cuts the priority-ordered `blocks` at the plasma budget, contract-block cap, RLP wire
    /// budget and protobuf content budget, skipping every later block of an address once one
    /// of its blocks is skipped (`filterBlocksToCommit`).
    pub(crate) fn filter_blocks_to_commit<'a>(
        &self,
        blocks: &[&'a AccountBlock],
    ) -> Vec<&'a AccountBlock> {
        self.filter_blocks_to_commit_with_caps(blocks).0
    }

    /// Same as [`Self::filter_blocks_to_commit`], also returning the allocated capacities of
    /// the internal `contract_batch` and `to_commit` buffers so preallocation tests can assert
    /// exact bounds without `unsafe`.
    pub(crate) fn filter_blocks_to_commit_with_caps<'a>(
        &self,
        blocks: &[&'a AccountBlock],
    ) -> (Vec<&'a AccountBlock>, usize) {
        let max_contract_blocks =
            usize::try_from(self.plasma.max_contract_blocks_in_momentum()).unwrap_or(usize::MAX);
        let mut contract_block_count: usize = 0;
        let mut base_plasma: u64 = 0;
        // Start from the worst-case populated momentum header size plus the list-prefix
        // allowance so the budget accounts for both the largest possible header encoding at
        // production/signing time and the RLP list-prefix growth when Content and
        // AccountBlocks are populated.
        let mut size_estimate = worst_case_momentum_header_size() + LIST_PREFIX_ALLOWANCE;
        // Cumulative protobuf-serialized size of all selected blocks: the representation the
        // verifier's content byte bound measures against MAX_MOMENTUM_CONTENT_BYTES.
        let mut proto_size_estimate: usize = 0;
        let mut to_commit: Vec<&'a AccountBlock> = Vec::with_capacity(blocks.len());
        // A batch can never hold more blocks than were offered, so size it by the input. The
        // configured contract-block cap is only a limit on what is committed and can be orders
        // of magnitude larger than the pending set.
        let mut contract_batch: Vec<&'a AccountBlock> =
            Vec::with_capacity(blocks.len().min(max_contract_blocks));
        let mut peak_contract_batch_cap = contract_batch.capacity();
        let mut skipped_addresses: HashSet<Address> = HashSet::new();

        for &block in blocks {
            if is_embedded_address(block.address) {
                if skipped_addresses.contains(&block.address) {
                    continue;
                }
                contract_batch.push(block);
                peak_contract_batch_cap = peak_contract_batch_cap.max(contract_batch.capacity());
                // Can't end in BlockTypeContractSend because otherwise the embedded send blocks
                // would be included but not the embedded receive block, since the embedded
                // receive block always has a greater height than the descendant send blocks.
                if block.block_type == BLOCK_TYPE_CONTRACT_SEND {
                    continue;
                }
                if contract_batch.len().saturating_add(contract_block_count) > max_contract_blocks {
                    for dropped in contract_batch.drain(..) {
                        skipped_addresses.insert(dropped.address);
                    }
                    continue;
                }
                // Byte-budget check: drop the entire contract batch if it would push the
                // RLP-encoded DetailedMomentum size over the limit. Each committed block also
                // adds a content entry (AccountHeader) to the momentum.
                let mut batch_size: usize = 0;
                let mut batch_proto_size: usize = 0;
                let mut encode_failed = false;
                for b in &contract_batch {
                    let Some(sz) = block_wire_size(b) else {
                        encode_failed = true;
                        break;
                    };
                    batch_size =
                        batch_size.saturating_add(sz.saturating_add(content_entry_size(b)));
                    let Some(ps) = block_proto_size(b) else {
                        encode_failed = true;
                        break;
                    };
                    batch_proto_size = batch_proto_size.saturating_add(ps);
                }
                if encode_failed {
                    tracing::debug!(
                        target: targets::PILLAR,
                        submodule = "content-selector",
                        addresses = contract_batch.len(),
                        "content selector: dropping contract batch with unencodable block"
                    );
                    for dropped in contract_batch.drain(..) {
                        skipped_addresses.insert(dropped.address);
                    }
                    continue;
                }
                if size_estimate.saturating_add(batch_size) > MAX_DETAILED_MOMENTUM_WIRE_SIZE {
                    tracing::debug!(
                        target: targets::PILLAR,
                        submodule = "content-selector",
                        addresses = contract_batch.len(),
                        "content selector: dropping contract batch over byte budget"
                    );
                    for dropped in contract_batch.drain(..) {
                        skipped_addresses.insert(dropped.address);
                    }
                    continue;
                }
                if proto_size_estimate.saturating_add(batch_proto_size) > MAX_MOMENTUM_CONTENT_BYTES
                {
                    tracing::debug!(
                        target: targets::PILLAR,
                        submodule = "content-selector",
                        addresses = contract_batch.len(),
                        "content selector: dropping contract batch over protobuf budget"
                    );
                    for dropped in contract_batch.drain(..) {
                        skipped_addresses.insert(dropped.address);
                    }
                    continue;
                }
                proto_size_estimate = proto_size_estimate.saturating_add(batch_proto_size);
                size_estimate = size_estimate.saturating_add(batch_size);
                contract_block_count = contract_block_count.saturating_add(contract_batch.len());
                to_commit.append(&mut contract_batch);
            } else {
                // Blocks are sorted so that a lower-height block from the same address is
                // always processed first. Once a block is skipped, every descendant from that
                // address must also be skipped, otherwise the momentum would contain a gap in
                // that address' chain.
                if skipped_addresses.contains(&block.address) {
                    continue;
                }
                if base_plasma.wrapping_add(block.base_plasma)
                    > self.plasma.config().max_base_plasma_in_momentum
                {
                    skipped_addresses.insert(block.address);
                    continue;
                }
                if !self.plasma.valid_price(block) {
                    skipped_addresses.insert(block.address);
                    continue;
                }
                // Byte-budget check: skip this block (and all its descendants) if it would push
                // the RLP-encoded DetailedMomentum size over the limit (issue #131
                // defense-in-depth).
                //
                // Quick lower bound: if the raw field lengths already exceed the remaining
                // budget, skip the expensive RLP encoding.
                let mut lower_bound = block
                    .data
                    .len()
                    .saturating_add(block.public_key.len())
                    .saturating_add(block.signature.len());
                for d in block.descendant_blocks.iter() {
                    lower_bound = lower_bound
                        .saturating_add(d.data.len())
                        .saturating_add(d.public_key.len())
                        .saturating_add(d.signature.len());
                }
                let entry_size = content_entry_size(block);
                if size_estimate
                    .saturating_add(lower_bound)
                    .saturating_add(entry_size)
                    > MAX_DETAILED_MOMENTUM_WIRE_SIZE
                {
                    tracing::debug!(
                        target: targets::PILLAR,
                        submodule = "content-selector",
                        address = %block.address,
                        height = block.height,
                        "content selector: skipping block over byte budget (lower bound)"
                    );
                    skipped_addresses.insert(block.address);
                    continue;
                }
                let Some(wire_size) = block_wire_size(block) else {
                    tracing::debug!(
                        target: targets::PILLAR,
                        submodule = "content-selector",
                        address = %block.address,
                        height = block.height,
                        "content selector: skipping unencodable block"
                    );
                    skipped_addresses.insert(block.address);
                    continue;
                };
                let Some(proto_size) = block_proto_size(block) else {
                    tracing::debug!(
                        target: targets::PILLAR,
                        submodule = "content-selector",
                        address = %block.address,
                        height = block.height,
                        "content selector: skipping unserializable block"
                    );
                    skipped_addresses.insert(block.address);
                    continue;
                };
                let block_size = wire_size.saturating_add(entry_size);
                if size_estimate.saturating_add(block_size) > MAX_DETAILED_MOMENTUM_WIRE_SIZE {
                    tracing::debug!(
                        target: targets::PILLAR,
                        submodule = "content-selector",
                        address = %block.address,
                        height = block.height,
                        "content selector: skipping block over byte budget"
                    );
                    skipped_addresses.insert(block.address);
                    continue;
                }
                if proto_size_estimate.saturating_add(proto_size) > MAX_MOMENTUM_CONTENT_BYTES {
                    tracing::debug!(
                        target: targets::PILLAR,
                        submodule = "content-selector",
                        address = %block.address,
                        height = block.height,
                        "content selector: skipping block over protobuf budget"
                    );
                    skipped_addresses.insert(block.address);
                    continue;
                }
                proto_size_estimate = proto_size_estimate.saturating_add(proto_size);
                size_estimate = size_estimate.saturating_add(block_size);
                base_plasma = base_plasma.wrapping_add(block.base_plasma);
                to_commit.push(block);
            }
        }
        (to_commit, peak_contract_batch_cap)
    }

    /// Returns [`Ordering::Greater`] when `a` should be emitted before `b`,
    /// [`Ordering::Less`] when after, and [`Ordering::Equal`] when the two are
    /// indistinguishable (`compareBlockPriority`).
    ///
    /// Higher-priced blocks come first; an exact price tie is broken by the larger block hash.
    fn compare_block_priority(&self, a: &AccountBlock, b: &AccountBlock) -> Ordering {
        match self.plasma.higher_price(a, b) {
            Ok(()) => Ordering::Greater,
            Err(DpError::BlockPriceSame) => a.hash.as_bytes()[..].cmp(&b.hash.as_bytes()[..]),
            Err(DpError::BlockPriceWorse) => Ordering::Less,
        }
    }
}

/// 1:1 port of Go's `container/heap` (`heap.Init`, `heap.Pop`, `heap.Fix`, `up`, `down`).
///
/// The sift order is reproduced exactly so that ties (and any non-transitive price comparison
/// between blocks with zero base plasma) resolve identically to go-zenon.
mod go_heap {
    /// Go's `heap.Interface` (embedding `sort.Interface`). `pop` removes and drops the last
    /// element (`Pop() any` with the returned value unused by the selector).
    pub(super) trait Interface {
        fn len(&self) -> usize;
        fn less(&self, i: usize, j: usize) -> bool;
        fn swap(&mut self, i: usize, j: usize);
        fn pop(&mut self);
    }

    /// Establishes the heap invariants (`heap.Init`). O(n).
    pub(super) fn init<H: Interface>(h: &mut H) {
        let n = h.len();
        // for i := n/2 - 1; i >= 0; i--
        let mut i = n / 2;
        while i > 0 {
            i -= 1;
            down(h, i, n);
        }
    }

    /// Removes the minimum element (according to `less`) from the heap (`heap.Pop`).
    ///
    /// Equivalent to swapping the root with the last element, sifting the new root down over
    /// `n - 1` elements, then calling `Interface::pop`.
    pub(super) fn pop<H: Interface>(h: &mut H) {
        let n = h.len() - 1;
        h.swap(0, n);
        down(h, 0, n);
        h.pop();
    }

    /// Re-establishes the heap ordering after the element at index `i` has changed its value
    /// (`heap.Fix`).
    pub(super) fn fix<H: Interface>(h: &mut H, i: usize) {
        let n = h.len();
        if !down(h, i, n) {
            up(h, i);
        }
    }

    fn up<H: Interface>(h: &mut H, mut j: usize) {
        loop {
            // i := (j - 1) / 2 // parent; Go's truncating division yields i == j == 0 at the root.
            if j == 0 {
                break;
            }
            let i = (j - 1) / 2;
            if !h.less(j, i) {
                break;
            }
            h.swap(i, j);
            j = i;
        }
    }

    fn down<H: Interface>(h: &mut H, i0: usize, n: usize) -> bool {
        let mut i = i0;
        while let Some(j1) = i.checked_mul(2).and_then(|v| v.checked_add(1)) {
            if j1 >= n {
                break;
            }
            let mut j = j1; // left child
            let j2 = j1 + 1;
            if j2 < n && h.less(j2, j1) {
                j = j2; // = 2*i + 2  // right child
            }
            if !h.less(j, i) {
                break;
            }
            h.swap(i, j);
            i = j;
        }
        i > i0
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// Records the exact swap sequence so the sift order can be pinned against Go's
        /// `container/heap` (min-heap over `i32`).
        struct Recorder {
            items: Vec<i32>,
            swaps: Vec<(usize, usize)>,
        }

        impl Interface for Recorder {
            fn len(&self) -> usize {
                self.items.len()
            }
            fn less(&self, i: usize, j: usize) -> bool {
                self.items[i] < self.items[j]
            }
            fn swap(&mut self, i: usize, j: usize) {
                self.swaps.push((i, j));
                self.items.swap(i, j);
            }
            fn pop(&mut self) {
                self.items.pop();
            }
        }

        // Go reference (container/heap, go1.27.1):
        //   h := &IntHeap{5, 2, 8, 1, 9, 3}; heap.Init(h)  -> [1 2 3 5 9 8]
        //   swaps during Init: (2,5) (1,3) (0,1) (1,3)
        #[test]
        fn init_matches_go_sift_order() {
            let mut r = Recorder {
                items: vec![5, 2, 8, 1, 9, 3],
                swaps: Vec::new(),
            };
            init(&mut r);
            assert_eq!(r.items, vec![1, 2, 3, 5, 9, 8]);
            assert_eq!(r.swaps, vec![(2, 5), (1, 3), (0, 1), (1, 3)]);
        }

        // Go reference (container/heap, go1.27.1): Init then Pop until empty over
        // {7, 3, 9, 1, 4, 4, 0, 8}, recording only the swaps made by the Pops.
        #[test]
        fn pop_matches_go_sift_order() {
            let mut r = Recorder {
                items: vec![7, 3, 9, 1, 4, 4, 0, 8],
                swaps: Vec::new(),
            };
            init(&mut r);
            r.swaps.clear();
            let mut out = Vec::new();
            while r.len() > 0 {
                out.push(r.items[0]);
                pop(&mut r);
            }
            assert_eq!(out, vec![0, 1, 3, 4, 4, 7, 8, 9]);
            assert_eq!(
                r.swaps,
                vec![
                    (0, 7),
                    (0, 1),
                    (1, 3),
                    (0, 6),
                    (0, 1),
                    (1, 4),
                    (0, 5),
                    (0, 1),
                    (0, 4),
                    (0, 2),
                    (0, 3),
                    (0, 1),
                    (0, 2),
                    (0, 1),
                    (0, 1),
                    (0, 0),
                ]
            );
        }

        // Go reference (container/heap, go1.27.1): Init over {1, 5, 2, 6, 7, 3}, then
        // items[0] = 10; Fix(h, 0) -> [2 5 3 6 7 10] swaps (0,2) (2,5);
        // then items[4] = 0; Fix(h, 4) -> [0 2 3 6 5 10] swaps (1,4) (0,1).
        #[test]
        fn fix_matches_go_sift_order() {
            let mut r = Recorder {
                items: vec![1, 5, 2, 6, 7, 3],
                swaps: Vec::new(),
            };
            init(&mut r);
            r.swaps.clear();
            r.items[0] = 10;
            fix(&mut r, 0);
            assert_eq!(r.items, vec![2, 5, 3, 6, 7, 10]);
            assert_eq!(r.swaps, vec![(0, 2), (2, 5)]);
            r.swaps.clear();
            r.items[4] = 0;
            fix(&mut r, 4);
            assert_eq!(r.items, vec![0, 2, 3, 6, 5, 10]);
            assert_eq!(r.swaps, vec![(1, 4), (0, 1)]);
        }
    }
}
