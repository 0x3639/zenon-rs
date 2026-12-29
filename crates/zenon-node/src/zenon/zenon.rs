//! Core Zenon orchestrator implementation (`zenon/zenon.go`).
//!
//! One unified `zenon-store` (`<DataDir>/nom`) backs the chain, chain cache and consensus
//! tables. A single shared `Arc<Supervisor>` serves the chain bridge, the pillar producer and
//! `ledger.publishRawTransaction`.
//!
//! Startup (`docs/ARCHITECTURE_UPGRADE_PLAN.md` §7.1): `chain -> consensus -> evPrinter ->
//! subscribe -> protocol`. The node starts the RPC servers, the pillar and the P2P switcher after.
//!
//! Shutdown (reverse, with the Stage-5 drain last): `pillar -> subscribe -> protocol ->
//! evPrinter -> background tasks -> consensus -> chain` (`Chain::stop` drains the Stage-5
//! flusher, `fdatasync`s and closes the store).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use zenon_chain::Chain;
use zenon_common::cancel::CancellationToken;
use zenon_common::errors::format_panic_payload;
use zenon_common::go_fs::go_mkdir_all;
use zenon_common::logs::targets;
use zenon_common::params::ProtocolParams;
use zenon_common::sync::{Mutex, RwLock};
use zenon_common::task::TaskGroup;
use zenon_common::zcrit;
use zenon_consensus::{Consensus, ConsensusImpl, ConsensusVerifier};
use zenon_p2p::Server as P2pServer;
use zenon_pillar::{new_pillar_with_supervisor, Manager as PillarManager, PillarManager as Pillar};
use zenon_protocol::{
    new_broadcaster_with_fatal, new_chain_bridge_with_clock, tokio_now, Broadcaster, ChainBridge,
    FatalHandler, ProtocolError, ProtocolManager,
};
use zenon_store::VersionedStore;
use zenon_vm::verifier::{
    new_verifier_with_params, CanonicalBasePlasmaFunc, Verifier, VerifierError,
};
use zenon_vm::{
    canonical_base_plasma_with_params, new_supervisor_with_params, Supervisor, VmExecError,
};
use zenon_wallet::{KeyPair, Manager as WalletManager};

use crate::rpc::api::subscribe::SubscribeServer;
use crate::zenon::config::ZenonConfig;
use crate::zenon::genesis::resolve_network;
use crate::zenon::interfaces::{BoxFuture, SubscribeHook, Zenon, ZenonError};
use crate::zenon::printer::EventPrinter;

/// Records the first failure after which the node cannot go on safely, and signals that it must
/// halt. The process goes on: `znnd` ends it, the host of `libznn` does not.
#[derive(Debug, Default)]
pub struct FatalState {
    error: Mutex<Option<String>>,
    halted: CancellationToken,
}

impl FatalState {
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// The handler of such failures. The node halts first, whatever happens to the log. Only the
    /// first failure is logged, and waits until it is written: it is why the node ends.
    pub fn handler(self: &Arc<Self>) -> FatalHandler {
        let state = Arc::clone(self);
        Arc::new(move |msg: &str, err: &ProtocolError| {
            if state.record(format!("{msg}: {err}")) {
                zcrit!(
                    target: targets::PROTOCOL,
                    fatal = msg,
                    reason = %err,
                    "fatal protocol error; halting node"
                );
            }
        })
    }

    /// Halts the node for the panic `why`, on the thread that panics. Who saw it logs it.
    pub fn panicked(&self, why: &str) {
        self.record(why.to_owned());
    }

    /// Records `failure` and cancels [`FatalState::halted`], if it is the first one. Reports whether
    /// it was. Nothing can panic while the lock is held, which [`Self::panicked`] takes.
    fn record(&self, failure: String) -> bool {
        let mut slot = self.error.lock();
        let first = slot.is_none();
        if first {
            *slot = Some(failure);
        }
        drop(slot);
        self.halted.cancel();
        first
    }

    /// The recorded failure, if any.
    #[must_use]
    pub fn error(&self) -> Option<String> {
        self.error.lock().clone()
    }

    /// Token cancelled once a fatal failure has been recorded.
    #[must_use]
    pub fn halted(&self) -> CancellationToken {
        self.halted.clone()
    }
}

/// Concrete [`Zenon`] node orchestrator (`zenon.zenon`).
pub struct ZenonImpl {
    config: ZenonConfig,
    params: Arc<ProtocolParams>,

    protocol: Arc<ProtocolManager>,
    subscribe: RwLock<Option<Arc<dyn SubscribeHook>>>,
    verifier: Arc<dyn Verifier>,
    supervisor: Arc<Supervisor>,
    chain: Arc<Chain>,
    pillar: Arc<Pillar>,
    consensus: Arc<ConsensusImpl>,
    ev_printer: Arc<EventPrinter>,
    broadcaster: Arc<dyn Broadcaster>,
    fatal: Arc<FatalState>,
    tasks: Arc<TaskGroup>,

    p2p_server: RwLock<Option<Arc<dyn P2pServer>>>,
    wallet_manager: RwLock<Option<Arc<RwLock<WalletManager>>>>,
    pillar_stopped: AtomicBool,
}

/// Factory closure creating a per-instance [`SubscribeHook`] bound to the node's chain.
pub type SubscribeFactory<'a> = &'a dyn Fn(Arc<Chain>) -> Arc<dyn SubscribeHook>;

impl ZenonImpl {
    /// Constructs a [`ZenonImpl`] from `cfg` without starting any subsystem (`zenon.NewZenon`),
    /// wiring a per-instance [`SubscribeServer`] configured with `cfg.max_subscriptions`
    /// (eliminating Go's global subscribe singleton, `PORTING.md` §5.3).
    ///
    /// Rejects the data directories of Go nodes and of zenon-rs v1 before any store file
    /// is created, then opens the unified `zenon-store` under `<DataDir>/nom` and commits or
    /// verifies the genesis.
    pub fn new(cfg: ZenonConfig) -> Result<Arc<Self>, ZenonError> {
        let factory = |chain: Arc<Chain>| -> Arc<dyn SubscribeHook> {
            SubscribeServer::new(chain) as Arc<dyn SubscribeHook>
        };
        Self::new_with_subscribe(cfg, Some(&factory))
    }

    /// Constructs a [`ZenonImpl`] with an optional per-instance [`SubscribeHook`].
    pub fn new_with_subscribe(
        cfg: ZenonConfig,
        subscribe_factory: Option<SubscribeFactory<'_>>,
    ) -> Result<Arc<Self>, ZenonError> {
        // Fail closed on the stores of Go nodes and of zenon-rs v1 BEFORE any store file is created.
        crate::zenon::legacy_db::check_data_dir(&cfg.data_dir)?;

        let store_dir = cfg.store_dir();
        let store = VersionedStore::open_redb(&store_dir, cfg.store_config)
            .map_err(ZenonError::OpenStore)?;
        for (name, dir) in &cfg.peer_dirs {
            go_mkdir_all(dir, 0o755)
                .map_err(|err| ZenonError::Other(format!("node: open {name} DB: {err}")))?;
        }
        let (genesis, params) = resolve_network(&cfg, &store)?;
        let chain = Chain::with_params(
            store,
            store_dir.display().to_string(),
            true,
            Some(genesis),
            Arc::clone(&params),
        );
        if let Err(err) = chain.init_genesis() {
            // The first failure is the one to report; stopping only releases the store.
            let _ = chain.stop();
            return Err(err.into());
        }
        Ok(Self::assemble(cfg, params, chain, subscribe_factory))
    }

    /// Wires every subsystem over an already-open `chain`.
    fn assemble(
        cfg: ZenonConfig,
        params: Arc<ProtocolParams>,
        chain: Arc<Chain>,
        subscribe_factory: Option<SubscribeFactory<'_>>,
    ) -> Arc<Self> {
        let consensus =
            ConsensusImpl::from_chain_with_params(Arc::clone(&chain), Arc::clone(&params));
        let consensus_dyn: Arc<dyn Consensus> = Arc::clone(&consensus) as Arc<dyn Consensus>;
        let consensus_verifier: Arc<dyn ConsensusVerifier> =
            Arc::clone(&consensus) as Arc<dyn ConsensusVerifier>;

        let params_for_plasma = Arc::clone(&params);
        let canonical_fn: CanonicalBasePlasmaFunc = Arc::new(move |chain_opt, block| {
            let Some(ch) = chain_opt else {
                return Err(VerifierError::Other("chain missing".into()));
            };
            canonical_base_plasma_with_params(ch, block, Arc::clone(&params_for_plasma))
                .map_err(VmExecError::into_verifier_error)
        });
        let verifier: Arc<dyn Verifier> = Arc::new(new_verifier_with_params(
            Arc::clone(&chain),
            Some(Arc::clone(&consensus_dyn)),
            canonical_fn,
            Arc::clone(&params),
        ));

        // The node's single shared VM supervisor.
        let supervisor = Arc::new(new_supervisor_with_params(
            Some(Arc::clone(&chain)),
            Some(Arc::clone(&consensus_dyn)),
            Arc::clone(&params),
        ));

        let fatal_state = FatalState::new();
        let fatal = fatal_state.handler();

        let chain_bridge: Arc<dyn ChainBridge> = Arc::new(new_chain_bridge_with_clock(
            Arc::clone(&chain),
            consensus_verifier,
            Arc::clone(&verifier),
            Arc::clone(&supervisor),
            Arc::clone(&fatal),
            tokio_now(),
        ));
        let protocol = ProtocolManager::new_with_clock_and_fatal(
            cfg.min_peers,
            zenon_chain::Genesis::chain_identifier(&*chain),
            chain_bridge,
            tokio_now(),
            Arc::clone(&fatal),
            // Next to the chain data, which the lock on it makes this node's alone, and not in a
            // temporary directory that may be in memory.
            Some(cfg.data_dir.clone()),
        );
        let broadcaster: Arc<dyn Broadcaster> = Arc::new(new_broadcaster_with_fatal(
            Arc::clone(&chain),
            Arc::clone(&protocol),
            fatal,
        ));
        let ev_printer = Arc::new(EventPrinter::new(
            Arc::clone(&chain),
            Arc::clone(&broadcaster),
        ));

        let subscribe = subscribe_factory.map(|f| {
            let s = f(Arc::clone(&chain));
            s.set_max_subscriptions(cfg.max_subscriptions);
            s
        });

        let pillar = new_pillar_with_supervisor(
            Arc::clone(&chain),
            Arc::clone(&consensus_dyn),
            Arc::clone(&broadcaster),
            Arc::clone(&supervisor),
            Arc::clone(&params),
        );

        Arc::new(Self {
            config: cfg,
            params,
            protocol,
            subscribe: RwLock::new(subscribe),
            verifier,
            supervisor,
            chain,
            pillar,
            consensus,
            ev_printer,
            broadcaster,
            fatal: fatal_state,
            tasks: Arc::new(TaskGroup::new()),
            p2p_server: RwLock::new(None),
            wallet_manager: RwLock::new(None),
            pillar_stopped: AtomicBool::new(false),
        })
    }

    /// Attaches a per-instance [`SubscribeHook`] before [`Zenon::init`], configuring its
    /// `max_subscriptions` from `self.config`.
    pub fn set_subscribe_server(&self, server: Arc<dyn SubscribeHook>) {
        server.set_max_subscriptions(self.config.max_subscriptions);
        *self.subscribe.write() = Some(server);
    }

    /// Sets the key this node produces momentums with.
    pub fn set_coin_base(&self, key_pair: Option<Arc<KeyPair>>) {
        self.pillar.set_coin_base(key_pair);
    }

    /// Attaches the owning node's P2P server for accessor queries.
    pub fn set_p2p_server(&self, server: Option<Arc<dyn P2pServer>>) {
        *self.p2p_server.write() = server;
    }

    /// Attaches the owning node's wallet manager for accessor queries.
    pub fn set_wallet_manager(&self, wallet_manager: Option<Arc<RwLock<WalletManager>>>) {
        *self.wallet_manager.write() = wallet_manager;
    }

    /// Synchronously stops subsystems and closes the store opened during [`ZenonImpl::new`]
    /// when construction of the enclosing [`crate::node::Node`] fails before `start()`.
    pub fn close_unstarted(&self) -> Result<(), ZenonError> {
        let mut errs: Vec<String> = Vec::new();
        if let Err(err) = self.ev_printer.stop() {
            errs.push(err.to_string());
        }
        if let Err(err) = self.consensus.stop() {
            errs.push(err.to_string());
        }
        if let Err(err) = self.chain.stop() {
            errs.push(err.to_string());
        }
        match ZenonError::join(errs) {
            None => Ok(()),
            Some(err) => Err(err),
        }
    }

    async fn stop_pillar_once(&self) -> Result<(), ZenonError> {
        if self.pillar_stopped.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        // The slot that runs may wait for a commit to the store, and so may all that stops later.
        self.chain.stop_merging();
        self.pillar.stop().await.map_err(ZenonError::from)
    }
}

/// Convenience constructor mirroring Go's `zenon.NewZenon`.
pub fn new_zenon(cfg: ZenonConfig) -> Result<Arc<ZenonImpl>, ZenonError> {
    ZenonImpl::new(cfg)
}

impl Zenon for ZenonImpl {
    fn init(&self) -> Result<(), ZenonError> {
        self.chain.init()?;
        self.consensus.init()?;
        self.ev_printer.init()?;
        if let Some(sub) = self.subscribe.read().clone() {
            sub.init()?;
        }
        // protocol.init() intentionally omitted (matching Go zenon/zenon.go:114).
        self.pillar.init()?;
        Ok(())
    }

    fn start(&self) -> Result<(), ZenonError> {
        let fatal = self.fatal.handler();
        self.chain
            .on_halt(move |msg, err| fatal(msg, &ProtocolError::from(err)));
        // One that is halted already tells nobody any more.
        self.chain.check_not_halted()?;
        self.chain.start()?;
        self.consensus.start()?;
        self.ev_printer.start()?;
        if let Some(sub) = self.subscribe.read().clone() {
            sub.start()?;
        }
        self.protocol.start();
        Ok(())
    }

    fn start_producer(&self) -> Result<(), ZenonError> {
        self.pillar.start().map_err(ZenonError::from)
    }

    fn stop(&self) -> BoxFuture<'_, Result<(), ZenonError>> {
        Box::pin(async move {
            let mut errs: Vec<String> = Vec::new();
            if let Err(err) = self.stop_pillar_once().await {
                errs.push(err.to_string());
            }
            let sub = self.subscribe.read().clone();
            if let Some(sub) = sub {
                if let Err(err) = sub.stop().await {
                    errs.push(err.to_string());
                }
            }
            self.protocol.stop().await;
            if let Err(err) = self.ev_printer.stop() {
                errs.push(err.to_string());
            }
            if let Err(panic) = self.tasks.cancel_and_join_all().await {
                let reason = format_panic_payload(&*panic);
                errs.push(format!("a background task panicked: {reason}"));
            }
            if let Err(err) = self.consensus.stop() {
                errs.push(err.to_string());
            }
            // Stage-5 drain barrier + store close.
            if let Err(err) = self.chain.stop() {
                errs.push(err.to_string());
            }
            match ZenonError::join(errs) {
                None => Ok(()),
                Some(err) => Err(err),
            }
        })
    }

    fn stop_producer(&self) -> BoxFuture<'_, Result<(), ZenonError>> {
        Box::pin(self.stop_pillar_once())
    }

    fn chain(&self) -> Arc<Chain> {
        Arc::clone(&self.chain)
    }

    fn consensus(&self) -> Arc<dyn Consensus> {
        Arc::clone(&self.consensus) as Arc<dyn Consensus>
    }

    fn verifier(&self) -> Option<Arc<dyn Verifier>> {
        Some(Arc::clone(&self.verifier))
    }

    fn protocol(&self) -> Option<Arc<ProtocolManager>> {
        Some(Arc::clone(&self.protocol))
    }

    fn producer(&self) -> Option<Arc<dyn PillarManager>> {
        Some(Arc::clone(&self.pillar) as Arc<dyn PillarManager>)
    }

    fn config(&self) -> Option<&ZenonConfig> {
        Some(&self.config)
    }

    fn broadcaster(&self) -> Arc<dyn Broadcaster> {
        Arc::clone(&self.broadcaster)
    }

    fn supervisor(&self) -> Arc<Supervisor> {
        Arc::clone(&self.supervisor)
    }

    fn params(&self) -> Arc<ProtocolParams> {
        Arc::clone(&self.params)
    }

    fn p2p_server(&self) -> Option<Arc<dyn P2pServer>> {
        self.p2p_server.read().clone()
    }

    fn wallet_manager(&self) -> Option<Arc<RwLock<WalletManager>>> {
        self.wallet_manager.read().clone()
    }

    fn subscribe_server(&self) -> Option<Arc<dyn SubscribeHook>> {
        self.subscribe.read().clone()
    }

    fn background_tasks(&self) -> Option<Arc<TaskGroup>> {
        Some(Arc::clone(&self.tasks))
    }

    fn fatal_state(&self) -> Option<Arc<FatalState>> {
        Some(Arc::clone(&self.fatal))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use zenon_common::fs_lock::ScratchDir;
    use zenon_common::logs::{with_logger, ChannelLogger, Level, LogRecord, LogSink};
    use zenon_common::time::RealClock;
    use zenon_store::StoreConfig;

    /// Port of Go `TestNewZenonCacheOpenFailureStopsNom` (`zenon/zenon_test.go:15-48`).
    ///
    /// v2 keeps chain, cache and consensus in one store, so the failure point is the store
    /// directory itself: a blocked `<DataDir>/nom` must fail construction with an error naming
    /// the chain database, leave the blocker untouched, and hold no lock — a second engine opens
    /// the same data directory cleanly once the blocker is removed, and the reopened store can
    /// be closed again.
    #[test]
    fn test_new_zenon_cache_open_failure_stops_nom() {
        let dir = ScratchDir::new("zenon-node-zenon-open-fail").expect("tempdir");

        // Block the store by placing a regular file where the DB expects a directory.
        fs::write(dir.path().join("nom"), b"blocker").expect("write blocker");

        let cfg = ZenonConfig {
            data_dir: dir.path().to_path_buf(),
            ..ZenonConfig::default()
        };

        let err = match new_zenon(cfg.clone()) {
            Ok(_) => panic!("expected new_zenon to fail when the store cannot be opened"),
            Err(e) => e,
        };
        assert!(
            err.to_string().contains("open chain database"),
            "expected error to mention the chain database, got: {err}"
        );
        assert_eq!(
            fs::read(dir.path().join("nom")).expect("blocker kept"),
            b"blocker"
        );

        fs::remove_file(dir.path().join("nom")).expect("remove blocker");
        let reopened = new_zenon(cfg).expect("store must open after the blocker is removed");
        reopened.close_unstarted().expect("close reopened store");
    }

    /// Port of Go `TestNewZenonConsensusOpenFailureStopsNomAndCache`
    /// (`zenon/zenon_test.go:54-82`).
    ///
    /// The consensus tables live in the same store as nom and cache: a store that is already
    /// open (locked) by a first engine must make a second construction fail with an error
    /// naming the chain database, without disturbing the first engine, and closing the first
    /// engine must release the store so it reopens cleanly.
    #[test]
    fn test_new_zenon_consensus_open_failure_stops_nom_and_cache() {
        let dir = ScratchDir::new("zenon-node-zenon-locked").expect("tempdir");
        let cfg = ZenonConfig {
            data_dir: dir.path().to_path_buf(),
            ..ZenonConfig::default()
        };

        let first = new_zenon(cfg.clone()).expect("first engine opens the store");
        let err = match new_zenon(cfg.clone()) {
            Ok(_) => panic!("expected new_zenon to fail while the store is held open"),
            Err(e) => e,
        };
        assert!(
            err.to_string().contains("open chain database"),
            "expected error to mention the chain database, got: {err}"
        );
        assert!(
            dir.path().join("nom").exists(),
            "nom directory missing after failed new_zenon"
        );

        first.close_unstarted().expect("close first engine");
        drop(first);
        let reopened = new_zenon(cfg).expect("store lock must be released after close");
        reopened.close_unstarted().expect("close reopened store");
    }

    /// Embedded genesis plus one spork stored in the spork contract at height 1.
    fn genesis_with_spork(
        spork: zenon_abi::definition::Spork,
    ) -> Option<Arc<zenon_genesis::GenesisConfig>> {
        let mut cfg = zenon_genesis::embedded_genesis().clone();
        cfg.spork_config
            .get_or_insert_with(zenon_genesis::config::SporkConfig::default)
            .sporks
            .get_or_insert_default()
            .push(Some(spork));
        Some(Arc::new(cfg))
    }

    fn spork(id: zenon_common::types::Hash, activated: bool) -> zenon_abi::definition::Spork {
        zenon_abi::definition::Spork {
            id,
            name: "future-spork".into(),
            description: "not implemented by this binary".into(),
            activated,
            enforcement_height: 1,
        }
    }

    /// Fail-closed start-up spork check (go-zenon-v1
    /// `TestStartupFailsClosedOnUnimplementedGenesisSpork`): a data directory whose stored
    /// frontier has an ACTIVE spork that this binary does not implement refuses to start. The
    /// store is first written by a binary that implements the spork (a spork can never be
    /// inserted while unimplemented), then reopened by one that does not; the same spork merely
    /// created (not activated) starts normally.
    #[test]
    fn start_fails_closed_when_an_unimplemented_spork_is_active_at_the_frontier() {
        let unknown = zenon_common::types::Hash([0xfe; 32]);
        assert!(!ProtocolParams::default().is_spork_implemented(&unknown));
        let mut upgraded = ProtocolParams::default();
        upgraded.implemented_sporks.insert(unknown);
        let upgraded = Arc::new(upgraded);
        for activated in [true, false] {
            let dir = ScratchDir::new("zenon-node-unimplemented-spork").expect("tempdir");
            let cfg = ZenonConfig {
                data_dir: dir.path().to_path_buf(),
                genesis_config: genesis_with_spork(spork(unknown, activated)),
                ..ZenonConfig::default()
            };
            let writer = new_zenon(ZenonConfig {
                params: Some(Arc::clone(&upgraded)),
                ..cfg.clone()
            })
            .expect("a binary implementing the spork writes the store");
            Zenon::init(&*writer).expect("the implementing binary starts");
            writer.close_unstarted().expect("close store");
            drop(writer);

            let refused = format!(
                "node: detected unimplemented spork(s) pre-activated in genesis: \
                 {unknown}(height=1)"
            );
            if activated {
                let err = new_zenon(cfg.clone()).err().expect("must refuse the start");
                assert_eq!(err.to_string(), refused);
                // Also without the genesis file, from the stored spork alone.
                let err = new_zenon(ZenonConfig {
                    genesis_config: None,
                    ..cfg.clone()
                });
                let err = err.err().expect("must refuse");
                assert_eq!(err.to_string(), refused);
                // Such a network is refused like any wrong genesis, with exit code 1.
                assert!(!crate::node::NodeError::Zenon(err).is_fatal_state());

                // A new database is refused before anything is written to it.
                let fresh = ScratchDir::new("zenon-node-unimplemented-spork").expect("tempdir");
                let err = new_zenon(ZenonConfig {
                    data_dir: fresh.path().to_path_buf(),
                    ..cfg
                });
                assert_eq!(err.err().expect("must refuse").to_string(), refused);
                let store =
                    VersionedStore::open_redb(&fresh.path().join("nom"), StoreConfig::default())
                        .expect("open");
                assert_eq!(store.frontier_view().frontier().height, 0);
                assert_eq!(
                    store
                        .get_metadata(zenon_chain::SPORK_ADDRESS_METADATA_KEY)
                        .expect("read"),
                    None
                );
            } else {
                let z = new_zenon(cfg).expect("an inactive unknown spork does not block");
                Zenon::init(&*z).expect("init");
                z.close_unstarted().expect("close store");
            }
        }
    }

    /// Opening the database checks its genesis; what only `Chain::init` finds, such as params for
    /// another spork address, has to stop the node as well.
    #[test]
    fn init_returns_the_error_of_the_chain() {
        let dir = ScratchDir::new("zenon-node-init-error").expect("tempdir");
        let other = zenon_common::types::Address::default();
        let z = new_zenon(ZenonConfig {
            data_dir: dir.path().to_path_buf(),
            params: Some(Arc::new(
                ProtocolParams::default().with_spork_address(Some(other)),
            )),
            ..ZenonConfig::default()
        })
        .expect("open");
        let err = Zenon::init(&*z).expect_err("must refuse");
        assert!(
            matches!(
                err,
                ZenonError::Chain(zenon_chain::ChainError::SporkAddressMismatch(_))
            ),
            "{err}"
        );
        z.close_unstarted().expect("close store");
    }

    /// `start` leaves the pillar to `start_producer`, for the node to call when its RPC is open.
    #[tokio::test]
    async fn the_pillar_is_started_on_its_own() {
        #[derive(Default)]
        struct Pillar(Mutex<Vec<String>>);
        impl LogSink for Pillar {
            fn on_record(&self, record: &LogRecord) {
                if record.target == targets::PILLAR {
                    self.0.lock().push(record.message.clone());
                }
            }
        }

        let dir = ScratchDir::new("zenon-node-pillar-start").expect("tempdir");
        let z = new_zenon(ZenonConfig {
            data_dir: dir.path().to_path_buf(),
            ..ZenonConfig::default()
        })
        .expect("open");
        Zenon::init(&*z).expect("init");
        let said = Arc::new(Pillar::default());
        let sink = Arc::clone(&said) as Arc<dyn LogSink>;
        let logger = ChannelLogger::with_sink(Level::INFO, Arc::new(RealClock), sink);
        with_logger(Arc::clone(&logger), || {
            Zenon::start(&*z).expect("start");
            logger.flush();
            assert_eq!(*said.0.lock(), [""; 0]);
            z.start_producer().expect("start the pillar");
            logger.flush();
            assert_eq!(said.0.lock().last().unwrap(), "started");
        });
        Zenon::stop(&*z).await.expect("stop");
    }

    /// A stop that waits for an import does not wait for the merge that the import may wait for.
    #[tokio::test]
    async fn a_stop_ends_the_merges_of_the_store_first() {
        let dir = ScratchDir::new("zenon-node-stop-merge").expect("tempdir");
        let z = new_zenon(ZenonConfig {
            data_dir: dir.path().to_path_buf(),
            ..ZenonConfig::default()
        })
        .expect("open");
        Zenon::init(&*z).expect("init");
        z.chain().drain_storage().expect("store the genesis");
        let write_once = z.chain().momentum_pool().write_once();
        write_once.hold_a_merge(0);
        z.stop_producer().await.expect("stop the pillar");
        write_once.wait_for_the_merge();
        Zenon::stop(&*z).await.expect("stop");
    }

    /// Whoever halts the chain of a running node stops the node. A chain that was halted before the
    /// start has nobody to tell, so the start fails.
    #[tokio::test]
    async fn a_halted_chain_stops_the_node_or_its_start() {
        for before_start in [true, false] {
            let dir = ScratchDir::new("zenon-node-halted-chain").expect("tempdir");
            let z = new_zenon(ZenonConfig {
                data_dir: dir.path().to_path_buf(),
                ..ZenonConfig::default()
            })
            .expect("open");
            Zenon::init(&*z).expect("init");
            let halt = || {
                let chain = z.chain();
                let lost = zenon_chain::ChainError::Other("half a rollback".into());
                let err = chain.halt(&chain.acquire_insert("an import"), &lost);
                err.to_string()
            };
            if before_start {
                let why = halt();
                let err = Zenon::start(&*z).expect_err("must not start");
                assert_eq!(err.to_string(), why);
                assert_eq!(z.fatal_error(), None);
                assert!(!z.fatal.halted().is_cancelled());
            } else {
                Zenon::start(&*z).expect("start");
                let why = halt();
                assert_eq!(
                    z.fatal_error().unwrap(),
                    format!("the chain is in an unknown state, can't continue: {why}")
                );
                assert!(z.fatal.halted().is_cancelled());
            }
            Zenon::stop(&*z).await.expect("stop");
        }
    }

    // The first failure is recorded and halts the node; the handler returns.
    #[test]
    fn fatal_handler_records_first_failure_and_halts() {
        let state = FatalState::new();
        let handler = state.handler();
        let halted = state.halted();
        assert!(!halted.is_cancelled());
        assert_eq!(state.error(), None);

        let first = ProtocolError::Wire {
            code: zenon_protocol::protocol::ErrCode::Decode,
            detail: "first".into(),
        };
        handler("canonical state uncertain", &first);
        assert!(halted.is_cancelled(), "a fatal failure halts the node");
        let recorded = state.error().expect("the failure is recorded");
        assert!(
            recorded.starts_with("canonical state uncertain: "),
            "{recorded}"
        );
        assert!(recorded.contains("first"), "{recorded}");

        let second = ProtocolError::Wire {
            code: zenon_protocol::protocol::ErrCode::Decode,
            detail: "second".into(),
        };
        handler("later failure", &second);
        assert_eq!(
            state.error().as_deref(),
            Some(recorded.as_str()),
            "first failure wins"
        );
    }

    /// Whatever happens to the log, the node halts. Its last line is there at every level, and once.
    #[test]
    fn a_fatal_failure_is_recorded_before_it_is_logged() {
        struct Seen(Arc<FatalState>, Mutex<Vec<bool>>);
        impl LogSink for Seen {
            fn on_record(&self, _: &LogRecord) {
                self.1.lock().push(self.0.halted().is_cancelled());
            }
        }
        let state = FatalState::new();
        let seen = Arc::new(Seen(Arc::clone(&state), Mutex::default()));
        let sink = Arc::clone(&seen);
        let logger = ChannelLogger::with_sink(Level::CRIT, Arc::new(RealClock), sink);
        with_logger(logger, || {
            let err = ProtocolError::Wire {
                code: zenon_protocol::protocol::ErrCode::Decode,
                detail: "first".into(),
            };
            state.handler()("fatal", &err);
            assert_eq!(*seen.1.lock(), [true]);
            state.handler()("later", &err);
        });
        assert_eq!(*seen.1.lock(), [true]);
    }
}
