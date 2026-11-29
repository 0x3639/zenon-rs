//! `AccountStore` implementation (`chain/account/store.go`).

use std::collections::HashMap;
use std::sync::Arc;

use num_bigint::BigInt;
use zenon_common::db::{disable_not_found, Db, Patch};
use zenon_common::errors::deal_with_err;
use zenon_common::types::{AccountHeader, Address, Hash, HashHeight, ZenonTokenStandard};
use zenon_nom::AccountBlock;

use crate::error::ChainError;
use crate::store::{Account, AccountMailbox};

use super::keys::STORAGE_KEY_PREFIX;

/// Concrete [`Account`] store wrapping one version of an account chain's database
/// (`account.accountStore`).
#[derive(Clone)]
pub struct AccountStore {
    pub(crate) address: Address,
    pub(crate) db: Arc<dyn Db>,
}

impl AccountStore {
    /// Creates a new [`AccountStore`] for `address` backed by `db`.
    pub fn new(address: Address, db: Arc<dyn Db>) -> Self {
        Self { address, db }
    }
}

/// Convenience constructor returning an `Arc<dyn Account>` (`account.NewAccountStore`).
pub fn new_account_store(address: Address, db: Arc<dyn Db>) -> Arc<dyn Account> {
    Arc::new(AccountStore::new(address, db))
}

impl Account for AccountStore {
    fn identifier(&self) -> HashHeight {
        let frontier = deal_with_err(self.frontier_impl());
        match frontier {
            Some(block) => block.identifier(),
            None => HashHeight::ZERO,
        }
    }

    fn address(&self) -> Address {
        self.address
    }

    fn storage(&self) -> Arc<dyn Db> {
        disable_not_found(self.db.subset(STORAGE_KEY_PREFIX))
    }

    fn frontier(&self) -> Result<Option<AccountBlock>, ChainError> {
        self.frontier_impl()
    }

    fn by_hash(&self, hash: Hash) -> Result<Option<AccountBlock>, ChainError> {
        self.by_hash_impl(hash)
    }

    fn by_height(&self, height: u64) -> Result<Option<AccountBlock>, ChainError> {
        self.by_height_impl(height)
    }

    fn more_by_height(&self, height: u64, count: u64) -> Result<Vec<AccountBlock>, ChainError> {
        self.more_by_height_impl(height, count)
    }

    fn get_balance(&self, zts: ZenonTokenStandard) -> Result<BigInt, ChainError> {
        self.get_balance_impl(zts)
    }

    fn set_balance(&self, zts: ZenonTokenStandard, balance: &BigInt) -> Result<(), ChainError> {
        self.set_balance_impl(zts, balance)
    }

    fn get_balance_map(&self) -> Result<HashMap<ZenonTokenStandard, BigInt>, ChainError> {
        self.get_balance_map_impl()
    }

    fn get_chain_plasma(&self) -> Result<BigInt, ChainError> {
        self.get_chain_plasma_impl()
    }

    fn add_chain_plasma(&self, add: u64) -> Result<(), ChainError> {
        self.add_chain_plasma_impl(add)
    }

    fn mark_as_received(&self, hash: Hash) -> Result<(), ChainError> {
        self.mark_as_received_impl(hash)
    }

    fn is_received(&self, hash: Hash) -> bool {
        self.is_received_impl(hash)
    }

    fn sequencer_front(
        &self,
        mailbox: &dyn AccountMailbox,
    ) -> Result<Option<AccountHeader>, ChainError> {
        self.sequencer_front_impl(mailbox)
    }

    fn sequencer_pop_front(&self) {
        self.sequencer_pop_front_impl();
    }

    fn apply(&self, patch: &Patch) -> Result<(), ChainError> {
        self.db.apply(patch)?;
        Ok(())
    }

    fn snapshot(&self) -> Arc<dyn Account> {
        new_account_store(self.address, self.db.snapshot())
    }

    fn changes(&self) -> Result<Patch, ChainError> {
        Ok(self.db.changes()?)
    }
}

#[cfg(test)]
mod tests {
    use std::panic::{catch_unwind, AssertUnwindSafe};

    use zenon_common::db::{new_leveldb, new_mem_db, set_frontier};
    use zenon_common::errors::format_panic_payload;
    use zenon_common::types::{QSR_TOKEN_STANDARD, ZNN_TOKEN_STANDARD};
    use zenon_nom::BLOCK_TYPE_USER_SEND;

    use crate::account::keys::SEQUENCER_LAST_RECEIVED_KEY;
    use crate::account::mailbox::{new_account_mailbox, SEQUENCER_NUM_INSERTED_KEY};

    use super::*;

    fn control_address() -> Address {
        Address::parse("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz").unwrap()
    }

    fn two_block_store() -> (AccountStore, Vec<AccountBlock>) {
        let address = control_address();
        let memdb = new_mem_db();
        let mut blocks = Vec::with_capacity(2);
        for height in 1u64..=2 {
            let mut block = AccountBlock {
                version: 1,
                chain_identifier: 100,
                block_type: BLOCK_TYPE_USER_SEND,
                address,
                height,
                amount: BigInt::ZERO,
                ..Default::default()
            };
            block.hash = block.compute_hash();
            let data = block.serialize().unwrap();
            set_frontier(&*memdb, block.identifier(), &data).unwrap();
            blocks.push(block);
        }
        (AccountStore::new(address, memdb), blocks)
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
            new_mem_db(),
        );
        assert!(empty.more_by_height(1, 5).unwrap().is_empty());
    }

    #[test]
    fn more_by_height_missing_block_below_frontier_is_error() {
        let address = control_address();
        let memdb = new_mem_db();
        let mut block = AccountBlock {
            version: 1,
            chain_identifier: 100,
            block_type: BLOCK_TYPE_USER_SEND,
            address,
            height: 2,
            amount: BigInt::ZERO,
            ..Default::default()
        };
        block.hash = block.compute_hash();
        let data = block.serialize().unwrap();
        set_frontier(&*memdb, block.identifier(), &data).unwrap();
        let store = AccountStore::new(address, memdb);

        assert!(store.more_by_height(1, 2).is_err());
        assert!(store.more_by_height(0, 3).unwrap().is_empty());
    }

    #[test]
    fn sequencer_front_index_cases() {
        let address = control_address();
        let memdb = new_mem_db();
        let as_store = AccountStore::new(address, Arc::clone(&memdb));

        // NotFound -> 0
        assert_eq!(as_store.sequencer_front_index().unwrap(), 0);

        // Short value -> error containing "too short"
        memdb.put(SEQUENCER_LAST_RECEIVED_KEY, &[1, 2, 3]).unwrap();
        let err = as_store.sequencer_front_index().unwrap_err();
        assert!(err.to_string().contains("too short"), "got: {err}");

        // Valid value -> 42
        memdb
            .put(SEQUENCER_LAST_RECEIVED_KEY, &[0, 0, 0, 0, 0, 0, 0, 42])
            .unwrap();
        assert_eq!(as_store.sequencer_front_index().unwrap(), 42);
    }

    fn closed_leveldb() -> Arc<dyn Db> {
        let dir = tempfile::tempdir().unwrap();
        let (wrapper, raw) = new_leveldb(dir.path()).unwrap();
        raw.close().unwrap();
        wrapper
    }

    #[test]
    fn sequencer_front_index_read_error() {
        let as_store = AccountStore::new(control_address(), closed_leveldb());
        let err = as_store.sequencer_front_index().unwrap_err();
        assert!(
            err.to_string()
                .contains("failed to read sequencer front index"),
            "got: {err}"
        );
    }

    #[test]
    fn sequencer_front_propagates_read_error() {
        let as_store = AccountStore::new(control_address(), closed_leveldb());
        let mb = new_account_mailbox(control_address(), new_mem_db());
        let err = as_store.sequencer_front(&*mb).unwrap_err();
        assert!(
            err.to_string()
                .contains("failed to read sequencer front index"),
            "got: {err}"
        );
    }

    #[test]
    fn sequencer_front_propagates_mailbox_corruption() {
        let memdb = new_mem_db();
        let mb = new_account_mailbox(control_address(), Arc::clone(&memdb));

        let mut h = [0u8; 32];
        h[0] = 2;
        mb.sequencer_push_back(AccountHeader::new(
            control_address(),
            HashHeight::new(Hash(h), 1),
        ));
        memdb.put(SEQUENCER_NUM_INSERTED_KEY, &[1, 2, 3]).unwrap();

        let as_store = AccountStore::new(control_address(), new_mem_db());
        let err = as_store.sequencer_front(&*mb).unwrap_err();
        assert!(err.to_string().contains("too short"), "got: {err}");
    }

    #[test]
    fn identifier_corrupt_frontier_entry_panics_with_context() {
        let memdb = new_mem_db();
        let mut h = [0u8; 32];
        h[0] = 1;
        let version = HashHeight::new(Hash(h), 1);
        set_frontier(&*memdb, version, &[0xff, 0xfe, 0xfd]).unwrap();
        let as_store = AccountStore::new(control_address(), memdb);

        let res = catch_unwind(AssertUnwindSafe(|| as_store.identifier()));
        let payload = res.expect_err("expected panic on corrupt frontier entry");
        let msg = format_panic_payload(&*payload);
        assert!(
            msg.contains(&format!("account store {}", control_address()))
                && msg.contains("frontier entry at height 1"),
            "unexpected panic message: {msg}"
        );
    }

    #[test]
    fn balance_plasma_received_and_sequencer_roundtrip() {
        let memdb = new_mem_db();
        let store = AccountStore::new(control_address(), Arc::clone(&memdb));

        assert_eq!(store.get_balance(ZNN_TOKEN_STANDARD).unwrap(), BigInt::ZERO);
        store
            .set_balance(ZNN_TOKEN_STANDARD, &BigInt::from(12345u64))
            .unwrap();
        store
            .set_balance(QSR_TOKEN_STANDARD, &BigInt::from(67890u64))
            .unwrap();
        assert_eq!(
            store.get_balance(ZNN_TOKEN_STANDARD).unwrap(),
            BigInt::from(12345u64)
        );
        // Verify exact 32-byte BE encoding on disk.
        let raw_znn = memdb
            .get(&zenon_common::bytes::join_bytes(&[
                crate::account::keys::BALANCE_KEY_PREFIX,
                ZNN_TOKEN_STANDARD.bytes(),
            ]))
            .unwrap();
        assert_eq!(raw_znn.len(), 32);

        let map = store.get_balance_map().unwrap();
        assert_eq!(map.get(&ZNN_TOKEN_STANDARD), Some(&BigInt::from(12345u64)));
        assert_eq!(map.get(&QSR_TOKEN_STANDARD), Some(&BigInt::from(67890u64)));

        // Chain plasma 32-byte BE encoding.
        assert_eq!(store.get_chain_plasma().unwrap(), BigInt::ZERO);
        store.add_chain_plasma(21_000).unwrap();
        store.add_chain_plasma(42_000).unwrap();
        assert_eq!(store.get_chain_plasma().unwrap(), BigInt::from(63_000u64));
        let raw_plasma = memdb.get(crate::account::keys::CHAIN_PLASMA_KEY).unwrap();
        assert_eq!(raw_plasma.len(), 32);

        // Received markers.
        let send_hash = Hash::new(b"send-1");
        assert!(!store.is_received(send_hash));
        store.mark_as_received(send_hash).unwrap();
        assert!(store.is_received(send_hash));

        // Sequencer front / pop.
        let mb = new_account_mailbox(control_address(), new_mem_db());
        assert_eq!(store.sequencer_front(&*mb).unwrap(), None);
        let h1 = AccountHeader::new(control_address(), HashHeight::new(Hash::new(b"h1"), 1));
        let h2 = AccountHeader::new(control_address(), HashHeight::new(Hash::new(b"h2"), 2));
        mb.sequencer_push_back(h1);
        mb.sequencer_push_back(h2);
        assert_eq!(store.sequencer_front(&*mb).unwrap(), Some(h1));
        store.sequencer_pop_front();
        assert_eq!(store.sequencer_front(&*mb).unwrap(), Some(h2));
        store.sequencer_pop_front();
        assert_eq!(store.sequencer_front(&*mb).unwrap(), None);
    }

    #[test]
    fn closed_db_balance_map_and_mailbox_preserve_is_closed() {
        let dir = tempfile::tempdir().unwrap();
        let (wrapper, raw) = new_leveldb(dir.path()).unwrap();
        raw.close().unwrap();

        let store = new_account_store(control_address(), Arc::clone(&wrapper));
        let err = store.get_balance_map().unwrap_err();
        assert!(err.is_closed(), "expected is_closed(), got {err}");

        let mb = new_account_mailbox(control_address(), wrapper);
        let err2 = mb
            .for_each_unreceived_account_block_hash(&mut |_| Ok(true))
            .unwrap_err();
        assert!(err2.is_closed(), "expected is_closed(), got {err2}");
    }

    #[test]
    fn sequencer_front_handles_last_gt_total_and_u64_max() {
        let mem = new_mem_db();
        let store = new_account_store(control_address(), Arc::clone(&mem));
        let mb = new_account_mailbox(control_address(), new_mem_db());

        // last (5) > total (0) -> Ok(None) without panicking or looking up height 6.
        mem.put(
            SEQUENCER_LAST_RECEIVED_KEY,
            &zenon_common::bytes::uint64_to_bytes(5),
        )
        .unwrap();
        assert_eq!(store.sequencer_front(&*mb).unwrap(), None);

        // last == u64::MAX -> Ok(None) without overflow.
        mem.put(
            SEQUENCER_LAST_RECEIVED_KEY,
            &zenon_common::bytes::uint64_to_bytes(u64::MAX),
        )
        .unwrap();
        assert_eq!(store.sequencer_front(&*mb).unwrap(), None);
    }
}
