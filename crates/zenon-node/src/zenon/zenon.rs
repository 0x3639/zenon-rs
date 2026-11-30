//! Core Zenon orchestrator implementation (`zenon/zenon.go`).
//!
//! Strict startup order (`PORTING.md` §5.2):
//! `chain -> consensus -> evPrinter -> subscribe -> pillar -> protocol` (`protocol` LAST).
//!
//! Strict shutdown order (`PORTING.md` §5.2):
//! `protocol` (FIRST) `-> pillar -> subscribe -> evPrinter -> consensus -> chain -> db.close()`.

use std::sync::Arc;

use parking_lot::RwLock;
use zenon_chain::cache::storage::{new_cache_db_manager, CacheManager};
use zenon_chain::{new_chain_with_params, Chain, ChainDb};
use zenon_common::db::{FjallDb, Manager as DbManager};
use zenon_common::params::ProtocolParams;
use zenon_consensus::{new_consensus_with_params, Consensus, ConsensusVerifier};
use zenon_p2p::Server as P2pServer;
use zenon_pillar::{new_pillar_with_params, Manager as PillarManager};
use zenon_protocol::{
    new_broadcaster_with_fatal, new_chain_bridge_with_clock, process_exit_fatal_handler, tokio_now,
    Broadcaster, ChainBridge, ProtocolManager,
};
use zenon_vm::verifier::{
    new_verifier_with_params, CanonicalBasePlasmaFunc, Verifier, VerifierError,
};
use zenon_vm::{
    canonical_base_plasma_with_params, new_supervisor_with_params, Supervisor, VmExecError,
};
use zenon_wallet::Manager as WalletManager;

use crate::rpc::api::subscribe::SubscribeServer;
use crate::zenon::config::ZenonConfig;
use crate::zenon::interfaces::{BoxFuture, SubscribeHook, Zenon, ZenonError};
use crate::zenon::printer::EventPrinter;

/// Concrete [`Zenon`] node orchestrator (`zenon.zenon`).
pub struct ZenonImpl {
    config: ZenonConfig,
    params: Arc<ProtocolParams>,

    protocol: Arc<ProtocolManager>,
    subscribe: RwLock<Option<Arc<dyn SubscribeHook>>>,
    verifier: Arc<dyn Verifier>,
    supervisor: Arc<Supervisor>,
    chain: Arc<dyn Chain>,
    pillar: Arc<dyn PillarManager>,
    consensus: Arc<dyn Consensus>,
    ev_printer: Arc<EventPrinter>,
    broadcaster: Arc<dyn Broadcaster>,
    level_db: Arc<FjallDb>,

    p2p_server: RwLock<Option<Arc<dyn P2pServer>>>,
    wallet_manager: RwLock<Option<Arc<RwLock<WalletManager>>>>,
}

/// Factory closure creating a per-instance [`SubscribeHook`] bound to the node's chain.
pub type SubscribeFactory<'a> = &'a dyn Fn(Arc<dyn Chain>) -> Arc<dyn SubscribeHook>;

impl ZenonImpl {
    /// Constructs a [`ZenonImpl`] from `cfg` without starting any subsystem (`zenon.NewZenon`),
    /// wiring a per-instance [`SubscribeServer`] configured with `cfg.max_subscriptions`
    /// (eliminating Go's global subscribe singleton, `PORTING.md` §5.3).
    ///
    /// Opens the chain (`nom`), cache (`cache`), and consensus (`consensus`) databases in order;
    /// if a later open fails, every earlier database is closed before returning the error.
    pub fn new(cfg: ZenonConfig) -> Result<Arc<Self>, ZenonError> {
        let factory = |chain: Arc<dyn Chain>| -> Arc<dyn SubscribeHook> {
            SubscribeServer::new(chain) as Arc<dyn SubscribeHook>
        };
        Self::new_with_subscribe(cfg, Some(&factory))
    }

    /// Constructs a [`ZenonImpl`] with an optional per-instance [`SubscribeHook`]
    /// (eliminating Go's global subscribe singleton, `PORTING.md` §5.3).
    pub fn new_with_subscribe(
        cfg: ZenonConfig,
        subscribe_factory: Option<SubscribeFactory<'_>>,
    ) -> Result<Arc<Self>, ZenonError> {
        // Thread genesis spork_address into per-instance ProtocolParams when not overridden.
        let mut params = (*cfg.params).clone();
        if params.spork_address.is_none() {
            if let Some(ref genesis) = cfg.genesis_config {
                params.spork_address = genesis.get_spork_address();
            }
        }
        let params = Arc::new(params);

        // Fail closed on go-zenon LevelDB stores BEFORE any fjall file is created.
        crate::zenon::legacy_db::check_data_dir(&cfg.data_dir)?;

        // Open the chain ledger database.
        let chain_manager = cfg.new_db_manager("nom").map_err(ZenonError::OpenChainDb)?;

        // Open the cache database.
        let cache_manager = match new_cache_db_manager(&cfg.data_dir) {
            Ok(cm) => cm,
            Err(err) => {
                let _ = chain_manager.stop();
                return Err(ZenonError::OpenCacheDb(err));
            }
        };

        let chain: Arc<dyn Chain> = new_chain_with_params(
            ChainDb::from_ldb(Arc::clone(&chain_manager)),
            Arc::clone(&cache_manager) as Arc<dyn CacheManager>,
            cfg.genesis_config.clone(),
            Arc::clone(&params),
        );

        // Open the consensus election database.
        let (cons_db, level_db) = match cfg.new_level_db("consensus") {
            Ok(pair) => pair,
            Err(err) => {
                let _ = chain_manager.stop();
                let _ = cache_manager.stop();
                return Err(ZenonError::OpenConsensusDb(err));
            }
        };

        let consensus_impl =
            new_consensus_with_params(cons_db, Arc::clone(&chain), Arc::clone(&params), false);
        let consensus: Arc<dyn Consensus> = Arc::clone(&consensus_impl) as Arc<dyn Consensus>;
        let consensus_verifier: Arc<dyn ConsensusVerifier> = consensus_impl;

        let params_for_plasma = Arc::clone(&params);
        let canonical_fn: CanonicalBasePlasmaFunc = Arc::new(move |chain_opt, block| {
            let Some(ch) = chain_opt else {
                return Err(VerifierError::Other("chain missing".into()));
            };
            canonical_base_plasma_with_params(ch, block, Arc::clone(&params_for_plasma)).map_err(
                |err| match err {
                    VmExecError::Verifier(v) => v,
                    other => VerifierError::Other(other.to_string()),
                },
            )
        });

        let verifier: Arc<dyn Verifier> = Arc::new(new_verifier_with_params(
            Arc::clone(&chain),
            Some(Arc::clone(&consensus)),
            canonical_fn,
            Arc::clone(&params),
        ));
        let supervisor = Arc::new(new_supervisor_with_params(
            Some(Arc::clone(&chain)),
            Some(Arc::clone(&consensus)),
            Arc::clone(&params),
        ));

        let fatal = cfg
            .fatal_handler
            .clone()
            .unwrap_or_else(process_exit_fatal_handler);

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
            chain.chain_identifier(),
            chain_bridge,
            tokio_now(),
            Arc::clone(&fatal),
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

        let pillar: Arc<dyn PillarManager> = new_pillar_with_params(
            Arc::clone(&chain),
            Arc::clone(&consensus),
            Arc::clone(&broadcaster),
            Arc::clone(&params),
        );
        if let Some(ref kp) = cfg.producing_key_pair {
            pillar.set_coin_base(Some(Arc::clone(kp)));
        }

        Ok(Arc::new(Self {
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
            level_db,
            p2p_server: RwLock::new(None),
            wallet_manager: RwLock::new(None),
        }))
    }

    /// Attaches a per-instance [`SubscribeHook`] before [`Zenon::init`], configuring its
    /// `max_subscriptions` from `self.config`.
    pub fn set_subscribe_server(&self, server: Arc<dyn SubscribeHook>) {
        server.set_max_subscriptions(self.config.max_subscriptions);
        *self.subscribe.write() = Some(server);
    }

    /// Attaches the owning node's P2P server for accessor queries.
    pub fn set_p2p_server(&self, server: Option<Arc<dyn P2pServer>>) {
        *self.p2p_server.write() = server;
    }

    /// Attaches the owning node's wallet manager for accessor queries.
    pub fn set_wallet_manager(&self, wallet_manager: Option<Arc<RwLock<WalletManager>>>) {
        *self.wallet_manager.write() = wallet_manager;
    }

    /// Synchronously closes databases opened during [`ZenonImpl::new`] when construction of the
    /// enclosing [`crate::node::Node`] fails before `start()` is ever called.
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
        if let Err(err) = self.level_db.close() {
            errs.push(err.to_string());
        }
        if errs.is_empty() {
            Ok(())
        } else {
            Err(ZenonError::Other(errs.join("; ")))
        }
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
        // Strict startup order (PORTING.md §5.2):
        // chain -> consensus -> evPrinter -> subscribe -> pillar -> protocol (LAST)
        self.chain.start()?;
        self.consensus.start()?;
        self.ev_printer.start()?;
        if let Some(sub) = self.subscribe.read().clone() {
            sub.start()?;
        }
        self.pillar.start()?;
        self.protocol.start();
        Ok(())
    }

    fn stop(&self) -> BoxFuture<'_, Result<(), ZenonError>> {
        Box::pin(async move {
            // Strict reverse stop order (PORTING.md §5.2):
            // protocol (FIRST) -> pillar -> subscribe -> evPrinter -> consensus -> chain -> db.close()
            self.protocol.stop().await;

            let mut errs: Vec<String> = Vec::new();
            if let Err(err) = self.pillar.stop().await {
                errs.push(err.to_string());
            }
            let sub = self.subscribe.read().clone();
            if let Some(sub) = sub {
                if let Err(err) = sub.stop().await {
                    errs.push(err.to_string());
                }
            }
            if let Err(err) = self.ev_printer.stop() {
                errs.push(err.to_string());
            }
            if let Err(err) = self.consensus.stop() {
                errs.push(err.to_string());
            }
            if let Err(err) = self.chain.stop() {
                errs.push(err.to_string());
            }
            if let Err(err) = self.level_db.close() {
                errs.push(err.to_string());
            }

            match errs.len() {
                0 => Ok(()),
                1 => Err(ZenonError::Other(errs.remove(0))),
                _ => Err(ZenonError::Multiple(errs)),
            }
        })
    }

    fn chain(&self) -> Arc<dyn Chain> {
        Arc::clone(&self.chain)
    }

    fn consensus(&self) -> Arc<dyn Consensus> {
        Arc::clone(&self.consensus)
    }

    fn verifier(&self) -> Option<Arc<dyn Verifier>> {
        Some(Arc::clone(&self.verifier))
    }

    fn protocol(&self) -> Option<Arc<ProtocolManager>> {
        Some(Arc::clone(&self.protocol))
    }

    fn producer(&self) -> Option<Arc<dyn PillarManager>> {
        Some(Arc::clone(&self.pillar))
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    /// Port of Go `TestNewZenonCacheOpenFailureStopsNom` (`zenon/zenon_test.go:15-48`).
    #[test]
    fn test_new_zenon_cache_open_failure_stops_nom() {
        let dir = TempDir::new().expect("tempdir");

        // Block the cache DB by placing a regular file where the DB expects a directory.
        fs::write(dir.path().join("cache"), b"blocker").expect("write blocker");

        let cfg = ZenonConfig {
            data_dir: dir.path().to_path_buf(),
            genesis_config: None,
            ..ZenonConfig::default()
        };

        let err = match new_zenon(cfg.clone()) {
            Ok(_) => panic!("expected new_zenon to fail when cache DB cannot be opened"),
            Err(e) => e,
        };
        assert!(
            err.to_string().contains("cache"),
            "expected error to mention cache, got: {err}"
        );

        // The nom directory must exist AND its lock must have been released by the cleanup path,
        // verified directly by reopening nom cleanly.
        assert!(
            dir.path().join("nom").exists(),
            "nom directory missing after failed new_zenon"
        );
        let reopened = cfg
            .new_db_manager("nom")
            .expect("nom DB lock must be released after failed new_zenon");
        reopened.stop().expect("stop reopened nom DB");
    }

    /// Port of Go `TestNewZenonConsensusOpenFailureStopsNomAndCache` (`zenon/zenon_test.go:54-82`).
    #[test]
    fn test_new_zenon_consensus_open_failure_stops_nom_and_cache() {
        let dir = TempDir::new().expect("tempdir");

        // Block the consensus DB by placing a regular file where the DB expects a directory.
        fs::write(dir.path().join("consensus"), b"blocker").expect("write blocker");

        let cfg = ZenonConfig {
            data_dir: dir.path().to_path_buf(),
            genesis_config: None,
            ..ZenonConfig::default()
        };

        let err = match new_zenon(cfg.clone()) {
            Ok(_) => panic!("expected new_zenon to fail when consensus DB cannot be opened"),
            Err(e) => e,
        };
        assert!(
            err.to_string().contains("consensus"),
            "expected error to mention consensus, got: {err}"
        );

        // Both nom and cache directories exist AND both DB locks were released cleanly.
        for sub in ["nom", "cache"] {
            assert!(
                dir.path().join(sub).exists(),
                "{sub} directory missing after failed new_zenon"
            );
        }
        let reopened_nom = cfg
            .new_db_manager("nom")
            .expect("nom DB lock must be released after consensus open failure");
        reopened_nom.stop().expect("stop reopened nom DB");
        let reopened_cache = new_cache_db_manager(dir.path())
            .expect("cache DB lock must be released after consensus open failure");
        reopened_cache.stop().expect("stop reopened cache DB");
    }
}
