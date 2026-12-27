//! Locally produced momentum and account-block broadcaster
//! (`protocol/broadcaster.go`).

mod integrated {
    use std::sync::Arc;

    use zenon_chain::{Chain, ChainError};
    use zenon_common::logs::targets;
    use zenon_common::{zerror, zinfo};
    use zenon_nom::AccountBlockTransaction;

    use crate::chain_bridge::UNIMPLEMENTED_SPORK_MSG;
    use crate::clock::{process_exit_fatal_handler, FatalHandler};
    use crate::error::ProtocolError;
    use crate::handler::ProtocolManager;
    use crate::interfaces::{Broadcaster, BuildMomentum, InsertAccountBlock, SyncInfo};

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

        /// Builds a momentum of this node and inserts it atomically into the canonical chain +
        /// coalesced `ChainCache`, enforces the B3 durability drain barrier before broadcasting,
        /// and invokes `fatal` on `CanonicalStateUncertain` and `UnimplementedSporks`
        /// (`CreateMomentum`).
        ///
        /// What is broadcast is the momentum as it was built, so that one that is stored always
        /// goes out, whatever happens to the frontier meanwhile. If one is in the chain and can't
        /// be stored, nothing is built on it: the chain is halted and `fatal` invoked.
        fn create_momentum(&self, build: &BuildMomentum<'_>) {
            let insert = self.chain.acquire_insert("zenon - create momentum");
            if let Err(err) = self.chain.check_not_halted() {
                insert.unlock();
                (self.fatal)(
                    "chain halted before own momentum, can't continue",
                    &ProtocolError::from(err),
                );
                return;
            }
            let Some((momentum_transaction, detailed)) = build(&insert) else {
                return;
            };
            let ident = momentum_transaction.momentum.identifier();
            let changes_for_cache = momentum_transaction.changes.clone();

            zinfo!(
                target: targets::PROTOCOL,
                submodule = "broadcaster",
                identifier = ?ident,
                "creating own momentum"
            );

            if let Err(err) = self
                .chain
                .add_momentum_transaction(&insert, momentum_transaction)
            {
                if err.is_canonical_state_uncertain() {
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
            // B3 drain barrier: locally produced momentums flush durably before P2P broadcast.
            let stored = self
                .chain
                .update_cache(&insert, &detailed, changes_for_cache.as_ref())
                .and_then(|()| self.chain.drain_storage());
            if let Err(err) = stored {
                let is_stopping = err.is_closed() || err.is_cache_stopped();
                // go-zenon-v1 takes the momentum back, and calls the state uncertain if that
                // fails too. Here it is in the chain already.
                let err = if is_stopping || err.is_canonical_state_uncertain() {
                    err
                } else {
                    self.chain.halt(&insert, &err)
                };
                zerror!(
                    target: targets::PROTOCOL,
                    submodule = "broadcaster",
                    identifier = ?ident,
                    reason = %err,
                    "failed to store own momentum"
                );
                if is_stopping {
                    return;
                }
                insert.unlock();
                (self.fatal)(
                    "own momentum is in the chain but not stored, can't continue",
                    &ProtocolError::from(err),
                );
                return;
            }
            insert.unlock();

            zinfo!(
                target: targets::PROTOCOL,
                submodule = "broadcaster",
                identifier = ?ident,
                "broadcasting own momentum"
            );
            self.protocol.broadcast_momentum(Arc::new(detailed), true);
        }

        /// Inserts a locally produced account block and broadcasts it if
        /// insertion succeeds (`CreateAccountBlock`).
        fn create_account_block(
            &self,
            transaction: AccountBlockTransaction,
            insert: &InsertAccountBlock<'_>,
        ) -> Result<(), ChainError> {
            let block = transaction.block.clone();
            insert(transaction)?;
            self.protocol.broadcast_transactions([&block]);
            Ok(())
        }
    }
}

pub use integrated::{new_broadcaster, new_broadcaster_with_fatal, BroadcasterImpl};
