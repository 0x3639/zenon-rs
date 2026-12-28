//! `MomentumStore` implementation (`chain/momentum/ledger_store.go`).

use std::sync::Arc;

use zenon_common::bytes::join_bytes;
use zenon_common::params::ProtocolParams;
use zenon_common::storage::{KvRead, KvWrite, MemKv, PrefixedKv};
use zenon_common::types::{
    is_embedded_address, AccountHeader, Address, Hash, HashHeight, ZNN_TOKEN_STANDARD,
};
use zenon_nom::{Momentum as NomMomentum, MomentumTransaction, BLOCK_TYPE_GENESIS_RECEIVE};
use zenon_store::{FlatOverlay, Patch, StateView};

use crate::account::mailbox::Mailbox;
use crate::account::{AccountStore, STORAGE_KEY_PREFIX};
use crate::error::ChainError;
use crate::store::{apply_patch, write_frontier_entry, Genesis};

use super::keys::{ACCOUNT_MAILBOX_PREFIX, ACCOUNT_STORE_PREFIX};

/// Builds the 21-byte prefix `[0x03] || address[20]` for an account store subset.
#[inline]
pub fn get_account_store_prefix(address: Address) -> Vec<u8> {
    join_bytes(&[ACCOUNT_STORE_PREFIX, address.bytes()])
}

/// Builds the 21-byte prefix `[0x04] || address[20]` for an account mailbox subset.
#[inline]
pub fn get_account_mailbox_prefix(address: Address) -> Vec<u8> {
    join_bytes(&[ACCOUNT_MAILBOX_PREFIX, address.bytes()])
}

/// Builds the 22-byte prefix `[0x03] || address[20] || [0x04]` for an account's contract storage.
#[inline]
pub fn get_account_storage_prefix(address: Address) -> Vec<u8> {
    join_bytes(&[ACCOUNT_STORE_PREFIX, address.bytes(), STORAGE_KEY_PREFIX])
}

/// Concrete momentum ledger store backed by any [`KvRead`]/[`KvWrite`] database
/// (`MemKv`, `FlatOverlay`, `FrontierView`, `StagedBatchView`, `HistoricalView`).
#[derive(Clone)]
pub struct MomentumStore<S> {
    pub(crate) genesis: Option<Arc<dyn Genesis>>,
    pub(crate) kv: S,
    pub(crate) params: Arc<ProtocolParams>,
}

impl<S> MomentumStore<S> {
    /// Creates a new [`MomentumStore`] with default Alphanet [`ProtocolParams`]
    /// (`momentum.NewStore`).
    pub fn new(genesis: Option<Arc<dyn Genesis>>, kv: S) -> Self {
        Self::with_params(genesis, kv, Arc::new(ProtocolParams::default()))
    }

    /// Creates a new [`MomentumStore`] with explicit [`ProtocolParams`].
    pub fn with_params(
        genesis: Option<Arc<dyn Genesis>>,
        kv: S,
        params: Arc<ProtocolParams>,
    ) -> Self {
        Self {
            genesis,
            kv,
            params,
        }
    }

    /// Borrows the backing KV store.
    #[inline]
    pub fn kv(&self) -> &S {
        &self.kv
    }

    /// Mutably borrows the backing KV store.
    #[inline]
    pub fn kv_mut(&mut self) -> &mut S {
        &mut self.kv
    }

    /// Consumes this store and returns its backing KV store.
    #[inline]
    pub fn into_inner(self) -> S {
        self.kv
    }

    /// Returns the configured [`ProtocolParams`].
    #[inline]
    pub fn params(&self) -> &Arc<ProtocolParams> {
        &self.params
    }

    /// Returns the optional [`Genesis`] descriptor.
    #[inline]
    pub fn genesis(&self) -> Option<&Arc<dyn Genesis>> {
        self.genesis.as_ref()
    }

    /// Returns a read-only [`AccountStore`] scoped to `address` (`[0x03] || addr[20]`).
    #[inline]
    pub fn account_store(&self, address: Address) -> AccountStore<PrefixedKv<&S>> {
        AccountStore::new(
            address,
            PrefixedKv::new(&self.kv, get_account_store_prefix(address)),
        )
    }

    /// Returns a read-write [`AccountStore`] scoped to `address` (`[0x03] || addr[20]`).
    #[inline]
    pub fn account_store_mut(&mut self, address: Address) -> AccountStore<PrefixedKv<&mut S>> {
        AccountStore::new(
            address,
            PrefixedKv::new(&mut self.kv, get_account_store_prefix(address)),
        )
    }

    /// Returns a read-only [`Mailbox`] scoped to `address` (`[0x04] || addr[20]`).
    #[inline]
    pub fn account_mailbox(&self, address: Address) -> Mailbox<PrefixedKv<&S>> {
        Mailbox::new(
            address,
            PrefixedKv::new(&self.kv, get_account_mailbox_prefix(address)),
        )
    }

    /// Returns a read-write [`Mailbox`] scoped to `address` (`[0x04] || addr[20]`).
    #[inline]
    pub fn account_mailbox_mut(&mut self, address: Address) -> Mailbox<PrefixedKv<&mut S>> {
        Mailbox::new(
            address,
            PrefixedKv::new(&mut self.kv, get_account_mailbox_prefix(address)),
        )
    }

    /// Returns a read-only 1-hop contract storage view (`[0x03] || addr[20] || [0x04]`).
    #[inline]
    pub fn account_storage(&self, address: Address) -> PrefixedKv<&S> {
        PrefixedKv::new(&self.kv, get_account_storage_prefix(address))
    }

    /// Returns a read-write 1-hop contract storage view (`[0x03] || addr[20] || [0x04]`).
    #[inline]
    pub fn account_storage_mut(&mut self, address: Address) -> PrefixedKv<&mut S> {
        PrefixedKv::new(&mut self.kv, get_account_storage_prefix(address))
    }

    #[inline]
    pub(crate) fn genesis_ref(&self) -> &dyn Genesis {
        self.genesis
            .as_deref()
            .expect("momentum store has no genesis configured")
    }
}

impl MomentumStore<MemKv> {
    /// Creates an empty in-memory [`MomentumStore`] with no genesis configuration, used while
    /// building the genesis momentum (`momentum.NewGenesisStore`).
    pub fn new_genesis() -> Self {
        Self::new(None, MemKv::new())
    }

    /// Creates an empty in-memory genesis [`MomentumStore`] with explicit [`ProtocolParams`].
    pub fn new_genesis_with_params(params: Arc<ProtocolParams>) -> Self {
        Self::with_params(None, MemKv::new(), params)
    }
}

impl<'base> MomentumStore<FlatOverlay<'base>> {
    /// Creates a lock-free single-owner [`FlatOverlay`]-backed [`MomentumStore`] over `base`.
    pub fn new_overlay(
        genesis: Option<Arc<dyn Genesis>>,
        base: StateView<'base>,
        params: Arc<ProtocolParams>,
    ) -> Self {
        Self::with_params(genesis, FlatOverlay::for_nom(base), params)
    }

    /// Computes exact `SHA3_256(Patch::dump())` over active overlay mutations without materializing
    /// an intermediate dump buffer.
    pub fn changes_hash(&mut self) -> Hash {
        self.kv.stream_changes_hash()
    }

    /// Materializes active overlay mutations in ascending key order as a [`Patch`].
    pub fn into_sorted_patch(&mut self) -> Patch {
        self.kv.into_sorted_patch()
    }
}

impl<S: Send + Sync> Genesis for MomentumStore<S> {
    fn chain_identifier(&self) -> u64 {
        self.genesis_ref().chain_identifier()
    }

    fn is_genesis_momentum(&self, hash: Hash) -> bool {
        self.genesis_ref().is_genesis_momentum(hash)
    }

    fn get_genesis_momentum(&self) -> NomMomentum {
        self.genesis_ref().get_genesis_momentum()
    }

    fn get_genesis_transaction(&self) -> MomentumTransaction {
        self.genesis_ref().get_genesis_transaction()
    }

    fn get_spork_address(&self) -> Option<Address> {
        self.genesis_ref().get_spork_address()
    }
}

impl<S: KvRead> MomentumStore<S> {
    /// Returns the frontier momentum [`HashHeight`], or [`HashHeight::ZERO`] if empty, without
    /// reading that momentum (`MomentumStore.Identifier`).
    pub fn identifier(&self) -> Result<HashHeight, ChainError> {
        self.get_frontier_identifier()
    }
}

impl<S: KvWrite> MomentumStore<S> {
    /// Writes `[0x00]` frontier identifier, `[0x01]||hash` height index, and `[0x02]||height`
    /// momentum bytes.
    pub fn set_frontier(&mut self, id: HashHeight, entry_bytes: &[u8]) -> Result<(), ChainError> {
        write_frontier_entry(&mut self.kv, id, entry_bytes)
    }

    /// Applies every mutation in `patch` onto this momentum store.
    pub fn apply(&mut self, patch: &Patch) -> Result<(), ChainError> {
        apply_patch(&mut self.kv, patch)
    }

    /// Applies one confirmed account-block `patch` to its account subset, updates the cached ZNN
    /// balance, indexes the descendants and the block, updates confirmation heights, and maintains
    /// send/receive mailboxes and embedded FIFO sequencers
    /// (`MomentumStore.ApplyAccountBlockCommit`).
    pub fn add_account_block_transaction(
        &mut self,
        header: AccountHeader,
        patch: Option<&Patch>,
    ) -> Result<(), ChainError> {
        let Some(patch) = patch else {
            return Err(ChainError::Other(format!(
                "can't find patch for header {header:?}"
            )));
        };
        // Skip batched blocks.
        if patch.is_empty() {
            return Ok(());
        }

        let identifier = self.identifier()?;
        self.account_store_mut(header.address).apply(patch)?;

        // Set ZNN balance cache.
        let znn_balance = self
            .account_store(header.address)
            .get_balance(ZNN_TOKEN_STANDARD)?;
        self.set_znn_balance(header.address, znn_balance)?;

        let Some(block) = self.get_account_block(header)? else {
            return Err(ChainError::Other(format!(
                "can't find block for header {header:?}"
            )));
        };

        // The block itself comes last: below the height of the contract-receive rules one of its
        // descendants can claim to receive the same block, and then the last entry stays.
        for b in block.descendant_blocks.iter().chain([&block]) {
            self.add_account_block_header(b.header())?;
            self.set_block_confirmation_height(b.hash, identifier.height + 1)?;

            if b.is_send_block() {
                let mut oth_store = self.account_mailbox_mut(b.to_address);
                oth_store.mark_as_unreceived(b.hash)?;

                if is_embedded_address(b.to_address) {
                    oth_store.sequencer_push_back(b.header())?;
                }
            } else if b.block_type != BLOCK_TYPE_GENESIS_RECEIVE {
                let Some(from) = self.get_account_block_header_by_hash(b.from_block_hash)? else {
                    return Err(ChainError::Other(
                        "Impossible. Can't find from-block in store".into(),
                    ));
                };
                self.account_mailbox_mut(from.address)
                    .mark_block_that_receives(b.from_block_hash, b.header())?;

                self.account_mailbox_mut(b.address)
                    .mark_as_received(b.from_block_hash)?;
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use zenon_abi::definition::{DelegationInfo, PillarInfo, Spork};
    use zenon_common::math::{I512, U256};
    use zenon_common::storage::{KvError, KvIter};
    use zenon_common::types::{HashProto, ImplementedSpork, PILLAR_CONTRACT, SPORK_CONTRACT};
    use zenon_nom::{
        AccountBlock, MomentumContent, BLOCK_TYPE_CONTRACT_RECEIVE, BLOCK_TYPE_CONTRACT_SEND,
        BLOCK_TYPE_USER_RECEIVE, BLOCK_TYPE_USER_SEND,
    };

    use zenon_store::FRONTIER_IDENTIFIER_KEY;

    use super::*;
    use crate::acknowledgement_recency::AcknowledgementRequirement;

    struct FailingPutKv {
        inner: MemKv,
    }

    impl KvRead for FailingPutKv {
        fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
            self.inner.get(key)
        }

        fn iter_prefix<'a>(&'a self, prefix: &[u8]) -> Result<KvIter<'a>, KvError> {
            self.inner.iter_prefix(prefix)
        }
    }

    impl KvWrite for FailingPutKv {
        fn put(&mut self, _key: &[u8], _value: &[u8]) -> Result<(), KvError> {
            Err(KvError::Other("forced apply failure".into()))
        }

        fn delete(&mut self, _key: &[u8]) -> Result<(), KvError> {
            Err(KvError::Other("forced apply failure".into()))
        }
    }

    struct BoundedReadKv<S> {
        inner: S,
        reads: Arc<AtomicUsize>,
        limit: usize,
    }

    impl<S: KvRead> KvRead for BoundedReadKv<S> {
        fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
            let n = self.reads.fetch_add(1, Ordering::SeqCst);
            if n >= self.limit {
                return Err(KvError::Other("read budget exhausted".into()));
            }
            self.inner.get(key)
        }

        fn iter_prefix<'a>(&'a self, prefix: &[u8]) -> Result<KvIter<'a>, KvError> {
            self.inner.iter_prefix(prefix)
        }
    }

    struct FixedGenesis {
        momentum: NomMomentum,
    }

    impl Genesis for FixedGenesis {
        fn chain_identifier(&self) -> u64 {
            self.momentum.chain_identifier
        }
        fn is_genesis_momentum(&self, hash: Hash) -> bool {
            self.momentum.hash == hash
        }
        fn get_genesis_momentum(&self) -> NomMomentum {
            self.momentum.clone()
        }
        fn get_genesis_transaction(&self) -> MomentumTransaction {
            MomentumTransaction::new(self.momentum.clone(), Patch::new())
        }
        fn get_spork_address(&self) -> Option<Address> {
            None
        }
    }

    fn store_account_block<S: KvWrite>(ms: &mut MomentumStore<S>, block: &AccountBlock) {
        let data = block.serialize().unwrap();
        ms.account_store_mut(block.address)
            .set_frontier(block.identifier(), &data)
            .unwrap();
    }

    /// Below the height of the contract-receive rules a send in a contract receive can claim the
    /// address and height of another block, which can claim another address itself. Who receives it
    /// is then noted for the address in its header, as go-zenon-v1 does with the same blocks.
    #[test]
    fn a_receive_is_noted_for_the_address_in_the_header_of_the_send() {
        let mut ms = MomentumStore::new(None, MemKv::new());
        let user = Address([0x11; 20]);
        let send = AccountHeader::new(PILLAR_CONTRACT, HashHeight::new(Hash::new(b"the send"), 5));
        let other = AccountBlock {
            address: SPORK_CONTRACT,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            height: 5,
            hash: Hash::new(b"the block at its height"),
            to_address: user,
            ..Default::default()
        };
        ms.add_account_block_header(send).unwrap();
        ms.account_store_mut(PILLAR_CONTRACT)
            .set_frontier(other.identifier(), &other.serialize().unwrap())
            .unwrap();
        let mut receive = AccountBlock {
            address: user,
            block_type: BLOCK_TYPE_USER_RECEIVE,
            height: 1,
            from_block_hash: send.hash_height.hash,
            ..Default::default()
        };
        receive.hash = receive.compute_hash();
        let mut account = AccountStore::new(user, MemKv::new());
        account
            .set_frontier(receive.identifier(), &receive.serialize().unwrap())
            .unwrap();
        let mut patch = Patch::new();
        for entry in account.kv().iter_prefix(&[]).unwrap() {
            let (key, value) = entry.unwrap();
            patch.put(&key, &value);
        }
        ms.add_account_block_transaction(receive.header(), Some(&patch))
            .unwrap();

        let hash = send.hash_height.hash;
        let noted = |address| {
            ms.account_mailbox(address)
                .get_block_which_receives(hash)
                .unwrap()
        };
        assert_eq!(noted(PILLAR_CONTRACT), Some(receive.header()));
        assert_eq!(noted(SPORK_CONTRACT), None);
        assert_eq!(ms.get_block_which_receives(hash).unwrap(), Some(receive));
    }

    #[test]
    fn get_account_block_rejects_header_with_another_hash() {
        let mut ms = MomentumStore::new(None, MemKv::new());
        let mut block = AccountBlock {
            address: PILLAR_CONTRACT,
            block_type: BLOCK_TYPE_USER_SEND,
            height: 1,
            ..Default::default()
        };
        block.hash = block.compute_hash();
        store_account_block(&mut ms, &block);

        let got = ms.get_account_block(block.header()).unwrap().unwrap();
        assert_eq!(got.hash, block.hash);

        let mut other = block.header();
        other.hash_height.hash = Hash::new(b"another block at the same height");
        assert_eq!(ms.get_account_block(other).unwrap(), None);

        let mut missing = block.header();
        missing.hash_height.height = 2;
        assert_eq!(ms.get_account_block(missing).unwrap(), None);
    }

    #[test]
    fn add_account_block_transaction_propagates_apply_error() {
        let mut store = MomentumStore::new(
            None,
            FailingPutKv {
                inner: MemKv::new(),
            },
        );
        let mut patch = Patch::new();
        patch.put(b"key", b"value");
        let header = AccountHeader::new(PILLAR_CONTRACT, HashHeight::new(Hash::ZERO, 1));
        let err = store
            .add_account_block_transaction(header, Some(&patch))
            .unwrap_err();
        assert!(err.to_string().contains("forced apply failure"));
    }

    #[test]
    fn add_account_block_transaction_rejects_nil_patch() {
        let mut store = MomentumStore::new(None, MemKv::new());
        let header = AccountHeader::new(PILLAR_CONTRACT, HashHeight::new(Hash::ZERO, 1));
        assert!(store.add_account_block_transaction(header, None).is_err());
    }

    /// The identifier has an entry of its own, so it takes no look at the momentum
    /// (`MomentumStore.Identifier`).
    #[test]
    fn a_malformed_frontier_momentum_names_the_field_and_keeps_its_identifier() {
        let mut store = MomentumStore::new(None, MemKv::new());
        let mut h1 = [0u8; 32];
        h1[0] = 1;
        let mut h2 = [0u8; 32];
        h2[0] = 2;
        let mut h3 = [0u8; 32];
        h3[0] = 3;
        let valid = NomMomentum {
            version: 1,
            chain_identifier: 1,
            hash: Hash(h1),
            previous_hash: Hash(h2),
            height: 1,
            timestamp_unix: 1_000_000,
            content: MomentumContent::default(),
            changes_hash: Hash(h3),
            ..Default::default()
        };
        let mut pb = valid.to_proto();
        pb.previous_hash = Some(HashProto {
            hash: vec![1, 2, 3, 4, 5],
        });
        let bad_data = pb.encode_to_vec();
        store
            .set_frontier(HashHeight::new(Hash(h1), 1), &bad_data)
            .unwrap();

        let err = store.get_frontier_momentum().unwrap_err();
        assert!(
            err.to_string().contains("invalid previous hash"),
            "got: {err}"
        );
        assert_eq!(store.identifier().unwrap(), HashHeight::new(Hash(h1), 1));
    }

    #[test]
    fn a_corrupt_frontier_entry_names_its_height_and_keeps_its_identifier() {
        let mut ms = MomentumStore::new(None, MemKv::new());
        let mut h1 = [0u8; 32];
        h1[0] = 1;
        ms.set_frontier(HashHeight::new(Hash(h1), 1), &[0xff, 0xfe, 0xfd])
            .unwrap();
        let err = ms.get_frontier_momentum().unwrap_err();
        assert!(
            err.to_string()
                .contains("momentum store: frontier momentum entry at height 1"),
            "got: {err}"
        );
        assert_eq!(ms.identifier().unwrap(), HashHeight::new(Hash(h1), 1));
        ms.kv_mut().put(FRONTIER_IDENTIFIER_KEY, b"broken").unwrap();
        assert!(ms.identifier().is_err());
    }

    #[test]
    fn get_momentums_by_height_hole_below_frontier_is_error() {
        let mut ms = MomentumStore::new(None, MemKv::new());
        let mut frontier = NomMomentum {
            height: 3,
            ..Default::default()
        };
        frontier.hash = frontier.compute_hash();
        let data = frontier.serialize().unwrap();
        ms.set_frontier(frontier.identifier(), &data).unwrap();
        assert!(ms.get_momentums_by_height(1, true, 3).is_err());
    }

    fn timed_chain(count: u64, genesis_unix: u64, omit: &[u64]) -> MomentumStore<MemKv> {
        let mut ms = MomentumStore::new(None, MemKv::new());
        let omitted: HashSet<u64> = omit.iter().copied().collect();
        let mut genesis = None;
        let mut prev_hash = Hash::ZERO;
        for height in 1..=count {
            let mut m = NomMomentum {
                version: 1,
                chain_identifier: 100,
                height,
                previous_hash: prev_hash,
                timestamp_unix: genesis_unix + (height - 1) * 10,
                ..Default::default()
            };
            m.hash = m.compute_hash();
            m.ensure_cache();
            let data = m.serialize().unwrap();
            if !omitted.contains(&height) {
                ms.set_frontier(m.identifier(), &data).unwrap();
            }
            if height == 1 {
                genesis = Some(m.clone());
            }
            prev_hash = m.hash;
        }
        MomentumStore::new(
            Some(Arc::new(FixedGenesis {
                momentum: genesis.unwrap(),
            })),
            ms.into_inner(),
        )
    }

    #[test]
    fn get_momentum_before_time_boundaries_and_holes() {
        let count = 50u64;
        let genesis_unix = 1_700_000_000u64;
        let ms = timed_chain(count, genesis_unix, &[]);

        let at = |height: u64, delta_secs: i64| -> SystemTime {
            let secs = (genesis_unix + (height - 1) * 10) as i64 + delta_secs;
            UNIX_EPOCH + Duration::from_secs(secs as u64)
        };

        let cases = [
            ("exactly genesis", at(1, 0), None),
            ("one second after genesis", at(1, 1), Some(1)),
            ("exactly interior", at(20, 0), Some(19)),
            ("one second after interior", at(20, 1), Some(20)),
            ("one second before interior", at(20, -1), Some(19)),
            ("exactly frontier", at(count, 0), Some(count - 1)),
            ("after frontier", at(count, 1), Some(count)),
            ("adjacent bracket", at(2, 1), Some(2)),
        ];
        for (name, ts, want) in cases {
            let got = ms.get_momentum_before_time(ts).unwrap();
            assert_eq!(got.map(|m| m.height), want, "case: {name}");
        }

        // Hole inside bracket surfaces as error.
        let holed = timed_chain(count, genesis_unix, &[25]);
        let frontier = holed.get_momentum_by_height(count).unwrap().unwrap();
        let first = holed.get_momentum_by_height(1).unwrap().unwrap();
        assert!(holed
            .binary_search_before_time(
                &first,
                &frontier,
                ((genesis_unix + 24 * 10 + 1) as i128) * 1_000_000_000
            )
            .is_err());
    }

    #[test]
    fn get_momentum_before_time_subsecond_target_terminates() {
        let count = 50u64;
        let genesis_unix = 1_700_000_000u64;
        for (height, want) in [(1u64, 1u64), (20, 20), (count, count)] {
            let base = timed_chain(count, genesis_unix, &[]);
            let reads = Arc::new(AtomicUsize::new(0));
            let bounded = MomentumStore::new(
                base.genesis().cloned(),
                BoundedReadKv {
                    inner: base.into_inner(),
                    reads: Arc::clone(&reads),
                    limit: 1000,
                },
            );
            let target = UNIX_EPOCH
                + Duration::from_secs(genesis_unix + (height - 1) * 10)
                + Duration::from_millis(500);
            let got = bounded.get_momentum_before_time(target).unwrap().unwrap();
            assert_eq!(got.height, want);
            assert!(reads.load(Ordering::SeqCst) < 100);
        }
    }

    #[test]
    fn get_momentum_before_time_logarithmic_reads_on_large_span() {
        let count = 5_000u64;
        let genesis_unix = 1_700_000_000u64;
        let base = timed_chain(count, genesis_unix, &[]);
        let reads = Arc::new(AtomicUsize::new(0));
        let bounded = MomentumStore::new(
            base.genesis().cloned(),
            BoundedReadKv {
                inner: base.into_inner(),
                reads: Arc::clone(&reads),
                limit: 100,
            },
        );
        // Height 777 sits at genesis + 7760s; target 1s later -> height 777.
        let target = UNIX_EPOCH + Duration::from_secs(genesis_unix + 776 * 10 + 1);
        let got = bounded.get_momentum_before_time(target).unwrap().unwrap();
        assert_eq!(got.height, 777);
        assert!(
            reads.load(Ordering::SeqCst) < 40,
            "expected O(log n) reads, got {}",
            reads.load(Ordering::SeqCst)
        );
    }

    /// Counts reads of the height-1 entry and serves bytes that do not decode, so a test fails
    /// if `get_momentum_before_time` decodes the stored genesis momentum or stops reading it.
    struct UndecodableGenesisKv<S> {
        inner: S,
        genesis_reads: Arc<AtomicUsize>,
    }

    impl<S: KvRead> KvRead for UndecodableGenesisKv<S> {
        fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
            if key == zenon_store::entry_by_height_key(1).as_slice() {
                self.genesis_reads.fetch_add(1, Ordering::SeqCst);
                return Ok(Some(vec![0xff, 0xfe, 0xfd]));
            }
            self.inner.get(key)
        }

        fn iter_prefix<'a>(&'a self, prefix: &[u8]) -> Result<KvIter<'a>, KvError> {
            self.inner.iter_prefix(prefix)
        }
    }

    /// `RS-27` (Phase 8 Gate 5 / Tier 3): with 10-second momentums the Go estimate (one height
    /// per second) lands on height 1 for every target older than `frontier.height` seconds, and
    /// epoch reward computations call this per election tick, so decoding the large Alphanet
    /// genesis momentum each time dominated Stage 4. Height 1 must be answered with the
    /// configured genesis while its stored entry is still read (so a stale pinned view keeps
    /// failing closed); every answer must equal a direct lookup.
    #[test]
    fn get_momentum_before_time_reads_but_never_decodes_the_genesis_entry() {
        let count = 400u64;
        let genesis_unix = 1_700_000_000u64;
        let at = |height: u64, delta_secs: i64| -> SystemTime {
            let secs = (genesis_unix + (height - 1) * 10) as i64 + delta_secs;
            UNIX_EPOCH + Duration::from_secs(secs as u64)
        };
        // (target, expected height, whether the estimate lands on height 1)
        let cases = [
            (at(1, 0), None, false),
            (at(1, 1), Some(1), true),
            (at(2, 0), Some(1), true),
            (at(2, 1), Some(2), true),
            (at(3, 0), Some(2), true),
            (at(20, 0), Some(19), true),
            (at(20, 1), Some(20), true),
            (at(200, -1), Some(199), true),
            (at(count - 1, 5), Some(count - 1), false),
            (at(count, 0), Some(count - 1), false),
        ];
        let reference = timed_chain(count, genesis_unix, &[]);
        for (target, want, lands_on_genesis) in cases {
            let expected = want.map(|h| reference.get_momentum_by_height(h).unwrap().unwrap());
            let base = timed_chain(count, genesis_unix, &[]);
            let genesis_reads = Arc::new(AtomicUsize::new(0));
            let store = MomentumStore::new(
                base.genesis().cloned(),
                UndecodableGenesisKv {
                    inner: base.into_inner(),
                    genesis_reads: Arc::clone(&genesis_reads),
                },
            );
            let got = store.get_momentum_before_time(target).unwrap();
            assert_eq!(
                got.as_ref().map(|m| (m.height, m.hash)),
                expected.as_ref().map(|m| (m.height, m.hash)),
                "target {target:?}"
            );
            if lands_on_genesis {
                assert!(
                    genesis_reads.load(Ordering::SeqCst) > 0,
                    "target {target:?}: the stored genesis entry was not read"
                );
            }
        }
    }

    #[test]
    fn is_spork_active_height_one_always_false() {
        let mut ms = MomentumStore::new(None, MemKv::new());
        let mut m1 = NomMomentum {
            version: 1,
            height: 1,
            ..Default::default()
        };
        m1.hash = m1.compute_hash();
        ms.set_frontier(m1.identifier(), &m1.serialize().unwrap())
            .unwrap();

        let spork_id = Hash::new(b"test-spork");
        let spork = Spork {
            id: spork_id,
            name: "test-spork".into(),
            description: "desc".into(),
            activated: true,
            enforcement_height: 0,
        };
        {
            let mut storage = ms.account_storage_mut(SPORK_CONTRACT);
            spork.save(&mut storage).unwrap();
        }

        assert!(
            !ms.is_spork_active(&ImplementedSpork { spork_id }).unwrap(),
            "height 1 must always return false for IsSporkActive"
        );

        let mut m2 = NomMomentum {
            version: 1,
            height: 2,
            previous_hash: m1.hash,
            ..Default::default()
        };
        m2.hash = m2.compute_hash();
        ms.set_frontier(m2.identifier(), &m2.serialize().unwrap())
            .unwrap();
        assert!(ms.is_spork_active(&ImplementedSpork { spork_id }).unwrap());
    }

    /// It is asked for every momentum until libp2p is active, so it may neither list the sporks
    /// nor decode the momentum: both are unreadable here.
    #[test]
    fn is_spork_active_reads_the_height_and_its_own_record_only() {
        let spork = |id, activated, enforcement_height| Spork {
            id,
            name: "spork".into(),
            description: "".into(),
            activated,
            enforcement_height,
        };
        let id = |name: &[u8]| Hash::new(name);
        let mut ms = MomentumStore::new(None, MemKv::new());
        ms.set_frontier(HashHeight::new(id(b"momentum"), 5), b"not a momentum")
            .unwrap();
        {
            let mut storage = ms.account_storage_mut(SPORK_CONTRACT);
            for spork in [
                spork(id(b"past"), true, 4),
                spork(id(b"now"), true, 5),
                spork(id(b"next"), true, 6),
                spork(id(b"created"), false, 0),
            ] {
                spork.save(&mut storage).unwrap();
            }
            let broken = spork(id(b"broken"), true, 1).key();
            storage.put(&broken, b"not a spork").unwrap();
        }
        let active = |name| {
            ms.is_spork_active(&ImplementedSpork { spork_id: id(name) })
                .map_err(|_| ())
        };
        assert_eq!(active(b"past"), Ok(true));
        assert_eq!(active(b"now"), Ok(true));
        assert_eq!(active(b"next"), Ok(false));
        assert_eq!(active(b"created"), Ok(false));
        assert_eq!(active(b"unknown"), Ok(false));
        assert_eq!(active(b"broken"), Err(()));
        assert!(ms.get_all_defined_sporks().is_err());
        assert!(ms.get_frontier_momentum().is_err());
    }

    /// The recency rule is asked for every momentum. Before Dynamic Plasma it may not list the
    /// sporks, and nothing may at genesis: they are unreadable here.
    #[test]
    fn sporks_are_only_listed_once_they_matter() {
        let params = ProtocolParams::default();
        let dynamic_plasma = params.spork_ids.dynamic_plasma.spork_id;
        let store = |height, readable: bool| {
            let mut ms = MomentumStore::new(None, MemKv::new());
            let frontier = NomMomentum {
                height,
                ..Default::default()
            };
            ms.set_frontier(frontier.identifier(), &frontier.serialize().unwrap())
                .unwrap();
            let mut storage = ms.account_storage_mut(SPORK_CONTRACT);
            let mut spork = Spork {
                id: dynamic_plasma,
                name: "spork".into(),
                description: "".into(),
                activated: true,
                enforcement_height: 5,
            };
            spork.save(&mut storage).unwrap();
            spork.id = Hash::new(b"later");
            spork.enforcement_height = 7;
            spork.save(&mut storage).unwrap();
            if !readable {
                spork.id = Hash::new(b"broken");
                storage.put(&spork.key(), b"not a spork").unwrap();
            }
            drop(storage);
            ms
        };
        let requirement = |height, readable| {
            AcknowledgementRequirement::new(Some(store(height, readable)), None, &params)
                .map(|rule| rule.map(|rule| rule.enforced_sporks().to_vec()))
        };
        assert_eq!(requirement(1, false).unwrap(), None);
        assert_eq!(requirement(4, false).unwrap(), None);
        // What can't be read is reported as it is (go-zenon-v1 `NewAcknowledgementRequirement`).
        let err = requirement(5, false).unwrap_err();
        assert!(matches!(err, ChainError::Definition(_)), "got {err:?}");
        let enforced = vec![(dynamic_plasma, 5)];
        assert_eq!(requirement(6, true).unwrap(), Some(enforced));

        let enforced = |height, readable| store(height, readable).get_enforced_sporks();
        assert!(enforced(1, false).unwrap().is_empty());
        assert!(enforced(4, true).unwrap().is_empty());
        assert!(enforced(4, false).is_err());
        assert_eq!(enforced(6, true).unwrap().len(), 1);
        assert_eq!(enforced(7, true).unwrap().len(), 2);
    }

    #[test]
    fn get_momentums_by_height_wraparound_returns_empty() {
        let base_ts = 1_700_000_000u64;
        let ms = timed_chain(5, base_ts, &[]);

        // Matches Go uint64 wraparound (`chain/momentum/momentum.go:54-56`):
        // (2, true, u64::MAX - 1) -> from = 2, to = 0 -> empty.
        assert!(ms
            .get_momentums_by_height(2, true, u64::MAX - 1)
            .unwrap()
            .is_empty());
        // (u64::MAX, false, u64::MAX) -> to = 0, from = 1 -> empty.
        assert!(ms
            .get_momentums_by_height(u64::MAX, false, u64::MAX)
            .unwrap()
            .is_empty());
        // Normal queries remain unaffected.
        assert_eq!(ms.get_momentums_by_height(2, true, 3).unwrap().len(), 3);
        assert_eq!(ms.get_momentums_by_height(4, false, 2).unwrap().len(), 2);
    }

    #[test]
    fn flat_overlay_add_account_block_transaction_and_delegations_roundtrip() {
        let user = Address::parse("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz").unwrap();
        let mut ms =
            MomentumStore::new_overlay(None, StateView::Empty, Arc::new(ProtocolParams::default()));

        // Empty patch is a strict no-op (batched blocks).
        let dummy = AccountHeader::new(user, HashHeight::new(Hash::ZERO, 1));
        ms.add_account_block_transaction(dummy, Some(&Patch::new()))
            .unwrap();
        assert!(ms.into_sorted_patch().is_empty());

        // Seed momentum 1 so confirmation height = identifier.height + 1 == 2.
        let mut m1 = NomMomentum {
            version: 1,
            height: 1,
            ..Default::default()
        };
        m1.hash = m1.compute_hash();
        ms.set_frontier(m1.identifier(), &m1.serialize().unwrap())
            .unwrap();

        // Build send block patch (user -> PILLAR_CONTRACT) with ZNN balance = 5000.
        let mut send_block = AccountBlock {
            version: 1,
            chain_identifier: 100,
            block_type: BLOCK_TYPE_USER_SEND,
            address: user,
            to_address: PILLAR_CONTRACT,
            height: 1,
            ..Default::default()
        };
        send_block.hash = send_block.compute_hash();
        let mut send_ov = FlatOverlay::for_nom(StateView::Empty);
        {
            let mut acc = AccountStore::new(user, &mut send_ov);
            acc.set_balance(ZNN_TOKEN_STANDARD, U256::from_u64(5_000))
                .unwrap();
            acc.set_frontier(send_block.identifier(), &send_block.serialize().unwrap())
                .unwrap();
        }
        let send_patch = send_ov.into_sorted_patch();
        ms.add_account_block_transaction(send_block.header(), Some(&send_patch))
            .unwrap();

        assert_eq!(ms.get_znn_balance(user).unwrap(), U256::from_u64(5_000));
        assert_eq!(
            ms.get_block_confirmation_height(send_block.hash).unwrap(),
            2
        );
        assert_eq!(
            ms.account_mailbox(PILLAR_CONTRACT)
                .get_unreceived_account_block_hashes(10)
                .unwrap(),
            vec![send_block.hash]
        );
        assert_eq!(
            ms.account_mailbox(PILLAR_CONTRACT)
                .sequencer_size()
                .unwrap(),
            1
        );

        // Apply receive block from PILLAR_CONTRACT receiving send_block.
        let mut recv_block = AccountBlock {
            version: 1,
            chain_identifier: 100,
            block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
            address: PILLAR_CONTRACT,
            from_block_hash: send_block.hash,
            height: 1,
            ..Default::default()
        };
        recv_block.hash = recv_block.compute_hash();
        let mut recv_ov = FlatOverlay::for_nom(StateView::Empty);
        {
            let mut acc = AccountStore::new(PILLAR_CONTRACT, &mut recv_ov);
            acc.set_frontier(recv_block.identifier(), &recv_block.serialize().unwrap())
                .unwrap();
        }
        let recv_patch = recv_ov.into_sorted_patch();
        ms.add_account_block_transaction(recv_block.header(), Some(&recv_patch))
            .unwrap();

        assert!(ms
            .account_mailbox(PILLAR_CONTRACT)
            .get_unreceived_account_block_hashes(10)
            .unwrap()
            .is_empty());
        assert_eq!(
            ms.get_block_which_receives(send_block.hash)
                .unwrap()
                .map(|b| b.hash),
            Some(recv_block.hash)
        );

        // Verify compute_pillar_delegations accumulates in I512 (Site #71).
        {
            let mut pillar_storage = ms.account_storage_mut(PILLAR_CONTRACT);
            let pillar = PillarInfo {
                name: "Alpha".into(),
                block_producing_address: user,
                stake_address: user,
                reward_withdraw_address: user,
                amount: I512::from_u64(15_000),
                registration_time: 100,
                revoke_time: 0,
                give_block_reward_percentage: 0,
                give_delegate_reward_percentage: 100,
                pillar_type: 1,
            };
            pillar.save(&mut pillar_storage).unwrap();
            let delegation = DelegationInfo {
                name: "Alpha".into(),
                backer: user,
            };
            delegation.save(&mut pillar_storage).unwrap();
        }
        let details = ms.compute_pillar_delegations().unwrap();
        assert_eq!(details.len(), 1);
        assert_eq!(details[0].delegation.name, "Alpha");
        assert_eq!(details[0].delegation.weight, I512::from_u64(5_000));
        assert_eq!(details[0].backers.get(&user), Some(&I512::from_u64(5_000)));

        // Streaming ChangesHash MUST match materialized Patch::hash() byte-for-byte.
        let streamed = ms.changes_hash();
        let patch = ms.into_sorted_patch();
        assert_eq!(streamed, patch.hash());
    }
}
