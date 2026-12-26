//! Locally produced momentum and account-block broadcaster
//! (`protocol/broadcaster.go`).

mod integrated {
    use std::sync::Arc;

    use zenon_chain::{Chain, ChainError};
    use zenon_common::logs::targets;
    use zenon_common::{zerror, zinfo};
    use zenon_nom::{AccountBlockTransaction, DetailedMomentum, MomentumTransaction};

    use crate::chain_bridge::UNIMPLEMENTED_SPORK_MSG;
    use crate::clock::{process_exit_fatal_handler, FatalHandler};
    use crate::error::ProtocolError;
    use crate::handler::ProtocolManager;
    use crate::interfaces::{Broadcaster, SyncInfo};

    /// Concrete [`Broadcaster`] inserting locally produced blocks into concrete [`Chain`]
    /// (atomic `NomState` + `ChainCache` commit, B3 drain barrier before broadcast, fail-closed on
    /// canonical state uncertainty) and relaying them through `protocol` (`protocol.broadcaster`).
    pub struct BroadcasterImpl {
        chain: Arc<Chain>,
        protocol: Arc<ProtocolManager>,
        fatal: FatalHandler,
    }

    /// Constructs a [`BroadcasterImpl`] using the production fail-closed fatal
    /// handler (`std::process::exit(2)`) (`NewBroadcaster`).
    pub fn new_broadcaster(chain: Arc<Chain>, protocol: Arc<ProtocolManager>) -> BroadcasterImpl {
        new_broadcaster_with_fatal(chain, protocol, process_exit_fatal_handler())
    }

    /// Constructs a [`BroadcasterImpl`] with an injectable [`FatalHandler`]
    /// (for `libznn` and tests).
    pub fn new_broadcaster_with_fatal(
        chain: Arc<Chain>,
        protocol: Arc<ProtocolManager>,
        fatal: FatalHandler,
    ) -> BroadcasterImpl {
        BroadcasterImpl {
            chain,
            protocol,
            fatal,
        }
    }

    impl Broadcaster for BroadcasterImpl {
        fn sync_info(&self) -> SyncInfo {
            self.protocol.sync_info()
        }

        fn ready_to_produce(&self) -> bool {
            self.protocol.ready_to_produce()
        }

        /// Inserts a locally produced momentum atomically into the canonical chain + coalesced
        /// `ChainCache`, enforces the B3 durability drain barrier before broadcasting, and invokes
        /// `fatal` on `CanonicalStateUncertain` (`CreateMomentum`).
        fn create_momentum(
            &self,
            momentum_transaction: MomentumTransaction,
            detailed: DetailedMomentum,
        ) {
            let ident = momentum_transaction.momentum.identifier();
            let momentum = momentum_transaction.momentum.clone();
            let changes_for_cache = momentum_transaction.changes.clone();

            zinfo!(
                target: targets::PROTOCOL,
                submodule = "broadcaster",
                identifier = ?ident,
                "creating own momentum"
            );

            let insert = self
                .chain
                .acquire_insert(&format!("zenon - create momentum {ident:?}"));
            if let Err(err) = self
                .chain
                .add_momentum_transaction(&insert, momentum_transaction)
            {
                if err.is_canonical_state_uncertain() {
                    self.chain.halt_admissions(&insert, &err);
                    insert.unlock();
                    (self.fatal)(
                        "canonical chain state uncertain after failed momentum insertion, can't continue",
                        &ProtocolError::from(err),
                    );
                    return;
                }
                insert.unlock();
                zerror!(
                    target: targets::PROTOCOL,
                    submodule = "broadcaster",
                    reason = %err,
                    "failed to insert own momentum"
                );
                let err = ProtocolError::from(err);
                if err.is_unimplemented_spork() {
                    (self.fatal)(UNIMPLEMENTED_SPORK_MSG, &err);
                }
                return;
            }
            if let Err(err) =
                self.chain
                    .update_cache(&insert, &detailed, changes_for_cache.as_ref())
            {
                insert.unlock();
                zerror!(
                    target: targets::PROTOCOL,
                    submodule = "broadcaster",
                    reason = %err,
                    "coalesced chain cache misaligned after inserting own momentum"
                );
                return;
            }
            // B3 drain barrier: locally produced momentums flush durably before P2P broadcast.
            if let Err(err) = self.chain.drain_storage() {
                insert.unlock();
                zerror!(
                    target: targets::PROTOCOL,
                    submodule = "broadcaster",
                    reason = %err,
                    "failed to drain storage after inserting own momentum"
                );
                return;
            }
            insert.unlock();

            let Some(store) = self.chain.get_frontier_momentum_store() else {
                zerror!(
                    target: targets::PROTOCOL,
                    submodule = "broadcaster",
                    "failed to insert own momentum: frontier momentum store unavailable"
                );
                return;
            };
            let prefetched = match store.prefetch_momentum(&momentum) {
                Ok(d) => d,
                Err(err) => {
                    zerror!(
                        target: targets::PROTOCOL,
                        submodule = "broadcaster",
                        reason = %err,
                        "failed to insert own momentum"
                    );
                    return;
                }
            };

            zinfo!(
                target: targets::PROTOCOL,
                submodule = "broadcaster",
                identifier = ?ident,
                "broadcasting own momentum"
            );
            self.protocol.broadcast_momentum(Arc::new(prefetched), true);
        }

        /// Inserts a locally produced account block and broadcasts it if
        /// insertion succeeds (`CreateAccountBlock`).
        fn create_account_block(
            &self,
            account_block_transaction: AccountBlockTransaction,
        ) -> Result<(), ChainError> {
            let block = account_block_transaction.block.clone();
            let insert = self.chain.acquire_insert(&format!(
                "zenon - create account-block {:?}",
                block.header()
            ));
            let res = self
                .chain
                .add_account_block_transaction(&insert, account_block_transaction);
            insert.unlock();
            if let Err(err) = res {
                // Not a failure: a peer's copy came first, and peers have it.
                if !matches!(err, ChainError::BlockAlreadyInPool) {
                    zerror!(
                        target: targets::PROTOCOL,
                        submodule = "broadcaster",
                        reason = %err,
                        "failed to insert own account-block"
                    );
                }
                return Err(err);
            }
            self.protocol.broadcast_account_block(&block);
            Ok(())
        }
    }
}

pub use integrated::{new_broadcaster, new_broadcaster_with_fatal, BroadcasterImpl};
