//! Momentum-acknowledged spork recency rule (issue #227; `chain/acknowledgement_recency.go`).

use std::collections::HashMap;
use std::sync::Arc;

use zenon_abi::definition::{read_all_sporks, Spork};
use zenon_common::params::ProtocolParams;
use zenon_common::types::{
    is_embedded_address, Address, Hash, HashHeight, ImplementedSpork, SPORK_CONTRACT,
};
use zenon_nom::{AccountBlock, Momentum};

use crate::error::ChainError;
use crate::store::{Cache, Momentum as MomentumStoreTrait};

/// Function returning the chain cache view at a committed momentum, or `None` if unavailable
/// (`chain.CacheStoreAt`).
pub type CacheStoreAt = Arc<dyn Fn(HashHeight) -> Option<Arc<dyn Cache>> + Send + Sync>;

type MomentumByHeightFn = Box<dyn Fn(u64) -> Result<Option<Momentum>, ChainError> + Send + Sync>;

/// Momentum-acknowledged spork recency rule bound to one parent momentum `P`
/// (`chain.AcknowledgementRequirement`).
///
/// Active once `DynamicPlasmaSpork` is enforced at `P`: every user account block confirmed
/// after `P` must acknowledge a canonical momentum `M` (`<= P`) at which every spork enforced
/// at `P` is already enforced according to the chain cache at `M`.
///
/// Embedded account blocks are unconditionally exempt.
pub struct AcknowledgementRequirement {
    parent: HashHeight,
    enforced: Vec<Hash>,
    momentum_by_height: MomentumByHeightFn,
    cache_at: Option<CacheStoreAt>,
    results: HashMap<HashHeight, Result<(), Arc<ChainError>>>,
}

impl AcknowledgementRequirement {
    /// Builds the acknowledgement recency rule for the momentum extending `parent` using the
    /// `DynamicPlasmaSpork` ID from `params` (`chain.NewAcknowledgementRequirement`).
    ///
    /// Returns `Ok(None)` when `DynamicPlasmaSpork` is not yet enforced at `parent`.
    pub fn new(
        parent: Option<Arc<dyn MomentumStoreTrait>>,
        cache_at: Option<CacheStoreAt>,
        params: &ProtocolParams,
    ) -> Result<Option<Self>, ChainError> {
        let Some(parent) = parent else {
            return Err(ChainError::Other(
                "acknowledgement requirement: no parent momentum store".into(),
            ));
        };
        let parent_id = parent.identifier();
        let parent_for_sporks = Arc::clone(&parent);
        let sporks_fn = move || -> Result<Vec<Spork>, ChainError> {
            let account = parent_for_sporks.get_account_store(SPORK_CONTRACT);
            Ok(read_all_sporks(&*account.storage())?)
        };
        let momentum_by_height: MomentumByHeightFn =
            Box::new(move |h| parent.get_momentum_by_height(h));

        Self::build(
            parent_id,
            sporks_fn,
            momentum_by_height,
            cache_at,
            params.spork_ids.dynamic_plasma.spork_id,
        )
    }

    pub(crate) fn build<F>(
        parent: HashHeight,
        sporks: F,
        momentum_by_height: MomentumByHeightFn,
        cache_at: Option<CacheStoreAt>,
        dynamic_plasma_spork_id: Hash,
    ) -> Result<Option<Self>, ChainError>
    where
        F: FnOnce() -> Result<Vec<Spork>, ChainError>,
    {
        // No spork is enforced at genesis (Height-1 rule).
        if parent.height <= 1 {
            return Ok(None);
        }
        let defined = sporks().map_err(|err| {
            ChainError::Other(format!(
                "acknowledgement requirement: reading sporks at parent {parent:?}: {err}"
            ))
        })?;

        let mut gated = false;
        let mut enforced = Vec::with_capacity(defined.len());
        for spork in defined {
            if !spork.activated || spork.enforcement_height > parent.height {
                continue;
            }
            if spork.id == dynamic_plasma_spork_id {
                gated = true;
            }
            enforced.push(spork.id);
        }
        if !gated {
            return Ok(None);
        }

        // Deterministic ordering so the first missing spork named in an error is identical
        // across every node.
        enforced.sort_by(|a, b| a.bytes().cmp(b.bytes()));

        Ok(Some(Self {
            parent,
            enforced,
            momentum_by_height,
            cache_at,
            results: HashMap::new(),
        }))
    }

    /// Checks whether `block` satisfies the acknowledgement recency rule
    /// (`AcknowledgementRequirement.Check`).
    pub fn check(&mut self, block: &AccountBlock) -> Result<(), ChainError> {
        if is_embedded_address(block.address) {
            return Ok(());
        }
        let acknowledged = block.momentum_acknowledged;
        if let Some(cached) = self.results.get(&acknowledged) {
            return match cached {
                Ok(()) => Ok(()),
                Err(e) => Err(ChainError::Shared(Arc::clone(e))),
            };
        }
        let result = self.evaluate(acknowledged);
        match result {
            Ok(()) => {
                self.results.insert(acknowledged, Ok(()));
                Ok(())
            }
            Err(e) => {
                let shared = Arc::new(e);
                self.results.insert(acknowledged, Err(Arc::clone(&shared)));
                Err(ChainError::Shared(shared))
            }
        }
    }

    fn evaluate(&self, acknowledged: HashHeight) -> Result<(), ChainError> {
        if acknowledged == self.parent {
            return Ok(());
        }
        if acknowledged.height > self.parent.height {
            return Err(ChainError::MomentumAcknowledgedNotCanonical(format!(
                "acknowledged {acknowledged:?} is above parent {:?}",
                self.parent
            )));
        }
        let momentum = (self.momentum_by_height)(acknowledged.height).map_err(|err| {
            ChainError::Other(format!(
                "acknowledgement requirement: reading momentum at height {}: {err}",
                acknowledged.height
            ))
        })?;
        let Some(momentum) = momentum else {
            return Err(ChainError::MomentumAcknowledgedNotCanonical(format!(
                "acknowledged {acknowledged:?}, parent {:?}",
                self.parent
            )));
        };
        if momentum.hash != acknowledged.hash {
            return Err(ChainError::MomentumAcknowledgedNotCanonical(format!(
                "acknowledged {acknowledged:?}, parent {:?}",
                self.parent
            )));
        }

        let cache = self.cache_at.as_ref().and_then(|f| f(acknowledged));
        let Some(cache) = cache else {
            return Err(ChainError::Other(format!(
                "acknowledgement requirement: no cache store at {acknowledged:?}"
            )));
        };

        for &id in &self.enforced {
            let active = cache
                .is_spork_active(&ImplementedSpork { spork_id: id })
                .map_err(|err| {
                    ChainError::Other(format!(
                        "acknowledgement requirement: reading spork {id} at {acknowledged:?}: {err}"
                    ))
                })?;
            if !active {
                return Err(ChainError::StaleMomentumAcknowledged(format!(
                    "spork {id} is enforced at parent height {} but not at acknowledged height {}",
                    self.parent.height, acknowledged.height
                )));
            }
        }
        Ok(())
    }

    /// Filters `blocks` without mutating the input, dropping each account's lowest failing user
    /// block and every block of that account above it while preserving relative order
    /// (`AcknowledgementRequirement.Filter`).
    pub fn filter<F>(
        &mut self,
        blocks: &[AccountBlock],
        mut on_skip: Option<F>,
    ) -> Vec<AccountBlock>
    where
        F: FnMut(&AccountBlock, &ChainError),
    {
        struct Cut {
            index: usize,
            height: u64,
            err: ChainError,
        }

        let mut cuts: HashMap<Address, Cut> = HashMap::new();
        for (idx, block) in blocks.iter().enumerate() {
            if let Err(err) = self.check(block) {
                let replace = match cuts.get(&block.address) {
                    None => true,
                    Some(existing) => block.height < existing.height,
                };
                if replace {
                    cuts.insert(
                        block.address,
                        Cut {
                            index: idx,
                            height: block.height,
                            err,
                        },
                    );
                }
            }
        }
        if cuts.is_empty() {
            return blocks.to_vec();
        }
        if let Some(ref mut cb) = on_skip {
            for (idx, block) in blocks.iter().enumerate() {
                if let Some(cut) = cuts.get(&block.address) {
                    if cut.index == idx {
                        cb(block, &cut.err);
                    }
                }
            }
        }
        let mut kept = Vec::with_capacity(blocks.len());
        for block in blocks {
            if let Some(cut) = cuts.get(&block.address) {
                if block.height >= cut.height {
                    continue;
                }
            }
            kept.push(block.clone());
        }
        kept
    }
}

/// Convenience helper matching Go's nil-receiver `AcknowledgementRequirement.Check`.
pub fn check_opt_requirement(
    req: Option<&mut AcknowledgementRequirement>,
    block: &AccountBlock,
) -> Result<(), ChainError> {
    match req {
        Some(r) => r.check(block),
        None => Ok(()),
    }
}

/// Convenience helper matching Go's nil-receiver `AcknowledgementRequirement.Filter`.
pub fn filter_opt_requirement<F>(
    req: Option<&mut AcknowledgementRequirement>,
    blocks: &[AccountBlock],
    on_skip: Option<F>,
) -> Vec<AccountBlock>
where
    F: FnMut(&AccountBlock, &ChainError),
{
    match req {
        Some(r) => r.filter(blocks, on_skip),
        None => blocks.to_vec(),
    }
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use num_bigint::BigInt;
    use zenon_abi::definition::{PillarInfo, PlasmaVariables, TokenInfo};
    use zenon_common::db::{new_mem_db, Db, Patch};
    use zenon_common::params::SporkKind;
    use zenon_common::types::{
        AccountHeader, PillarDelegationDetail, ZenonTokenStandard, PLASMA_CONTRACT,
    };
    use zenon_nom::{
        DetailedMomentum, MomentumTransaction, BLOCK_TYPE_CONTRACT_RECEIVE,
        BLOCK_TYPE_CONTRACT_SEND, BLOCK_TYPE_USER_SEND,
    };

    use crate::account::new_account_store;
    use crate::error::is_acknowledgement_rejection;
    use crate::store::{Account, AccountMailbox, Genesis};

    use super::*;

    fn ack_hash(height: u64) -> Hash {
        let mut b = [0u8; 32];
        b[0] = 0xac;
        b[1] = (height >> 8) as u8;
        b[2] = height as u8;
        Hash(b)
    }

    fn ack_at(height: u64) -> HashHeight {
        HashHeight::new(ack_hash(height), height)
    }

    fn canonical_at() -> MomentumByHeightFn {
        Box::new(|height| {
            Ok(Some(Momentum {
                hash: ack_hash(height),
                height,
                ..Default::default()
            }))
        })
    }

    struct ScriptedCache {
        identifier: HashHeight,
        active_from: HashMap<Hash, u64>,
        err: Option<String>,
    }

    impl Cache for ScriptedCache {
        fn identifier(&self) -> HashHeight {
            self.identifier
        }
        fn get_stake_beneficial_amount(&self, _: Address) -> Result<BigInt, ChainError> {
            Ok(BigInt::ZERO)
        }
        fn get_chain_plasma(&self, _: Address) -> Result<BigInt, ChainError> {
            Ok(BigInt::ZERO)
        }
        fn is_spork_active(&self, spork: &ImplementedSpork) -> Result<bool, ChainError> {
            if let Some(ref e) = self.err {
                return Err(ChainError::Other(e.clone()));
            }
            Ok(self
                .active_from
                .get(&spork.spork_id)
                .is_some_and(|&from| from <= self.identifier.height))
        }
        fn apply_momentum(&self, _: &DetailedMomentum, _: &Patch) -> Result<(), ChainError> {
            Ok(())
        }
        fn changes(&self) -> Result<Patch, ChainError> {
            Ok(Patch::new())
        }
    }

    fn scripted_cache_at(active_from: HashMap<Hash, u64>) -> CacheStoreAt {
        Arc::new(move |identifier| {
            Some(Arc::new(ScriptedCache {
                identifier,
                active_from: active_from.clone(),
                err: None,
            }) as Arc<dyn Cache>)
        })
    }

    fn enforced_spork(id: Hash, height: u64) -> Spork {
        Spork {
            id,
            name: "s".into(),
            description: "d".into(),
            activated: true,
            enforcement_height: height,
        }
    }

    fn user_block(address: Address, height: u64, acknowledged: HashHeight) -> AccountBlock {
        AccountBlock {
            address,
            block_type: BLOCK_TYPE_USER_SEND,
            height,
            momentum_acknowledged: acknowledged,
            ..Default::default()
        }
    }

    fn gate_id() -> Hash {
        let mut h = [0u8; 32];
        h[0] = 0x0a;
        Hash(h)
    }

    fn other_spork_id() -> Hash {
        let mut h = [0u8; 32];
        h[0] = 0x0b;
        Hash(h)
    }

    fn ack_user() -> Address {
        let mut a = [0u8; 20];
        a[1] = 0xa1;
        Address(a)
    }

    fn ack_other_user() -> Address {
        let mut a = [0u8; 20];
        a[1] = 0xa2;
        Address(a)
    }

    fn must_requirement(
        parent: u64,
        sporks: Vec<Spork>,
        cache_at: Option<CacheStoreAt>,
    ) -> AcknowledgementRequirement {
        AcknowledgementRequirement::build(
            ack_at(parent),
            || Ok(sporks),
            canonical_at(),
            cache_at,
            gate_id(),
        )
        .unwrap()
        .expect("expected rule to apply")
    }

    #[test]
    fn stale_acknowledgement_rejected_after_enforcement() {
        let gate = gate_id();
        const H: u64 = 100;
        let cache = Some(scripted_cache_at(HashMap::from([(gate, H)])));

        let at_h = AcknowledgementRequirement::build(
            ack_at(H - 1),
            || Ok(vec![enforced_spork(gate, H)]),
            canonical_at(),
            cache.clone(),
            gate,
        )
        .unwrap();
        assert!(at_h.is_none());

        let mut after_h = must_requirement(H, vec![enforced_spork(gate, H)], cache.clone());
        let err = after_h
            .check(&user_block(ack_user(), 1, ack_at(H - 1)))
            .unwrap_err();
        assert!(err.is_stale_momentum_acknowledged());
        after_h
            .check(&user_block(ack_user(), 1, ack_at(H)))
            .unwrap();

        let mut later = must_requirement(H + 50, vec![enforced_spork(gate, H)], cache);
        later
            .check(&user_block(ack_user(), 1, ack_at(H + 10)))
            .unwrap();
        assert!(later
            .check(&user_block(ack_user(), 1, ack_at(H - 1)))
            .unwrap_err()
            .is_stale_momentum_acknowledged());
    }

    #[test]
    fn two_sporks_enforced_order_independent() {
        let gate = gate_id();
        let other = other_spork_id();
        let cache = Some(scripted_cache_at(HashMap::from([
            (gate, 100),
            (other, 200),
        ])));
        let orders = [
            vec![enforced_spork(gate, 100), enforced_spork(other, 200)],
            vec![enforced_spork(other, 200), enforced_spork(gate, 100)],
        ];
        for order in orders {
            let mut req = must_requirement(250, order, cache.clone());
            assert!(req
                .check(&user_block(ack_user(), 1, ack_at(150)))
                .unwrap_err()
                .is_stale_momentum_acknowledged());
            req.check(&user_block(ack_user(), 1, ack_at(200))).unwrap();
        }
    }

    #[test]
    fn inactive_and_scheduled_sporks_impose_nothing() {
        let gate = gate_id();
        let other = other_spork_id();
        let mut inactive_id = [0u8; 32];
        inactive_id[0] = 0x0c;
        let cache = Some(scripted_cache_at(HashMap::from([(gate, 100)])));
        let mut req = must_requirement(
            150,
            vec![
                enforced_spork(gate, 100),
                Spork {
                    id: Hash(inactive_id),
                    name: "".into(),
                    description: "".into(),
                    activated: false,
                    enforcement_height: 0,
                },
                enforced_spork(other, 151),
            ],
            cache,
        );
        req.check(&user_block(ack_user(), 1, ack_at(120))).unwrap();

        let mut later = must_requirement(
            151,
            vec![enforced_spork(gate, 100), enforced_spork(other, 151)],
            Some(scripted_cache_at(HashMap::from([
                (gate, 100),
                (other, 151),
            ]))),
        );
        assert!(later
            .check(&user_block(ack_user(), 1, ack_at(150)))
            .unwrap_err()
            .is_stale_momentum_acknowledged());
    }

    #[test]
    fn delayed_activation_receive() {
        let gate = gate_id();
        const A: u64 = 100;
        const R: u64 = 120;
        const P: u64 = 130;
        let mut req = must_requirement(
            P,
            vec![enforced_spork(gate, A + 6)],
            Some(scripted_cache_at(HashMap::from([(gate, R)]))),
        );
        for acknowledged in [A + 6, R - 1] {
            assert!(req
                .check(&user_block(ack_user(), 1, ack_at(acknowledged)))
                .unwrap_err()
                .is_stale_momentum_acknowledged());
        }
        for acknowledged in [R, P] {
            req.check(&user_block(ack_user(), 1, ack_at(acknowledged)))
                .unwrap();
        }
    }

    #[test]
    fn pre_activation_parent_and_genesis_unaffected() {
        let gate = gate_id();
        let other = other_spork_id();
        for sporks in [
            vec![],
            vec![enforced_spork(other, 10)],
            vec![Spork {
                id: gate,
                name: "".into(),
                description: "".into(),
                activated: false,
                enforcement_height: 0,
            }],
            vec![enforced_spork(gate, 101)],
        ] {
            let req = AcknowledgementRequirement::build(
                ack_at(100),
                || Ok(sporks),
                canonical_at(),
                None,
                gate,
            )
            .unwrap();
            assert!(req.is_none());
        }

        // Genesis never reads sporks at all.
        let req = AcknowledgementRequirement::build(
            ack_at(1),
            || panic!("sporks read at genesis"),
            canonical_at(),
            None,
            gate,
        )
        .unwrap();
        assert!(req.is_none());

        let blocks = vec![user_block(ack_user(), 1, ack_at(1))];
        check_opt_requirement(None, &blocks[0]).unwrap();
        let got = filter_opt_requirement(
            None,
            &blocks,
            Option::<fn(&AccountBlock, &ChainError)>::None,
        );
        assert_eq!(got.len(), 1);
    }

    #[test]
    fn embedded_blocks_exempt() {
        let gate = gate_id();
        let mut req = must_requirement(150, vec![enforced_spork(gate, 100)], None);
        for bt in [BLOCK_TYPE_CONTRACT_RECEIVE, BLOCK_TYPE_CONTRACT_SEND] {
            let block = AccountBlock {
                address: PLASMA_CONTRACT,
                block_type: bt,
                height: 5,
                momentum_acknowledged: ack_at(3),
                ..Default::default()
            };
            req.check(&block).unwrap();
        }
    }

    #[test]
    fn non_canonical_acknowledgement_rejected() {
        let gate = gate_id();
        let mut req = must_requirement(
            150,
            vec![enforced_spork(gate, 100)],
            Some(scripted_cache_at(HashMap::from([(gate, 100)]))),
        );
        let mut bad_h = [0u8; 32];
        bad_h[0] = 0xff;
        for acknowledged in [HashHeight::new(Hash(bad_h), 140), ack_at(151)] {
            assert!(req
                .check(&user_block(ack_user(), 1, acknowledged))
                .unwrap_err()
                .is_momentum_acknowledged_not_canonical());
        }
    }

    #[test]
    fn spork_read_failure_is_error_not_rejection() {
        let gate = gate_id();
        let err = AcknowledgementRequirement::build(
            ack_at(150),
            || Err(ChainError::Other("injected read failure".into())),
            canonical_at(),
            None,
            gate,
        )
        .err()
        .expect("expected read error");
        assert!(err.to_string().contains("injected read failure"));
        assert!(!is_acknowledgement_rejection(&err));

        let block = user_block(ack_user(), 1, ack_at(120));
        let mut cases: Vec<(&str, AcknowledgementRequirement)> = vec![
            (
                "cache read error",
                must_requirement(
                    150,
                    vec![enforced_spork(gate, 100)],
                    Some(Arc::new(|identifier| {
                        Some(Arc::new(ScriptedCache {
                            identifier,
                            active_from: HashMap::new(),
                            err: Some("injected read failure".into()),
                        }) as Arc<dyn Cache>)
                    })),
                ),
            ),
            (
                "no cache store",
                must_requirement(
                    150,
                    vec![enforced_spork(gate, 100)],
                    Some(Arc::new(|_| None)),
                ),
            ),
            (
                "no cache reader",
                must_requirement(150, vec![enforced_spork(gate, 100)], None),
            ),
            (
                "momentum read error",
                AcknowledgementRequirement::build(
                    ack_at(150),
                    || Ok(vec![enforced_spork(gate, 100)]),
                    Box::new(|_| Err(ChainError::Other("injected read failure".into()))),
                    Some(scripted_cache_at(HashMap::from([(gate, 100)]))),
                    gate,
                )
                .unwrap()
                .unwrap(),
            ),
        ];

        for (name, req) in &mut cases {
            let err = req.check(&block).unwrap_err();
            assert!(
                !is_acknowledgement_rejection(&err),
                "{name}: got rejection instead of read error: {err}"
            );
        }
    }

    struct RecencyParentStore {
        identifier: HashHeight,
        account_db: Arc<dyn Db>,
    }

    impl Genesis for RecencyParentStore {
        fn chain_identifier(&self) -> u64 {
            1
        }
        fn is_genesis_momentum(&self, _: Hash) -> bool {
            false
        }
        fn get_genesis_momentum(&self) -> Momentum {
            Momentum::default()
        }
        fn get_genesis_transaction(&self) -> MomentumTransaction {
            MomentumTransaction::new(Momentum::default(), Patch::new())
        }
        fn get_spork_address(&self) -> Option<Address> {
            None
        }
    }

    impl MomentumStoreTrait for RecencyParentStore {
        fn identifier(&self) -> HashHeight {
            self.identifier
        }
        fn get_frontier_momentum(&self) -> Result<Option<Momentum>, ChainError> {
            Ok(None)
        }
        fn get_momentum_by_hash(&self, _: Hash) -> Result<Option<Momentum>, ChainError> {
            Ok(None)
        }
        fn get_momentum_by_height(&self, height: u64) -> Result<Option<Momentum>, ChainError> {
            Ok(Some(Momentum {
                hash: ack_hash(height),
                height,
                ..Default::default()
            }))
        }
        fn get_account_block(&self, _: AccountHeader) -> Result<Option<AccountBlock>, ChainError> {
            Ok(None)
        }
        fn get_frontier_account_block(
            &self,
            _: Address,
        ) -> Result<Option<AccountBlock>, ChainError> {
            Ok(None)
        }
        fn get_account_block_by_hash(&self, _: Hash) -> Result<Option<AccountBlock>, ChainError> {
            Ok(None)
        }
        fn get_account_block_by_height(
            &self,
            _: Address,
            _: u64,
        ) -> Result<Option<AccountBlock>, ChainError> {
            Ok(None)
        }
        fn get_account_blocks_by_height(
            &self,
            _: Address,
            _: u64,
            _: u64,
        ) -> Result<Vec<AccountBlock>, ChainError> {
            Ok(Vec::new())
        }
        fn get_momentums_by_hash(
            &self,
            _: Hash,
            _: bool,
            _: u64,
        ) -> Result<Vec<Momentum>, ChainError> {
            Ok(Vec::new())
        }
        fn get_momentums_by_height(
            &self,
            _: u64,
            _: bool,
            _: u64,
        ) -> Result<Vec<Momentum>, ChainError> {
            Ok(Vec::new())
        }
        fn get_momentum_before_time(&self, _: SystemTime) -> Result<Option<Momentum>, ChainError> {
            Ok(None)
        }
        fn prefetch_momentum(&self, m: &Momentum) -> Result<DetailedMomentum, ChainError> {
            Ok(DetailedMomentum::new(m.clone(), Vec::new()))
        }
        fn get_block_which_receives(&self, _: Hash) -> Result<Option<AccountBlock>, ChainError> {
            Ok(None)
        }
        fn get_block_confirmation_height(&self, _: Hash) -> Result<u64, ChainError> {
            Ok(0)
        }
        fn get_all_defined_sporks(&self) -> Result<Vec<Spork>, ChainError> {
            Ok(Vec::new())
        }
        fn get_active_pillars(&self) -> Result<Vec<PillarInfo>, ChainError> {
            Ok(Vec::new())
        }
        fn is_spork_active(&self, _: &ImplementedSpork) -> Result<bool, ChainError> {
            Ok(false)
        }
        fn get_stake_beneficial_amount(&self, _: Address) -> Result<BigInt, ChainError> {
            Ok(BigInt::ZERO)
        }
        fn get_plasma_variables(&self) -> Result<PlasmaVariables, ChainError> {
            Ok(PlasmaVariables::default())
        }
        fn get_token_info_by_ts(&self, _: ZenonTokenStandard) -> Result<TokenInfo, ChainError> {
            Err(ChainError::Other("not implemented".into()))
        }
        fn compute_pillar_delegations(&self) -> Result<Vec<PillarDelegationDetail>, ChainError> {
            Ok(Vec::new())
        }
        fn get_account_store(&self, addr: Address) -> Arc<dyn Account> {
            new_account_store(addr, Arc::clone(&self.account_db))
        }
        fn get_account_db(&self, _: Address) -> Arc<dyn Db> {
            Arc::clone(&self.account_db)
        }
        fn get_account_mailbox(&self, addr: Address) -> Arc<dyn AccountMailbox> {
            crate::account::mailbox::new_account_mailbox(addr, new_mem_db())
        }
        fn snapshot(&self) -> Arc<dyn MomentumStoreTrait> {
            Arc::new(RecencyParentStore {
                identifier: self.identifier,
                account_db: self.account_db.snapshot(),
            })
        }
        fn changes(&self) -> Result<Patch, ChainError> {
            Ok(Patch::new())
        }
        fn add_account_block_transaction(
            &self,
            _: AccountHeader,
            _: Option<&Patch>,
        ) -> Result<(), ChainError> {
            Ok(())
        }
    }

    #[test]
    fn new_reads_spork_contract_storage_and_rejects_none_parent() {
        let gate = gate_id();
        let params = ProtocolParams::alphanet().with_spork_override(SporkKind::DynamicPlasma, gate);
        let account_db = new_mem_db();
        let storage_sub = account_db.subset(crate::account::STORAGE_KEY_PREFIX);
        enforced_spork(gate, 100).save(&*storage_sub);

        let parent: Arc<dyn MomentumStoreTrait> = Arc::new(RecencyParentStore {
            identifier: ack_at(150),
            account_db,
        });
        let mut req = AcknowledgementRequirement::new(
            Some(parent),
            Some(scripted_cache_at(HashMap::from([(gate, 100)]))),
            &params,
        )
        .unwrap()
        .expect("rule must apply");

        assert!(req
            .check(&user_block(ack_user(), 1, ack_at(99)))
            .unwrap_err()
            .is_stale_momentum_acknowledged());

        assert!(AcknowledgementRequirement::new(None, None, &params).is_err());
    }

    #[test]
    fn filter_drops_failing_suffix_and_reports_once() {
        let gate = gate_id();
        let mut req = must_requirement(
            150,
            vec![enforced_spork(gate, 100)],
            Some(scripted_cache_at(HashMap::from([(gate, 100)]))),
        );

        let contract = AccountBlock {
            address: PLASMA_CONTRACT,
            block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
            height: 9,
            momentum_acknowledged: ack_at(50),
            ..Default::default()
        };
        let fresh = user_block(ack_other_user(), 4, ack_at(140));
        let fresh_above = user_block(ack_other_user(), 5, ack_at(150));
        let kept = user_block(ack_user(), 6, ack_at(120));
        let stale = user_block(ack_user(), 7, ack_at(90));
        let dependent = user_block(ack_user(), 8, ack_at(150));

        let blocks = vec![
            contract.clone(),
            kept.clone(),
            fresh.clone(),
            stale.clone(),
            fresh_above.clone(),
            dependent,
        ];

        let mut reported: Vec<AccountBlock> = Vec::new();
        let got = req.filter(
            &blocks,
            Some(|block: &AccountBlock, err: &ChainError| {
                assert!(err.is_stale_momentum_acknowledged());
                reported.push(block.clone());
            }),
        );
        let want = vec![contract, kept, fresh, fresh_above];
        assert_eq!(got, want);
        assert_eq!(reported, vec![stale]);
        assert_eq!(blocks.len(), 6);
    }
}
