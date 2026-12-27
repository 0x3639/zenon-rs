//! Per-account ledger store (`chain/account/store.go`).

use zenon_common::storage::{KvRead, KvWrite, PrefixedKv};
use zenon_common::types::{Address, HashHeight};
use zenon_store::Patch;

use crate::error::ChainError;
use crate::store::{apply_patch, read_frontier_identifier, write_frontier_entry};

use super::keys::STORAGE_KEY_PREFIX;

/// Concrete per-account store wrapping any [`KvRead`]/[`KvWrite`] database
/// (`account.accountStore`).
#[derive(Clone, Debug)]
pub struct AccountStore<S> {
    pub(crate) address: Address,
    pub(crate) kv: S,
}

impl<S> AccountStore<S> {
    /// Creates a new [`AccountStore`] for `address` backed by `kv`.
    #[inline]
    pub fn new(address: Address, kv: S) -> Self {
        Self { address, kv }
    }

    /// Returns the account address owning this store.
    #[inline]
    pub fn address(&self) -> Address {
        self.address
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

    /// Consumes this handle and returns the backing KV store.
    #[inline]
    pub fn into_inner(self) -> S {
        self.kv
    }

    /// Returns a read-only prefix view scoped to this account's embedded-contract storage
    /// (`STORAGE_KEY_PREFIX = [0x04]`).
    #[inline]
    pub fn storage(&self) -> PrefixedKv<&S> {
        PrefixedKv::new(&self.kv, STORAGE_KEY_PREFIX.to_vec())
    }

    /// Returns a read-write prefix view scoped to this account's embedded-contract storage
    /// (`STORAGE_KEY_PREFIX = [0x04]`).
    #[inline]
    pub fn storage_mut(&mut self) -> PrefixedKv<&mut S> {
        PrefixedKv::new(&mut self.kv, STORAGE_KEY_PREFIX.to_vec())
    }
}

impl<S: KvRead> AccountStore<S> {
    /// Returns the frontier account-block [`HashHeight`], or [`HashHeight::ZERO`] if empty,
    /// without reading that block (`AccountStore.Identifier`).
    pub fn identifier(&self) -> Result<HashHeight, ChainError> {
        read_frontier_identifier(&self.kv)
    }
}

impl<S: KvWrite> AccountStore<S> {
    /// Applies every mutation in `patch` onto this account store.
    pub fn apply(&mut self, patch: &Patch) -> Result<(), ChainError> {
        apply_patch(&mut self.kv, patch)
    }

    /// Writes `[0x00]` frontier identifier, `[0x01]||hash` height index, and `[0x02]||height`
    /// block bytes.
    pub fn set_frontier(&mut self, id: HashHeight, entry_bytes: &[u8]) -> Result<(), ChainError> {
        write_frontier_entry(&mut self.kv, id, entry_bytes)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use zenon_common::bytes::join_bytes;
    use zenon_common::math::{WireInt, U256};
    use zenon_common::storage::{KvEntries, KvError, KvIter, MemKv};
    use zenon_common::types::{AccountHeader, Hash, QSR_TOKEN_STANDARD, ZNN_TOKEN_STANDARD};
    use zenon_nom::{AccountBlock, BLOCK_TYPE_USER_SEND};
    use zenon_store::{entry_by_height_key, FRONTIER_IDENTIFIER_KEY};

    use crate::account::keys::{BALANCE_KEY_PREFIX, CHAIN_PLASMA_KEY, SEQUENCER_LAST_RECEIVED_KEY};
    use crate::account::mailbox::{Mailbox, SEQUENCER_NUM_INSERTED_KEY};

    use super::*;

    struct ClosedKv;

    impl KvRead for ClosedKv {
        fn get(&self, _key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
            Err(KvError::Closed)
        }

        fn iter_prefix<'a>(&'a self, _prefix: &[u8]) -> Result<KvIter<'a>, KvError> {
            Err(KvError::Closed)
        }
    }

    fn control_address() -> Address {
        Address::parse("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz").unwrap()
    }

    fn two_block_store() -> (AccountStore<MemKv>, Vec<AccountBlock>) {
        let address = control_address();
        let mut store = AccountStore::new(address, MemKv::new());
        let mut blocks = Vec::with_capacity(2);
        for height in 1u64..=2 {
            let mut block = AccountBlock {
                version: 1,
                chain_identifier: 100,
                block_type: BLOCK_TYPE_USER_SEND,
                address,
                height,
                amount: WireInt::ZERO,
                ..Default::default()
            };
            block.hash = block.compute_hash();
            let data = block.serialize().unwrap();
            store.set_frontier(block.identifier(), &data).unwrap();
            blocks.push(block);
        }
        (store, blocks)
    }

    #[test]
    fn more_by_height_above_frontier_is_empty() {
        let (store, _) = two_block_store();
        for (height, count) in [
            (u64::MAX, 3),
            (u64::MAX - 1, 5),
            (u64::MAX, 0),
            (3, 1),
            (3, 1024),
        ] {
            let got = store.more_by_height(height, count).unwrap();
            assert!(
                got.is_empty(),
                "more_by_height({height}, {count}) returned {} entries",
                got.len()
            );
        }
    }

    #[test]
    fn more_by_height_range_is_cut_at_frontier() {
        let (store, blocks) = two_block_store();
        let cases: &[(u64, u64, &[u64])] = &[
            (1, 1, &[1]),
            (1, 2, &[1, 2]),
            (1, 10, &[1, 2]),
            (2, 1, &[2]),
            (2, u64::MAX, &[2]),
            (1, 0, &[]),
        ];
        for &(height, count, want) in cases {
            let got = store.more_by_height(height, count).unwrap();
            let got_heights: Vec<u64> = got.iter().map(|b| b.height).collect();
            assert_eq!(got_heights, want, "more_by_height({height}, {count})");
            for b in &got {
                assert_eq!(b.hash, blocks[(b.height - 1) as usize].hash);
            }
        }

        let empty = AccountStore::new(
            Address::parse("z1qqfmjdays57w488sta69ykc2ey7r6d0q9wdvtj").unwrap(),
            MemKv::new(),
        );
        assert!(empty.more_by_height(1, 5).unwrap().is_empty());
    }

    /// Below the height of the contract-receive rules a send in a contract receive is stored at
    /// whatever height it names, below or above the newest block of the contract.
    #[test]
    fn more_by_height_passes_over_gaps_and_goes_on_above_the_frontier() {
        let mut store = AccountStore::new(control_address(), MemKv::new());
        let mut stored = Vec::new();
        let mut store_at = |height: u64, newest: bool| {
            let mut block = AccountBlock {
                block_type: BLOCK_TYPE_USER_SEND,
                address: control_address(),
                height,
                amount: WireInt::ZERO,
                ..Default::default()
            };
            block.hash = block.compute_hash();
            let data = block.serialize().unwrap();
            if newest {
                store.set_frontier(block.identifier(), &data).unwrap();
            } else {
                store
                    .kv_mut()
                    .put(&entry_by_height_key(height), &data)
                    .unwrap();
            }
            stored.push(height);
        };
        for height in [0x2_0000_0000, 0x1_01ff, 0x1_0200, 0x1_0300, u64::MAX, 2, 5] {
            store_at(height, false);
        }
        store_at(0x1_0203, true);
        stored.sort_unstable();

        let heights = |from, count| -> Vec<u64> {
            let blocks = store.more_by_height(from, count).unwrap();
            blocks.iter().map(|block| block.height).collect()
        };
        assert_eq!(heights(0, u64::MAX), stored);
        assert_eq!(heights(1, 0), Vec::<u64>::new());
        for from in [
            0,
            1,
            2,
            3,
            5,
            6,
            0x1_0200,
            0x1_0203,
            0x1_0204,
            0x1_0301,
            u64::MAX,
        ] {
            let later = stored.iter().copied().filter(|height| *height >= from);
            for count in 1..=stored.len() + 1 {
                let expected: Vec<u64> = later.clone().take(count).collect();
                assert_eq!(heights(from, count as u64), expected, "{count} from {from}");
            }
        }
    }

    /// Counts the range reads and what they return; any other read ends the test.
    struct RangesOnly {
        kv: MemKv,
        reads: Cell<(usize, usize)>,
    }

    impl KvRead for RangesOnly {
        fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
            panic!("reads {key:02x?} alone")
        }

        fn iter_prefix<'a>(&'a self, prefix: &[u8]) -> Result<KvIter<'a>, KvError> {
            panic!("reads all of {prefix:02x?}")
        }

        fn read_range(&self, start: &[u8], end: &[u8], limit: usize) -> Result<KvEntries, KvError> {
            let entries = self.kv.read_range(start, end, limit)?;
            let (ranges, found) = self.reads.get();
            self.reads.set((ranges + 1, found + entries.len()));
            Ok(entries)
        }
    }

    /// go-zenon-v1 makes one iterator and takes `count` blocks from it. Entries with keys of
    /// another length are not blocks, and it passes over them.
    #[test]
    fn more_by_height_is_one_read_that_ends_with_the_last_block_asked_for() {
        let store_with = |heights: &[u64]| {
            let mut kv = MemKv::new();
            for &height in heights {
                let mut block = AccountBlock {
                    block_type: BLOCK_TYPE_USER_SEND,
                    address: control_address(),
                    height,
                    ..Default::default()
                };
                block.hash = block.compute_hash();
                let data = block.serialize().unwrap();
                kv.put(&entry_by_height_key(height), &data).unwrap();
            }
            kv.put(&[0x01; 9], b"before").unwrap();
            kv.put(&[0x03; 9], b"behind").unwrap();
            let reads = Cell::default();
            AccountStore::new(control_address(), RangesOnly { kv, reads })
        };
        let read = |store: &AccountStore<RangesOnly>, height, count| {
            let blocks = store.more_by_height(height, count).unwrap();
            let heights: Vec<u64> = blocks.iter().map(|block| block.height).collect();
            (heights, store.kv().reads.take())
        };

        let ordinary: Vec<u64> = (1..=2000).collect();
        let store = store_with(&ordinary);
        assert_eq!(read(&store, 1991, 10), ((1991..=2000).collect(), (1, 10)));
        assert_eq!(read(&store, 1, 1), (vec![1], (1, 1)));
        assert_eq!(read(&store, 0, 1), (vec![1], (1, 1)));
        assert_eq!(read(&store, 1998, 1024), ((1998..=2000).collect(), (1, 3)));
        assert_eq!(read(&store, 2001, 1024), (vec![], (1, 0)));
        assert_eq!(read(&store, 1, 0), (vec![], (0, 0)));

        let far = 1 << 60;
        let mut store = store_with(&[1, 2, far, far + 1, u64::MAX]);
        assert_eq!(read(&store, 1, 3), (vec![1, 2, far], (1, 3)));
        assert_eq!(read(&store, 3, 2), (vec![far, far + 1], (1, 2)));
        assert_eq!(read(&store, far + 1, 9), (vec![far + 1, u64::MAX], (1, 2)));
        assert_eq!(read(&store, u64::MAX, u64::MAX), (vec![u64::MAX], (1, 1)));

        // Another read for as many as are missing, and only then.
        for other in [&[0x02][..], &[0x02, 0], &[&[0x02][..], &[0; 9]].concat()] {
            store.kv_mut().kv.put(other, b"no block").unwrap();
        }
        let behind_two = [&entry_by_height_key(2)[..], &[7]].concat();
        store.kv_mut().kv.put(&behind_two, b"no block").unwrap();
        assert_eq!(read(&store, 1, 2), (vec![1, 2], (1, 2)));
        assert_eq!(read(&store, 1, 3), (vec![1, 2, far], (2, 4)));
        let all = vec![1, 2, far, far + 1, u64::MAX];
        assert_eq!(read(&store, 0, u64::MAX), (all, (1, 6)));
    }

    #[test]
    fn sequencer_front_index_cases() {
        let address = control_address();
        let mut as_store = AccountStore::new(address, MemKv::new());

        // NotFound -> 0
        assert_eq!(as_store.sequencer_front_index().unwrap(), 0);

        // Short value -> error containing "too short"
        as_store
            .kv_mut()
            .put(SEQUENCER_LAST_RECEIVED_KEY, &[1, 2, 3])
            .unwrap();
        let err = as_store.sequencer_front_index().unwrap_err();
        assert!(err.to_string().contains("too short"), "got: {err}");

        // Valid value -> 42
        as_store
            .kv_mut()
            .put(SEQUENCER_LAST_RECEIVED_KEY, &[0, 0, 0, 0, 0, 0, 0, 42])
            .unwrap();
        assert_eq!(as_store.sequencer_front_index().unwrap(), 42);
    }

    #[test]
    fn sequencer_front_index_read_error() {
        let as_store = AccountStore::new(control_address(), ClosedKv);
        let err = as_store.sequencer_front_index().unwrap_err();
        assert!(
            err.to_string()
                .contains("failed to read sequencer front index"),
            "got: {err}"
        );
    }

    #[test]
    fn sequencer_front_propagates_read_error() {
        let as_store = AccountStore::new(control_address(), ClosedKv);
        let mb = Mailbox::new(control_address(), MemKv::new());
        let err = as_store.sequencer_front(&mb).unwrap_err();
        assert!(
            err.to_string()
                .contains("failed to read sequencer front index"),
            "got: {err}"
        );
    }

    #[test]
    fn sequencer_front_propagates_mailbox_corruption() {
        let mut mb = Mailbox::new(control_address(), MemKv::new());

        let mut h = [0u8; 32];
        h[0] = 2;
        mb.sequencer_push_back(AccountHeader::new(
            control_address(),
            HashHeight::new(Hash(h), 1),
        ))
        .unwrap();
        mb.kv_mut()
            .put(SEQUENCER_NUM_INSERTED_KEY, &[1, 2, 3])
            .unwrap();

        let as_store = AccountStore::new(control_address(), MemKv::new());
        let err = as_store.sequencer_front(&mb).unwrap_err();
        assert!(err.to_string().contains("too short"), "got: {err}");
    }

    /// The identifier has an entry of its own, so it takes no look at the block
    /// (`AccountStore.Identifier`).
    #[test]
    fn a_corrupt_frontier_entry_names_its_account_and_keeps_its_identifier() {
        let mut as_store = AccountStore::new(control_address(), MemKv::new());
        let mut h = [0u8; 32];
        h[0] = 1;
        let version = HashHeight::new(Hash(h), 1);
        as_store.set_frontier(version, &[0xff, 0xfe, 0xfd]).unwrap();

        let err = as_store.frontier().unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains(&format!("account store {}", control_address()))
                && msg.contains("frontier entry at height 1"),
            "unexpected error message: {msg}"
        );
        assert_eq!(as_store.identifier().unwrap(), version);
        as_store
            .kv_mut()
            .put(FRONTIER_IDENTIFIER_KEY, b"broken")
            .unwrap();
        assert!(as_store.identifier().is_err());
    }

    #[test]
    fn balance_plasma_received_and_sequencer_roundtrip() {
        let mut store = AccountStore::new(control_address(), MemKv::new());

        assert_eq!(store.get_balance(ZNN_TOKEN_STANDARD).unwrap(), U256::ZERO);
        store
            .set_balance(ZNN_TOKEN_STANDARD, U256::from_u64(12345))
            .unwrap();
        store
            .set_balance(QSR_TOKEN_STANDARD, U256::from_u64(67890))
            .unwrap();
        assert_eq!(
            store.get_balance(ZNN_TOKEN_STANDARD).unwrap(),
            U256::from_u64(12345)
        );
        // Verify exact 32-byte BE encoding on disk.
        let raw_znn = store
            .kv()
            .get(&join_bytes(&[
                BALANCE_KEY_PREFIX,
                ZNN_TOKEN_STANDARD.bytes(),
            ]))
            .unwrap()
            .unwrap();
        assert_eq!(raw_znn.len(), 32);

        let map = store.get_balance_map().unwrap();
        assert_eq!(map.get(&ZNN_TOKEN_STANDARD), Some(&U256::from_u64(12345)));
        assert_eq!(map.get(&QSR_TOKEN_STANDARD), Some(&U256::from_u64(67890)));

        // Chain plasma 32-byte BE encoding.
        assert_eq!(store.get_chain_plasma().unwrap(), U256::ZERO);
        store.add_chain_plasma(21_000).unwrap();
        store.add_chain_plasma(42_000).unwrap();
        assert_eq!(store.get_chain_plasma().unwrap(), U256::from_u64(63_000));
        let raw_plasma = store.kv().get(CHAIN_PLASMA_KEY).unwrap().unwrap();
        assert_eq!(raw_plasma.len(), 32);

        // Received markers.
        let send_hash = Hash::new(b"send-1");
        assert!(!store.is_received(send_hash).unwrap());
        store.mark_as_received(send_hash).unwrap();
        assert!(store.is_received(send_hash).unwrap());

        // Sequencer front / pop.
        let mut mb = Mailbox::new(control_address(), MemKv::new());
        assert_eq!(store.sequencer_front(&mb).unwrap(), None);
        let h1 = AccountHeader::new(control_address(), HashHeight::new(Hash::new(b"h1"), 1));
        let h2 = AccountHeader::new(control_address(), HashHeight::new(Hash::new(b"h2"), 2));
        mb.sequencer_push_back(h1).unwrap();
        mb.sequencer_push_back(h2).unwrap();
        assert_eq!(store.sequencer_front(&mb).unwrap(), Some(h1));
        store.sequencer_pop_front().unwrap();
        assert_eq!(store.sequencer_front(&mb).unwrap(), Some(h2));
        store.sequencer_pop_front().unwrap();
        assert_eq!(store.sequencer_front(&mb).unwrap(), None);
    }

    #[test]
    fn add_chain_plasma_signed_i64_and_magnitude_parity() {
        // Site #63 (`NUMERIC_BOUNDS.md`): Go `plasma.Add(plasma, big.NewInt(int64(add)))`
        // followed by `common.BigIntToBytes` (unsigned magnitude padded to 32B BE).
        let mut store = AccountStore::new(control_address(), MemKv::new());

        // 0 + int64(u64::MAX) = -1 -> BigIntToBytes(-1) == 1 (32B BE)
        store.add_chain_plasma(u64::MAX).unwrap();
        assert_eq!(store.get_chain_plasma().unwrap(), U256::ONE);

        // 100 + int64(u64::MAX - 9) = 100 + (-10) = 90
        store.add_chain_plasma(99).unwrap();
        assert_eq!(store.get_chain_plasma().unwrap(), U256::from_u64(100));
        store.add_chain_plasma(u64::MAX - 9).unwrap();
        assert_eq!(store.get_chain_plasma().unwrap(), U256::from_u64(90));
    }

    #[test]
    fn closed_db_balance_map_and_mailbox_preserve_is_closed() {
        let store = AccountStore::new(control_address(), ClosedKv);
        let err = store.get_balance_map().unwrap_err();
        assert!(err.is_closed(), "expected is_closed(), got {err}");

        let mb = Mailbox::new(control_address(), ClosedKv);
        let err2 = mb
            .for_each_unreceived_account_block_hash(|_| Ok(true))
            .unwrap_err();
        assert!(err2.is_closed(), "expected is_closed(), got {err2}");
    }

    /// Below the height of the contract-receive rules, a send in a contract receive can claim to be a
    /// receive of another contract. go-zenon-v1 then looks at the place of this account in the queue
    /// of the other one.
    #[test]
    fn sequencer_front_of_another_contract_is_at_the_place_of_this_account() {
        let mut store = AccountStore::new(control_address(), MemKv::new());
        let mut other = Mailbox::new(Address::default(), MemKv::new());
        let [first, second] = [b"h1", b"h2"].map(|hash| {
            let sent = HashHeight::new(Hash::new(hash), 1);
            AccountHeader::new(control_address(), sent)
        });
        other.sequencer_push_back(first).unwrap();
        other.sequencer_push_back(second).unwrap();
        assert_eq!(store.sequencer_front(&other).unwrap(), Some(first));
        store.sequencer_pop_front().unwrap();
        assert_eq!(store.sequencer_front(&other).unwrap(), Some(second));
        store.sequencer_pop_front().unwrap();
        assert_eq!(store.sequencer_front(&other).unwrap(), None);
    }

    #[test]
    fn sequencer_front_handles_last_gt_total_and_u64_max() {
        let mut store = AccountStore::new(control_address(), MemKv::new());
        let mb = Mailbox::new(control_address(), MemKv::new());

        // last (5) > total (0) -> Ok(None) without panicking or looking up height 6.
        store
            .kv_mut()
            .put(
                SEQUENCER_LAST_RECEIVED_KEY,
                &zenon_common::bytes::uint64_to_bytes(5),
            )
            .unwrap();
        assert_eq!(store.sequencer_front(&mb).unwrap(), None);

        // last == u64::MAX -> Ok(None) without overflow.
        store
            .kv_mut()
            .put(
                SEQUENCER_LAST_RECEIVED_KEY,
                &zenon_common::bytes::uint64_to_bytes(u64::MAX),
            )
            .unwrap();
        assert_eq!(store.sequencer_front(&mb).unwrap(), None);
    }
}
