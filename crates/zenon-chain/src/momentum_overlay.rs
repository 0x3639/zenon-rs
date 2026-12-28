//! Where the account-blocks of a momentum are while it is executed.

use std::collections::hash_map::Entry;
use std::sync::Arc;

use zenon_common::hash::PeerHashMap;
use zenon_common::logs::targets;
use zenon_common::storage::KvRead;
use zenon_common::sync::{lock_rank, Mutex};
use zenon_common::types::{Address, HashHeight};
use zenon_common::zinfo;
use zenon_nom::AccountBlockTransaction;
use zenon_store::{Patch, PinnedStagedView};

use crate::account::AccountStore;
use crate::account_pool::{
    check_follows, put_patch, steal_patch, AccountKvView, OverlayMap, PoolAccountStore,
    PooledAccountView, Stable, StableAccountView,
};
use crate::chain::Chain;
use crate::error::ChainError;
use crate::interface::InsertGuard;
use crate::momentum::MomentumStore;
use crate::store::read_frontier_identifier;
#[cfg(feature = "test-hooks")]
use crate::test_hooks::ChainTestHooks;

/// The state an account-block is executed on: what is confirmed, and blocks on top of it.
pub trait AccountStates: Send + Sync {
    /// The account chain of `address` up to `identifier`, or `None` if that is not the last
    /// confirmed block nor one on top of it. `frontier` is what the caller works with. An error is
    /// one of this node and says nothing about a block.
    fn get_account_store_at(
        &self,
        frontier: &MomentumStore<Arc<PinnedStagedView>>,
        address: Address,
        identifier: HashHeight,
    ) -> Result<Option<PoolAccountStore>, ChainError>;

    /// What the unconfirmed block `identifier` of `address` changed.
    fn get_patch(&self, address: Address, identifier: HashHeight) -> Option<Patch>;
}

/// With the pending blocks of the account pool.
impl AccountStates for Chain {
    fn get_account_store_at(
        &self,
        frontier: &MomentumStore<Arc<PinnedStagedView>>,
        address: Address,
        identifier: HashHeight,
    ) -> Result<Option<PoolAccountStore>, ChainError> {
        Chain::get_account_store_at(self, frontier, address, identifier)
    }

    fn get_patch(&self, address: Address, identifier: HashHeight) -> Option<Patch> {
        Chain::get_patch(self, address, identifier)
    }
}

/// The blocks of one momentum that were executed so far, on top of the confirmed state (the
/// overlays of `MomentumVM.ApplyMomentum`).
///
/// The account pool has nothing to do with it: until the momentum is committed, nobody else sees
/// its blocks, and what is pending does not count for them. If it is refused, dropping this is all
/// there is to undo.
pub struct MomentumOverlay {
    confirmed: Arc<dyn Stable>,
    accounts: Mutex<PeerHashMap<Address, AccountOverlay>>,
    #[cfg(feature = "test-hooks")]
    hooks: Option<Arc<ChainTestHooks>>,
}

/// One account's blocks of the momentum. There is one state, that after the last block: any peer
/// can send a momentum with thousands of blocks of one account.
struct AccountOverlay {
    confirmed: Arc<dyn KvRead + Send + Sync>,
    frontier: HashHeight,
    state: Arc<OverlayMap>,
    /// By block. Descendants have an empty one, theirs is with the block that sent them.
    patches: PeerHashMap<HashHeight, Patch>,
}

impl MomentumOverlay {
    pub(crate) fn new(chain: &Chain) -> Self {
        Self {
            #[cfg(feature = "test-hooks")]
            hooks: chain.test_hooks(),
            ..Self::on(chain.momentum_pool() as Arc<dyn Stable>)
        }
    }

    fn on(confirmed: Arc<dyn Stable>) -> Self {
        Self {
            confirmed,
            accounts: Mutex::with_rank(PeerHashMap::default(), lock_rank::L4),
            #[cfg(feature = "test-hooks")]
            hooks: None,
        }
    }

    /// Adds the next executed block. The insert lock keeps the confirmed state as it is.
    ///
    /// Whether its descendants are linked is up to the verifier, which asks for it only from the
    /// height of the contract-receive rules on. Below, they are stored as they came
    /// (`buildStoredAccountPatch`).
    pub fn add(
        &self,
        _insert_guard: &InsertGuard<'_>,
        mut transaction: AccountBlockTransaction,
    ) -> Result<(), ChainError> {
        let address = transaction.block.address;
        let identifier = transaction.block.identifier();
        #[cfg(feature = "test-hooks")]
        if let Some(ref hooks) = self.hooks {
            hooks.on_force_add(identifier);
        }
        let mut accounts = self.accounts.lock();
        let account = match accounts.entry(address) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let confirmed = self.confirmed.get_stable_account_kv(address);
                entry.insert(AccountOverlay {
                    frontier: read_frontier_identifier(&*confirmed)?,
                    confirmed,
                    state: Arc::default(),
                    patches: PeerHashMap::default(),
                })
            }
        };
        check_follows(&transaction.block, account.frontier)?;
        let patch = steal_patch(&mut transaction)?;
        // Nobody reads the state before this block any more, so this copies nothing.
        put_patch(Arc::make_mut(&mut account.state), &patch);
        for descendant in &transaction.block.descendant_blocks {
            account
                .patches
                .insert(descendant.identifier(), Patch::new());
        }
        account.patches.insert(identifier, patch);
        account.frontier = identifier;
        Ok(())
    }

    /// Only at the last block so far: the blocks of an account are executed one after the other.
    fn account_store(
        &self,
        address: Address,
        identifier: HashHeight,
    ) -> Result<Option<PoolAccountStore>, ChainError> {
        let accounts = self.accounts.lock();
        let (frontier, view) = match accounts.get(&address) {
            Some(account) => {
                let confirmed = Arc::clone(&account.confirmed);
                let state = Arc::clone(&account.state);
                let view = PooledAccountView::new(confirmed, state);
                (account.frontier, AccountKvView::Pooled(view))
            }
            None => {
                let confirmed = self.confirmed.get_stable_account_kv(address);
                let frontier = read_frontier_identifier(&*confirmed)?;
                let view = StableAccountView::new(confirmed);
                (frontier, AccountKvView::Stable(view))
            }
        };
        if frontier == identifier {
            return Ok(Some(AccountStore::new(address, view)));
        }
        zinfo!(
            target: targets::CHAIN,
            module = "momentum-overlay",
            address = %address,
            identifier = ?identifier,
            frontier_identifier = ?frontier,
            "unable to get account store"
        );
        Ok(None)
    }

    #[cfg(test)]
    fn kept_bytes(&self) -> usize {
        let accounts = self.accounts.lock();
        let bytes_of = |account: &AccountOverlay| {
            let entries = account.state.iter();
            let state = entries.map(|(key, value)| key.len() + value.as_ref().map_or(0, Vec::len));
            let patches = account.patches.values().map(|patch| patch.dump().len());
            state.chain(patches).sum::<usize>()
        };
        accounts.values().map(bytes_of).sum()
    }
}

impl AccountStates for MomentumOverlay {
    /// What is confirmed is as in `frontier`: the insert lock keeps it so until the momentum is in.
    fn get_account_store_at(
        &self,
        _frontier: &MomentumStore<Arc<PinnedStagedView>>,
        address: Address,
        identifier: HashHeight,
    ) -> Result<Option<PoolAccountStore>, ChainError> {
        #[cfg(feature = "test-hooks")]
        if let Some(ref hooks) = self.hooks {
            hooks.on_read_account_state(identifier);
        }
        self.account_store(address, identifier)
    }

    fn get_patch(&self, address: Address, identifier: HashHeight) -> Option<Patch> {
        let accounts = self.accounts.lock();
        accounts.get(&address)?.patches.get(&identifier).cloned()
    }
}

#[cfg(test)]
mod tests {
    use zenon_common::storage::{KvError, KvIter, KvRead, MemKv};
    use zenon_common::types::PLASMA_CONTRACT;
    use zenon_nom::{
        AccountBlock, DescendantBlocks, BLOCK_TYPE_CONTRACT_RECEIVE, BLOCK_TYPE_CONTRACT_SEND,
        BLOCK_TYPE_USER_SEND,
    };

    use super::*;

    /// Nothing is confirmed yet.
    struct NothingConfirmed;

    impl Stable for NothingConfirmed {
        fn get_stable_account_kv(&self, _: Address) -> Arc<dyn KvRead + Send + Sync> {
            Arc::new(MemKv::new())
        }

        fn get_frontier_momentum_store(
            &self,
        ) -> Option<MomentumStore<Arc<dyn KvRead + Send + Sync>>> {
            None
        }
    }

    fn next_block(address: Address, previous: HashHeight, data: Vec<u8>) -> AccountBlock {
        let mut block = AccountBlock {
            block_type: BLOCK_TYPE_USER_SEND,
            address,
            height: previous.height + 1,
            previous_hash: previous.hash,
            data,
            ..AccountBlock::default()
        };
        block.hash = block.compute_hash();
        block
    }

    fn sets(key: &str, value: &str) -> Patch {
        let mut patch = Patch::new();
        patch.put(key.as_bytes(), value.as_bytes());
        patch
    }

    fn user(byte: u8) -> Address {
        Address([byte; 20])
    }

    /// Any peer can send a momentum with thousands of blocks of one account: they are executed
    /// before the momentum's last signature is checked. What is kept of them must not be more than
    /// a few times what the momentum itself has.
    #[test]
    fn what_is_kept_grows_with_the_blocks_not_with_their_square() {
        const BLOCKS: usize = 200;
        const DATA: usize = 1024;
        let overlay = MomentumOverlay::on(Arc::new(NothingConfirmed));
        let guard = InsertGuard::standalone("test");
        let address = user(1);
        let mut previous = HashHeight::ZERO;
        let mut sent = 0;
        for _ in 0..BLOCKS {
            let block = next_block(address, previous, vec![7; DATA]);
            previous = block.identifier();
            sent += block.serialize().unwrap().len();
            let executed = AccountBlockTransaction::new(block, sets("balance", "1"));
            overlay.add(&guard, executed).unwrap();
        }
        let kept = overlay.kept_bytes();
        assert!(kept > BLOCKS * DATA, "the blocks are there: {kept}");
        assert!(kept < 4 * sent, "kept {kept} bytes of {sent}");
    }

    /// What this node can't read is no verdict about a block, so it must not look like a block that
    /// is not there.
    #[test]
    fn a_state_that_can_not_be_read_is_an_error() {
        struct Unreadable;

        impl KvRead for Unreadable {
            fn get(&self, _: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
                Err(KvError::Closed)
            }

            fn iter_prefix<'a>(&'a self, _: &[u8]) -> Result<KvIter<'a>, KvError> {
                Err(KvError::Closed)
            }
        }

        impl Stable for Unreadable {
            fn get_stable_account_kv(&self, _: Address) -> Arc<dyn KvRead + Send + Sync> {
                Arc::new(Unreadable)
            }

            fn get_frontier_momentum_store(
                &self,
            ) -> Option<MomentumStore<Arc<dyn KvRead + Send + Sync>>> {
                None
            }
        }

        let overlay = MomentumOverlay::on(Arc::new(Unreadable));
        let first = next_block(user(1), HashHeight::ZERO, vec![1]);
        for id in [HashHeight::ZERO, first.identifier()] {
            assert!(overlay.account_store(user(1), id).is_err());
        }
        let executed = AccountBlockTransaction::new(first, sets("balance", "1"));
        let refused = overlay.add(&InsertGuard::standalone("test"), executed);
        assert!(refused.is_err());
    }

    /// A second block is executed on the state after the first one, and both their patches are
    /// there in the end.
    #[test]
    fn a_block_follows_the_one_before_it_in_the_momentum() {
        let overlay = MomentumOverlay::on(Arc::new(NothingConfirmed));
        let guard = InsertGuard::standalone("test");
        let first = next_block(user(1), HashHeight::ZERO, vec![1]);
        let second = next_block(user(1), first.identifier(), vec![2]);
        let value = |block: &AccountBlock, key: &str| {
            let store = overlay.account_store(user(1), block.identifier());
            store
                .unwrap()
                .unwrap()
                .into_inner()
                .get(key.as_bytes())
                .unwrap()
        };

        let executed = AccountBlockTransaction::new(first.copy(), sets("balance", "9"));
        overlay.add(&guard, executed).unwrap();
        assert_eq!(value(&first, "balance").unwrap(), b"9");
        // Somebody still reads the state after the first block.
        let after_first = overlay
            .account_store(user(1), first.identifier())
            .unwrap()
            .unwrap();

        let mut patch = sets("other", "2");
        patch.delete(b"balance");
        overlay
            .add(&guard, AccountBlockTransaction::new(second.copy(), patch))
            .unwrap();
        assert_eq!(value(&second, "balance"), None);
        assert_eq!(value(&second, "other").unwrap(), b"2");
        let before = after_first.identifier().unwrap();
        assert_eq!(before, first.identifier());

        let changed = |block: &AccountBlock| {
            let patch = overlay.get_patch(user(1), block.identifier()).unwrap();
            let keys = patch.iter().map(|(key, _)| key.to_vec());
            keys.collect::<Vec<_>>()
        };
        assert!(changed(&first).contains(&b"balance".to_vec()));
        assert!(!changed(&first).contains(&b"other".to_vec()));
        assert!(changed(&second).contains(&b"other".to_vec()));

        assert!(overlay
            .account_store(user(1), first.identifier())
            .unwrap()
            .is_none());
        assert!(overlay
            .account_store(user(2), first.identifier())
            .unwrap()
            .is_none());
        assert!(overlay.get_patch(user(2), first.identifier()).is_none());
        assert!(overlay
            .account_store(user(2), HashHeight::ZERO)
            .unwrap()
            .is_some());
    }

    /// Nothing changes when a block does not follow the last one.
    #[test]
    fn a_block_that_does_not_follow_is_refused() {
        let overlay = MomentumOverlay::on(Arc::new(NothingConfirmed));
        let guard = InsertGuard::standalone("test");
        let first = next_block(user(1), HashHeight::ZERO, vec![1]);
        let other = next_block(user(1), HashHeight::ZERO, vec![2]);
        let executed = |block: &AccountBlock| {
            AccountBlockTransaction::new(block.copy(), sets("by", &block.hash.to_string()))
        };
        overlay.add(&guard, executed(&first)).unwrap();
        let kept = overlay.kept_bytes();
        for refused in [&first, &other] {
            let err = overlay.add(&guard, executed(refused)).unwrap_err();
            let text = err.to_string();
            assert!(text.contains("previous doesn't match with"), "{text}");
        }
        assert_eq!(overlay.kept_bytes(), kept);
        let store = overlay.account_store(user(1), first.identifier());
        assert!(store.unwrap().is_some());
    }

    /// The descendants of a contract receive are blocks of the momentum too, with nothing of
    /// their own to apply.
    #[test]
    fn descendants_are_added_with_the_receive_that_sent_them() {
        let overlay = MomentumOverlay::on(Arc::new(NothingConfirmed));
        let guard = InsertGuard::standalone("test");
        let mut sent = next_block(PLASMA_CONTRACT, HashHeight::ZERO, vec![1]);
        sent.block_type = BLOCK_TYPE_CONTRACT_SEND;
        sent.hash = sent.compute_hash();
        let mut receive = next_block(PLASMA_CONTRACT, sent.identifier(), Vec::new());
        receive.block_type = BLOCK_TYPE_CONTRACT_RECEIVE;
        receive.descendant_blocks = DescendantBlocks(vec![sent.copy()]);
        receive.hash = receive.compute_hash();
        let sent = sent.identifier();
        let executed = AccountBlockTransaction::new(receive.copy(), sets("fused", "1"));
        overlay.add(&guard, executed).unwrap();

        let patch = overlay.get_patch(PLASMA_CONTRACT, receive.identifier());
        assert!(patch.is_some_and(|patch| !patch.is_empty()));
        let patch = overlay.get_patch(PLASMA_CONTRACT, sent);
        assert!(patch.is_some_and(|patch| patch.is_empty()));
        let store = overlay
            .account_store(PLASMA_CONTRACT, receive.identifier())
            .unwrap()
            .unwrap();
        for id in [sent, receive.identifier()] {
            let block = store.by_height(id.height).unwrap().unwrap();
            assert_eq!(block.identifier(), id);
        }
    }
}
