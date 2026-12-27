//! Port of Go `pillar/content_selector_acknowledgement_test.go`.

use std::sync::Arc;

use zenon_abi::definition::{PlasmaVariables, Spork};
use zenon_abi::GoString;
use zenon_chain::momentum::MomentumStore;
use zenon_chain::{AcknowledgementRequirement, CacheReader, CacheStoreAt, ChainError};
use zenon_common::math::U256;
use zenon_common::params::{ProtocolParams, SporkKind};
use zenon_common::storage::MemKv;
use zenon_common::types::{Address, Hash, HashHeight, ImplementedSpork, SPORK_CONTRACT};
use zenon_nom::{AccountBlock, Momentum, BLOCK_TYPE_USER_SEND};
use zenon_pow::DynamicPlasma;

use crate::content_selector::{
    new_momentum_content_selector, new_momentum_content_selector_with_acknowledgement,
    ContentSelector,
};
use crate::tests::stubs::write_frontier;

fn recency_hash(height: u64) -> Hash {
    let mut b = [0u8; 32];
    b[0] = 0xac;
    b[1] = height as u8;
    Hash(b)
}

fn recency_at(height: u64) -> HashHeight {
    HashHeight {
        hash: recency_hash(height),
        height,
    }
}

/// Reports the gate active from `active_from` on (`recencyCache`).
struct RecencyCache {
    identifier: HashHeight,
    gate: Hash,
    active_from: u64,
}

impl CacheReader for RecencyCache {
    fn identifier(&self) -> HashHeight {
        self.identifier
    }
    fn get_stake_beneficial_amount(&self, _address: Address) -> Result<U256, ChainError> {
        Ok(U256::ZERO)
    }
    fn get_chain_plasma(&self, _address: Address) -> Result<U256, ChainError> {
        Ok(U256::ZERO)
    }
    fn is_spork_active(&self, spork: &ImplementedSpork) -> Result<bool, ChainError> {
        Ok(spork.spork_id == self.gate && self.identifier.height >= self.active_from)
    }
}

/// The gate spork id, protocol params enforcing it as `DynamicPlasmaSpork`, and the
/// enforcement height `H` shared by the acknowledgement tests.
fn recency_gate() -> (Hash, ProtocolParams, u64) {
    let mut gate_bytes = [0u8; 32];
    gate_bytes[0] = 0x0a;
    let gate = Hash(gate_bytes);
    let params = ProtocolParams::alphanet().with_spork_override(SporkKind::DynamicPlasma, gate);
    (gate, params, 100)
}

/// The parent momentum store at height `h`: the gate spork is saved (activated, enforced from
/// `h`) in the spork contract's storage, and every height `1..=h` holds a momentum whose hash
/// is `recency_hash(height)`.
fn recency_parent(gate: Hash, h: u64) -> MomentumStore<MemKv> {
    let mut parent = MomentumStore::new_genesis();
    Spork {
        id: gate,
        name: GoString::default(),
        description: GoString::default(),
        activated: true,
        enforcement_height: h,
    }
    .save(&mut parent.account_storage_mut(SPORK_CONTRACT))
    .expect("save spork");
    for height in 1..=h {
        write_frontier(
            &mut parent,
            &Momentum {
                hash: recency_hash(height),
                height,
                ..Default::default()
            },
        );
    }
    parent
}

fn recency_requirement(gate: Hash, params: &ProtocolParams, h: u64) -> AcknowledgementRequirement {
    let parent = recency_parent(gate, h);
    assert_eq!(
        parent.identifier().expect("parent identifier"),
        recency_at(h),
        "parent fixture must sit at H"
    );
    let cache_at: CacheStoreAt = Arc::new(move |identifier| {
        Some(Arc::new(RecencyCache {
            identifier,
            gate,
            active_from: h,
        }) as Arc<dyn CacheReader>)
    });
    let requirement = AcknowledgementRequirement::new(Some(parent), Some(cache_at), params)
        .expect("build acknowledgement requirement");
    assert!(requirement.is_some(), "rule must apply at parent H");
    requirement.expect("rule must apply at parent H")
}

fn recency_plasma() -> DynamicPlasma {
    let config = PlasmaVariables {
        max_base_plasma_in_momentum: 21000 * 10,
        ..Default::default()
    };
    DynamicPlasma::new(
        &Momentum {
            next_fusion_price: 1000,
            next_work_price: 1000,
            version: 2,
            ..Default::default()
        },
        config,
    )
}

fn candidate(address: Address, height: u64, acknowledged: u64) -> AccountBlock {
    AccountBlock {
        address,
        block_type: BLOCK_TYPE_USER_SEND,
        height,
        momentum_acknowledged: recency_at(acknowledged),
        base_plasma: 21000,
        fused_plasma: 21000,
        ..Default::default()
    }
}

fn address_with(byte1: u8) -> Address {
    let mut bytes = [0u8; 20];
    bytes[1] = byte1;
    Address(bytes)
}

// The selector is fed the unpruned candidates directly, with prices and
// budgets that admit all of them: a block acknowledging below the gate's
// enforcement height H and the account's dependent block above it, whose
// own acknowledgement passes, plus another account's fresh block. With
// the rule the selector includes neither of the first two; without it
// (the plain selector) it includes all three.
#[test]
fn test_content_selector_skips_stale_acknowledgement_and_suffix() {
    let (gate, params, h) = recency_gate();
    let requirement = recency_requirement(gate, &params, h);

    let (stale, other) = (address_with(0xa1), address_with(0xa2));
    let blocks = vec![
        candidate(stale, 1, h - 1),
        candidate(stale, 2, h),
        candidate(other, 1, h),
    ];
    let plasma = recency_plasma();

    let got = new_momentum_content_selector_with_acknowledgement(plasma, Some(requirement))
        .content(&blocks);
    assert_eq!(
        got.len(),
        1,
        "selected {} blocks, want only the other account's",
        got.len()
    );
    assert_eq!(got[0], blocks[2]);

    assert_eq!(
        new_momentum_content_selector(plasma).content(&blocks).len(),
        3
    );
    assert_eq!(
        new_momentum_content_selector_with_acknowledgement(plasma, None)
            .content(&blocks)
            .len(),
        3
    );
}

// The selector's borrowed-candidate acknowledgement cut must keep exactly the blocks the
// chain's canonical `AcknowledgementRequirement::filter` keeps (in the same order), and the
// owned / shared selection paths must select exactly what `content` selects. Covers a stale
// lowest block with a dependent suffix, a stale block in the middle of an account's chain
// (offered out of height order), and untouched accounts.
#[test]
fn test_content_selector_acknowledgement_paths_match_canonical_filter() {
    let (gate, params, h) = recency_gate();
    let (a, b, c) = (address_with(0xb1), address_with(0xb2), address_with(0xb3));
    let blocks = vec![
        candidate(b, 3, h),
        candidate(a, 1, h - 1),
        candidate(b, 1, h),
        candidate(c, 1, h),
        candidate(a, 2, h),
        candidate(b, 2, h - 2),
        candidate(c, 2, h),
    ];

    let mut canonical = recency_requirement(gate, &params, h);
    let kept = canonical.filter(&blocks, None::<fn(&AccountBlock, &ChainError)>);
    assert_eq!(
        kept,
        vec![blocks[2].clone(), blocks[3].clone(), blocks[6].clone()]
    );

    let plasma = recency_plasma();
    let from_content = new_momentum_content_selector_with_acknowledgement(
        plasma,
        Some(recency_requirement(gate, &params, h)),
    )
    .content(&blocks);
    let from_kept = new_momentum_content_selector(plasma).content(&kept);
    assert_eq!(from_content, from_kept);

    let from_owned = new_momentum_content_selector_with_acknowledgement(
        plasma,
        Some(recency_requirement(gate, &params, h)),
    )
    .content_owned(blocks.clone(), |_| true);
    assert_eq!(from_owned, from_content);

    let arcs: Vec<Arc<AccountBlock>> = blocks.iter().cloned().map(Arc::new).collect();
    let from_arcs = new_momentum_content_selector_with_acknowledgement(
        plasma,
        Some(recency_requirement(gate, &params, h)),
    )
    .content_arcs(&arcs);
    let from_arcs: Vec<AccountBlock> = from_arcs.iter().map(|block| (**block).clone()).collect();
    assert_eq!(from_arcs, from_content);
}
