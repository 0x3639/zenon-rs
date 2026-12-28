//! Top-level consensus coordinator (`consensus/consensus.go` & `consensus/interfaces.go`).
//!
//! Wires together concrete [`ElectionManager`], [`PointsImpl`], [`SealVerifier`], and
//! [`ConsensusDb`] (`TableId::Consensus`):
//! - Registers `points` and `election_manager` as [`MomentumEventListener`]s on `chain` on
//!   [`Consensus::start`] and unregisters them on [`Consensus::stop`].
//! - Answers whose slot it is ([`Consensus::slot_at`]). go-zenon had a worker here that told the
//!   pillar when a slot began. As in go-zenon-v1 the pillar asks.
//! - Uses [`ProtocolParams`] for `consensus_config` and `epoch_duration` (zero global mutables).

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use zenon_chain::{Chain, MomentumEventListener};
use zenon_common::logs::targets;
use zenon_common::params::{ProtocolParams, DEFAULT_EPOCH_DURATION};
use zenon_common::sync::{lock_rank, Mutex};
use zenon_common::ticker::new_ticker;
use zenon_common::types::{Address, HashHeight};
use zenon_common::zinfo;
use zenon_nom::Momentum;
use zenon_store::StateBackend;

use crate::api::PillarReader;
use crate::api_impl::ConsensusApi;
use crate::chain_ticker::{ConsensusChain, ConsensusMomentumStore};
use crate::election::{ElectionManager, ElectionReader};
use crate::error::ConsensusError;
use crate::events::ProducerEvent;
use crate::points::{Points, PointsImpl};
use crate::seal_verifier::{producer_at, SealVerifier};
use crate::storage::{new_consensus_db, ConsensusDb};

/// Default consensus epoch duration (24 hours; `consensus.EpochDuration`).
pub const EPOCH_DURATION: Duration = DEFAULT_EPOCH_DURATION;

/// Interface for verifying momentum producers (`consensus.Verifier`).
pub trait ConsensusVerifier: Send + Sync {
    /// Checks `momentum` against the election implied by the current frontier.
    fn verify_momentum_producer(&self, momentum: &Momentum) -> Result<bool, ConsensusError>;

    /// Checks `momentum` against the election implied by the chain ending at `frontier`.
    fn verify_momentum_producer_at(
        &self,
        frontier: HashHeight,
        momentum: &Momentum,
    ) -> Result<bool, ConsensusError>;
}

/// Full consensus module interface (`consensus.Consensus`).
pub trait Consensus: ConsensusVerifier + Send + Sync {
    fn init(&self) -> Result<(), ConsensusError>;
    fn start(&self) -> Result<(), ConsensusError>;
    fn stop(&self) -> Result<(), ConsensusError>;

    fn get_momentum_producer(&self, timestamp: SystemTime) -> Result<Address, ConsensusError>;

    /// The slot of `time` and whose it is as seen from the present frontier, if there is one
    /// ([`ElectionManager::slot_at`]).
    fn slot_at(&self, time: SystemTime) -> Result<Option<ProducerEvent>, ConsensusError>;

    fn frontier_pillar_reader(&self) -> Arc<dyn PillarReader>;
    fn fixed_pillar_reader(&self, identifier: HashHeight) -> Arc<dyn PillarReader>;
    fn fixed_pillar_reader_for_store(
        &self,
        momentum_store: Option<Arc<dyn ConsensusMomentumStore>>,
    ) -> Arc<dyn PillarReader>;
}

struct LifecycleState {
    started: bool,
    stopped: bool,
    points_listener: Option<Arc<dyn MomentumEventListener>>,
    election_listener: Option<Arc<dyn MomentumEventListener>>,
}

/// Concrete [`Consensus`] implementation (`consensus.consensus`).
pub struct ConsensusImpl {
    chain: Arc<dyn ConsensusChain>,
    db: Arc<ConsensusDb>,
    election_manager: Arc<ElectionManager>,
    points: Arc<PointsImpl>,
    seal_verifier: SealVerifier,
    lifecycle: Mutex<LifecycleState>,
}

fn cache_size_for_params(params: &ProtocolParams) -> usize {
    let tick_secs = params.consensus_config.tick_duration_sec();
    ((7 * 24 * 60 * 60) / tick_secs.max(1)).max(1) as usize
}

impl ConsensusImpl {
    /// Instantiates a new consensus object sharing `chain`'s unified 5-table `TableId::Consensus`
    /// with Alphanet default [`ProtocolParams`].
    pub fn from_chain(chain: Arc<Chain>) -> Arc<Self> {
        let params = Arc::clone(chain.params());
        Self::from_chain_with_params(chain, params)
    }

    /// Instantiates a new consensus object sharing `chain`'s unified 5-table `TableId::Consensus`
    /// with explicit [`ProtocolParams`].
    pub fn from_chain_with_params(chain: Arc<Chain>, params: Arc<ProtocolParams>) -> Arc<Self> {
        let cap = cache_size_for_params(&params);
        let db = Arc::new(ConsensusDb::from_chain(Arc::clone(&chain), cap, cap));
        Self::with_db_and_params(db, chain as Arc<dyn ConsensusChain>, params)
    }

    /// Instantiates a new consensus object over `backend` (`TableId::Consensus`) using Alphanet
    /// default [`ProtocolParams`] (`consensus.NewConsensus`).
    pub fn new(backend: Arc<dyn StateBackend>, chain: Arc<dyn ConsensusChain>) -> Arc<Self> {
        Self::with_params(backend, chain, Arc::new(ProtocolParams::default()))
    }

    /// Instantiates a new consensus object over `backend` (`TableId::Consensus`) with explicit
    /// [`ProtocolParams`] (`PORTING.md` §5.3).
    pub fn with_params(
        backend: Arc<dyn StateBackend>,
        chain: Arc<dyn ConsensusChain>,
        params: Arc<ProtocolParams>,
    ) -> Arc<Self> {
        let cap = cache_size_for_params(&params);
        let db = new_consensus_db(backend, cap, cap);
        Self::with_db_and_params(db, chain, params)
    }

    /// Instantiates a new consensus object over a pre-constructed [`ConsensusDb`].
    pub fn with_db_and_params(
        db: Arc<ConsensusDb>,
        chain: Arc<dyn ConsensusChain>,
        params: Arc<ProtocolParams>,
    ) -> Arc<Self> {
        let genesis_time = chain.get_genesis_momentum().timestamp_time();
        let epoch_ticker = Arc::new(new_ticker(genesis_time, params.epoch_duration));

        let election_manager = ElectionManager::new_with_config(
            Arc::clone(&chain),
            Arc::clone(&db),
            params.consensus_config,
        );
        let points = PointsImpl::new(
            Arc::clone(&election_manager) as Arc<dyn ElectionReader>,
            epoch_ticker,
            Arc::clone(&chain),
            Arc::clone(&db),
        );
        let seal_verifier = SealVerifier::new(
            Arc::clone(&chain),
            Arc::clone(&election_manager) as Arc<dyn ElectionReader>,
        );

        Arc::new(Self {
            chain,
            db,
            election_manager,
            points,
            seal_verifier,
            lifecycle: Mutex::with_rank(
                LifecycleState {
                    started: false,
                    stopped: false,
                    points_listener: None,
                    election_listener: None,
                },
                lock_rank::L2,
            ),
        })
    }

    /// Returns a reference to the underlying [`ConsensusDb`].
    #[must_use]
    pub fn db(&self) -> &Arc<ConsensusDb> {
        &self.db
    }

    /// Returns a reference to the underlying [`ElectionManager`].
    #[must_use]
    pub fn election_manager(&self) -> &Arc<ElectionManager> {
        &self.election_manager
    }

    /// Returns a reference to the underlying [`PointsImpl`].
    #[must_use]
    pub fn points(&self) -> &Arc<PointsImpl> {
        &self.points
    }

    /// Returns a reference to the concrete [`SealVerifier`].
    #[must_use]
    pub fn seal_verifier(&self) -> &SealVerifier {
        &self.seal_verifier
    }

    /// Note (`OWNERSHIP.tsv` line 11 / `PORTING.md` §5.2): `MomentumEventHub::unregister` removes
    /// the listeners from future broadcasts without waiting for one that runs.
    fn unregister_listeners(&self) {
        // Hold `self.lifecycle` (`L2`) across `chain.unregister` (`L6`) so a concurrent `start()`
        // cannot register listeners after `stop()` has completed.
        let mut state = self.lifecycle.lock();
        state.stopped = true;

        if let Some(listener) = state.points_listener.take() {
            self.chain.unregister(&listener);
        }
        if let Some(listener) = state.election_listener.take() {
            self.chain.unregister(&listener);
        }
    }
}

impl Drop for ConsensusImpl {
    fn drop(&mut self) {
        self.unregister_listeners();
    }
}

impl ConsensusVerifier for ConsensusImpl {
    fn verify_momentum_producer(&self, momentum: &Momentum) -> Result<bool, ConsensusError> {
        self.seal_verifier.verify_producer(momentum)
    }

    fn verify_momentum_producer_at(
        &self,
        frontier: HashHeight,
        momentum: &Momentum,
    ) -> Result<bool, ConsensusError> {
        self.seal_verifier.verify_producer_at(frontier, momentum)
    }
}

impl Consensus for ConsensusImpl {
    fn init(&self) -> Result<(), ConsensusError> {
        self.points.delete_unfinished();
        Ok(())
    }

    fn start(&self) -> Result<(), ConsensusError> {
        zinfo!(target: targets::CONSENSUS, "starting ...");

        {
            let mut state = self.lifecycle.lock();
            if state.started || state.stopped {
                zinfo!(target: targets::CONSENSUS, "started");
                return Ok(());
            }

            // Still holding `self.lifecycle` (`L2`) so `stop()` cannot interleave unregister before
            // register.
            let points_l: Arc<dyn MomentumEventListener> = self.points.clone();
            let election_l: Arc<dyn MomentumEventListener> = self.election_manager.clone();
            self.chain.register(Arc::clone(&points_l));
            self.chain.register(Arc::clone(&election_l));

            state.points_listener = Some(points_l);
            state.election_listener = Some(election_l);
            state.started = true;
        }

        zinfo!(target: targets::CONSENSUS, "started");
        Ok(())
    }

    /// Stops consensus idempotently, unregistering its chain listeners.
    fn stop(&self) -> Result<(), ConsensusError> {
        zinfo!(target: targets::CONSENSUS, "stopping ...");
        self.unregister_listeners();
        zinfo!(target: targets::CONSENSUS, "stopped");
        Ok(())
    }

    fn get_momentum_producer(&self, timestamp: SystemTime) -> Result<Address, ConsensusError> {
        let election = self.election_manager.election_by_time(timestamp)?;
        producer_at(&election, timestamp)
    }

    fn slot_at(&self, time: SystemTime) -> Result<Option<ProducerEvent>, ConsensusError> {
        self.election_manager.slot_at(time)
    }

    fn frontier_pillar_reader(&self) -> Arc<dyn PillarReader> {
        Arc::new(ConsensusApi::new(
            self.chain.get_frontier_momentum_store(),
            Arc::clone(&self.election_manager) as Arc<dyn ElectionReader>,
            Arc::clone(&self.points) as Arc<dyn Points>,
        ))
    }

    fn fixed_pillar_reader(&self, identifier: HashHeight) -> Arc<dyn PillarReader> {
        self.fixed_pillar_reader_for_store(self.chain.get_momentum_store(identifier))
    }

    fn fixed_pillar_reader_for_store(
        &self,
        momentum_store: Option<Arc<dyn ConsensusMomentumStore>>,
    ) -> Arc<dyn PillarReader> {
        Arc::new(ConsensusApi::new(
            momentum_store,
            Arc::clone(&self.election_manager) as Arc<dyn ElectionReader>,
            Arc::clone(&self.points) as Arc<dyn Points>,
        ))
    }
}

/// Convenience constructor mirroring Go `consensus.NewConsensus`.
pub fn new_consensus(
    backend: Arc<dyn StateBackend>,
    chain: Arc<dyn ConsensusChain>,
) -> Arc<ConsensusImpl> {
    ConsensusImpl::new(backend, chain)
}

/// Convenience constructor mirroring Go `consensus.NewConsensus` with explicit [`ProtocolParams`].
pub fn new_consensus_with_params(
    backend: Arc<dyn StateBackend>,
    chain: Arc<dyn ConsensusChain>,
    params: Arc<ProtocolParams>,
) -> Arc<ConsensusImpl> {
    ConsensusImpl::with_params(backend, chain, params)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use zenon_common::math::I512;
    use zenon_common::params::ConsensusConfig;
    use zenon_common::time::unix_secs_to_system_time;
    use zenon_common::types::{Hash, ZNN_TOKEN_STANDARD};
    use zenon_store::{MemEngine, StoreConfig, VersionedStore};

    use super::*;

    #[test]
    fn from_chain_end_to_end_indexes_seal_verifier_and_rollback() {
        use std::path::PathBuf;
        use std::sync::atomic::AtomicU64;

        use zenon_abi::abi::{AbiValue, GoString};
        use zenon_abi::definition::pillars::{
            get_delegation_info_key, get_pillar_info_key, ABI_PILLARS,
            DELEGATION_INFO_VARIABLE_NAME, PILLAR_INFO_VARIABLE_NAME,
        };
        use zenon_chain::momentum::get_account_storage_prefix;
        use zenon_chain::store::Genesis;
        use zenon_common::bytes::{join_bytes, u256_to_bytes};
        use zenon_common::crypto::{ed25519_pubkey_to_address, ed25519_public_key, ed25519_sign};
        use zenon_common::math::U256;
        use zenon_common::types::PILLAR_CONTRACT;
        use zenon_nom::MomentumTransaction;
        use zenon_store::{FlushPolicy, HeightLog, HeightLogConfig, Patch};

        static SEQ: AtomicU64 = AtomicU64::new(0);
        struct TmpDir(PathBuf);
        impl Drop for TmpDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let dir = TmpDir(std::env::temp_dir().join(format!(
            "zenon_cons_e2e_{}_{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        )));
        let _ = std::fs::remove_dir_all(&dir.0);
        std::fs::create_dir_all(&dir.0).unwrap();

        let seed = [0x44u8; 32];
        let pk = ed25519_public_key(&seed);
        let addr = ed25519_pubkey_to_address(&pk);
        let g_unix = 1_700_000_000u64;

        let sign_m = |h: u64, ts: u64, prev: Hash| {
            let mut m = Momentum {
                version: 1,
                chain_identifier: 1,
                previous_hash: prev,
                height: h,
                timestamp_unix: ts,
                timestamp: Some(unix_secs_to_system_time(ts as i64)),
                public_key: pk.to_vec(),
                ..Default::default()
            };
            m.hash = m.compute_hash();
            m.signature = ed25519_sign(&seed, m.hash.bytes()).to_vec();
            m
        };

        // Build genesis patch registering active pillar "alpha" backed by 10_000 ZNN.
        let mut g_patch = Patch::new();
        let name = GoString::from("alpha");
        let pillar_data = ABI_PILLARS
            .pack_variable(
                PILLAR_INFO_VARIABLE_NAME,
                &[
                    AbiValue::from(name.clone()),
                    AbiValue::from(addr),
                    AbiValue::from(addr),
                    AbiValue::from(addr),
                    AbiValue::from(I512::from_u64(15_000)),
                    AbiValue::from(0i64),
                    AbiValue::from(0i64),
                    AbiValue::from(0u8),
                    AbiValue::from(100u8),
                    AbiValue::from(1u8),
                ],
            )
            .unwrap();
        let deleg_data = ABI_PILLARS
            .pack_variable(
                DELEGATION_INFO_VARIABLE_NAME,
                &[AbiValue::from(name.clone())],
            )
            .unwrap();
        let pillar_prefix = get_account_storage_prefix(PILLAR_CONTRACT);
        g_patch.put(
            &join_bytes(&[&pillar_prefix, &get_pillar_info_key(&name)]),
            &pillar_data,
        );
        g_patch.put(
            &join_bytes(&[&pillar_prefix, &get_delegation_info_key(addr)]),
            &deleg_data,
        );
        let mut znn_key = [0u8; 21];
        znn_key[0] = 8;
        znn_key[1..].copy_from_slice(addr.bytes());
        g_patch.put(&znn_key, &u256_to_bytes(U256::from_u64(10_000)));

        let genesis = sign_m(1, g_unix, Hash::ZERO);

        struct StaticGenesis {
            m: Momentum,
            patch: Patch,
        }
        impl Genesis for StaticGenesis {
            fn chain_identifier(&self) -> u64 {
                1
            }
            fn is_genesis_momentum(&self, hash: Hash) -> bool {
                self.m.hash == hash
            }
            fn get_genesis_momentum(&self) -> Momentum {
                self.m.clone()
            }
            fn get_genesis_transaction(&self) -> MomentumTransaction {
                MomentumTransaction::new(self.m.clone(), self.patch.clone())
            }
            fn get_spork_address(&self) -> Option<Address> {
                None
            }
        }

        let cfg = StoreConfig {
            hot_cache_bytes: 64 * 1024,
            flush_policy: FlushPolicy {
                max_count: 1,
                ..FlushPolicy::default()
            },
            ..StoreConfig::default()
        };
        let hlog = Arc::new(HeightLog::open_with(&dir.0, HeightLogConfig::default()).unwrap());
        let vstore =
            VersionedStore::from_parts_in_dir(Arc::new(MemEngine::new()), hlog, None, cfg).unwrap();
        let params = Arc::new(
            ProtocolParams::alphanet()
                .with_consensus_config(ConsensusConfig {
                    block_time: 2,
                    node_count: 2,
                    rand_count: 1,
                    counting_zts: ZNN_TOKEN_STANDARD,
                })
                .with_epoch_duration(Duration::from_secs(8)),
        );
        let gen_arc: Arc<dyn Genesis> = Arc::new(StaticGenesis {
            m: genesis.clone(),
            patch: g_patch,
        });
        let chain = Chain::with_params(
            vstore,
            "mem",
            false,
            Some(Arc::clone(&gen_arc)),
            Arc::clone(&params),
        );
        chain.init().unwrap();

        let cs = ConsensusImpl::from_chain_with_params(Arc::clone(&chain), Arc::clone(&params));
        cs.init().unwrap();
        cs.start().unwrap();

        // Commit m2 (tick 0, +2s), m3 (tick 1, +4s), m4 (tick 2 / epoch 1, +8s).
        let m2 = sign_m(2, g_unix + 2, genesis.hash);
        let m3 = sign_m(3, g_unix + 4, m2.hash);
        let m4 = sign_m(4, g_unix + 8, m3.hash);

        // Verify SealVerifier directly over FrontierView before committing m2!
        let view = chain.momentum_pool().frontier_view();
        cs.seal_verifier()
            .verify_seal_on_view(view, Some(gen_arc), Arc::clone(&params), &m2)
            .expect("valid signed m2 must pass SealVerifier::verify_seal_on_view");

        let guard = chain.acquire_insert("test");
        for m in [&m2, &m3, &m4] {
            chain
                .add_momentum_transaction(&guard, MomentumTransaction::new(m.clone(), Patch::new()))
                .unwrap();
        }
        assert_eq!(cs.points().last_completed_period(), 1);
        assert_eq!(cs.points().last_completed_epoch(), 0);

        let reader = cs.frontier_pillar_reader();
        let delegs = reader.get_pillar_delegations_by_epoch(0).unwrap();
        assert_eq!(delegs["alpha"].delegation.weight, I512::from_u64(10_000));
        assert!(cs.election_manager().has_cached_epoch_delegations(0));

        // Rollback to m2 (inside tick 0) fires PointsImpl::delete_momentum and rewinds watermarks!
        chain.rollback_to(&guard, m2.identifier()).unwrap();
        drop(guard);
        assert_eq!(cs.points().last_completed_period(), -1);
        assert_eq!(cs.points().last_completed_epoch(), -1);
        assert!(!cs.election_manager().has_cached_epoch_delegations(0));

        cs.stop().unwrap();
        chain.stop().unwrap();
    }
}
