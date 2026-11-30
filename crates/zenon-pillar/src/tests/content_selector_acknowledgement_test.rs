//! Port of Go `pillar/content_selector_acknowledgement_test.go`.

use std::sync::Arc;

use num_bigint::BigInt;
use zenon_abi::definition::{PlasmaVariables, Spork};
use zenon_abi::GoString;
use zenon_chain::account::STORAGE_KEY_PREFIX;
use zenon_chain::store::{Cache, Momentum as MomentumStore};
use zenon_chain::{AcknowledgementRequirement, CacheStoreAt, ChainError};
use zenon_common::db::{new_mem_db, Patch};
use zenon_common::params::{ProtocolParams, SporkKind};
use zenon_common::types::{Address, Hash, HashHeight, ImplementedSpork};
use zenon_nom::{AccountBlock, DetailedMomentum, Momentum, BLOCK_TYPE_USER_SEND};
use zenon_pow::DynamicPlasma;

use crate::content_selector::{
    new_momentum_content_selector, new_momentum_content_selector_with_acknowledgement,
    ContentSelector,
};
use crate::tests::stubs::StubMomentumStore;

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

impl Cache for RecencyCache {
    fn identifier(&self) -> HashHeight {
        self.identifier
    }
    fn get_stake_beneficial_amount(&self, _address: Address) -> Result<BigInt, ChainError> {
        Ok(BigInt::ZERO)
    }
    fn get_chain_plasma(&self, _address: Address) -> Result<BigInt, ChainError> {
        Ok(BigInt::ZERO)
    }
    fn is_spork_active(&self, spork: &ImplementedSpork) -> Result<bool, ChainError> {
        Ok(spork.spork_id == self.gate && self.identifier.height >= self.active_from)
    }
    fn apply_momentum(
        &self,
        _detailed: &DetailedMomentum,
        _changes: &Patch,
    ) -> Result<(), ChainError> {
        Ok(())
    }
    fn changes(&self) -> Result<Patch, ChainError> {
        Ok(Patch::new())
    }
}

// The selector is fed the unpruned candidates directly, with prices and
// budgets that admit all of them: a block acknowledging below the gate's
// enforcement height H and the account's dependent block above it, whose
// own acknowledgement passes, plus another account's fresh block. With
// the rule the selector includes neither of the first two; without it
// (the plain selector) it includes all three.
#[test]
fn test_content_selector_skips_stale_acknowledgement_and_suffix() {
    let mut gate_bytes = [0u8; 32];
    gate_bytes[0] = 0x0a;
    let gate = Hash(gate_bytes);
    let params = ProtocolParams::alphanet().with_spork_override(SporkKind::DynamicPlasma, gate);

    const H: u64 = 100;
    let account_db = new_mem_db();
    let storage = account_db.subset(STORAGE_KEY_PREFIX);
    Spork {
        id: gate,
        name: GoString::default(),
        description: GoString::default(),
        activated: true,
        enforcement_height: H,
    }
    .save(&*storage);

    let parent: Arc<dyn MomentumStore> = Arc::new(StubMomentumStore {
        identifier: recency_at(H),
        account_db,
        momentum_hash_fn: Some(Arc::new(recency_hash)),
    });
    let cache_at: CacheStoreAt = Arc::new(move |identifier| {
        Some(Arc::new(RecencyCache {
            identifier,
            gate,
            active_from: H,
        }) as Arc<dyn Cache>)
    });
    let requirement = AcknowledgementRequirement::new(Some(parent), Some(cache_at), &params)
        .expect("build acknowledgement requirement");
    assert!(requirement.is_some(), "rule must apply at parent H");

    let mut stale_bytes = [0u8; 20];
    stale_bytes[1] = 0xa1;
    let mut other_bytes = [0u8; 20];
    other_bytes[1] = 0xa2;
    let (stale, other) = (Address(stale_bytes), Address(other_bytes));

    let candidate = |address: Address, height: u64, acknowledged: u64| AccountBlock {
        address,
        block_type: BLOCK_TYPE_USER_SEND,
        height,
        momentum_acknowledged: recency_at(acknowledged),
        base_plasma: 21000,
        fused_plasma: 21000,
        ..Default::default()
    };
    let blocks = vec![
        candidate(stale, 1, H - 1),
        candidate(stale, 2, H),
        candidate(other, 1, H),
    ];
    let config = PlasmaVariables {
        max_base_plasma_in_momentum: 21000 * 10,
        ..Default::default()
    };
    let plasma = DynamicPlasma::new(
        &Momentum {
            next_fusion_price: 1000,
            next_work_price: 1000,
            version: 2,
            ..Default::default()
        },
        config,
    );

    let got =
        new_momentum_content_selector_with_acknowledgement(plasma, requirement).content(&blocks);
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
