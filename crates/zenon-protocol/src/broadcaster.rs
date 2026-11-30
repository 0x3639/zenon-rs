//! Locally produced momentum and account-block broadcaster
//! (`protocol/broadcaster.go`).

mod integrated {
    use std::sync::Arc;

    use zenon_chain::{Chain, ChainError};
    use zenon_common::logs::targets;
    use zenon_nom::{AccountBlockTransaction, DetailedMomentum, MomentumTransaction};

    use crate::clock::{process_exit_fatal_handler, FatalHandler};
    use crate::error::Error;
    use crate::handler::ProtocolManager;
    use crate::interfaces::{Broadcaster, SyncInfo};

    /// Concrete [`Broadcaster`] inserting locally produced blocks into `chain`
    /// (cache first for momentums, fail-closed on canonical state uncertainty)
    /// and relaying them through `protocol` (`protocol.broadcaster`).
    pub struct BroadcasterImpl {
        chain: Arc<dyn Chain>,
        protocol: Arc<ProtocolManager>,
        fatal: FatalHandler,
    }

    /// Constructs a [`BroadcasterImpl`] using the production fail-closed fatal
    /// handler (`std::process::exit(2)`) (`NewBroadcaster`).
    pub fn new_broadcaster(
        chain: Arc<dyn Chain>,
        protocol: Arc<ProtocolManager>,
    ) -> BroadcasterImpl {
        new_broadcaster_with_fatal(chain, protocol, process_exit_fatal_handler())
    }

    /// Constructs a [`BroadcasterImpl`] with an injectable [`FatalHandler`]
    /// (for `libznn` and tests).
    pub fn new_broadcaster_with_fatal(
        chain: Arc<dyn Chain>,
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

        /// Inserts a locally produced momentum into the cache first, then into
        /// the canonical chain, rolling back the cache on error and invoking
        /// `fatal` on `CanonicalStateUncertain` or cache-rollback failure
        /// (`CreateMomentum`).
        fn create_momentum(
            &self,
            momentum_transaction: MomentumTransaction,
            detailed: DetailedMomentum,
        ) {
            let ident = momentum_transaction.momentum.identifier();
            let prev = momentum_transaction.momentum.previous();
            let momentum = momentum_transaction.momentum.clone();

            tracing::info!(
                target: targets::PROTOCOL,
                submodule = "broadcaster",
                identifier = ?ident,
                "creating own momentum"
            );

            let insert = self
                .chain
                .acquire_insert(&format!("zenon - create momentum {ident:?}"));
            if let Err(err) =
                self.chain
                    .update_cache(&insert, &detailed, momentum_transaction.changes.as_ref())
            {
                insert.unlock();
                tracing::error!(
                    target: targets::PROTOCOL,
                    submodule = "broadcaster",
                    reason = %err,
                    "failed to insert own momentum to chain cache"
                );
                return;
            }
            if let Err(err) = self
                .chain
                .add_momentum_transaction(&insert, momentum_transaction)
            {
                if err.is_canonical_state_uncertain() {
                    insert.unlock();
                    (self.fatal)(
                        "canonical chain state uncertain after failed momentum insertion, can't continue",
                        &Error::from(err),
                    );
                    return;
                }
                if let Err(rollback_err) = self.chain.rollback_cache_to(&insert, prev) {
                    insert.unlock();
                    (self.fatal)(
                        "cache rollback failed after failed momentum insertion, can't continue",
                        &Error::wrap(Error::from(rollback_err), format!("cause: {err}")),
                    );
                    return;
                }
                insert.unlock();
                tracing::error!(
                    target: targets::PROTOCOL,
                    submodule = "broadcaster",
                    reason = %err,
                    "failed to insert own momentum"
                );
                return;
            }
            insert.unlock();

            let Some(store) = self.chain.get_frontier_momentum_store() else {
                tracing::error!(
                    target: targets::PROTOCOL,
                    submodule = "broadcaster",
                    "failed to insert own momentum: frontier momentum store unavailable"
                );
                return;
            };
            let prefetched = match store.prefetch_momentum(&momentum) {
                Ok(d) => d,
                Err(err) => {
                    tracing::error!(
                        target: targets::PROTOCOL,
                        submodule = "broadcaster",
                        reason = %err,
                        "failed to insert own momentum"
                    );
                    return;
                }
            };

            tracing::info!(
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
                tracing::error!(
                    target: targets::PROTOCOL,
                    submodule = "broadcaster",
                    reason = %err,
                    "failed to insert own account-block"
                );
                return Err(err);
            }
            self.protocol.broadcast_account_block(&block);
            Ok(())
        }
    }
}

pub use integrated::{new_broadcaster, new_broadcaster_with_fatal, BroadcasterImpl};
