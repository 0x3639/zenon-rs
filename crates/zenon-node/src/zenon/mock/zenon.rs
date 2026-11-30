//! Self-contained mock Zenon node test harness (`zenon/mock/zenon.go`).
//!
//! Eliminates all Go process-global mutations (`common.Clock`, `consensus.EpochDuration`,
//! `common.*Logger` global handlers, `types.SporkAddress`, `types.*Spork`) by threading
//! per-instance `Arc<ProtocolParams>`, a frontier-derived [`ChainFrontierClock`], and a
//! dedicated per-instance `tracing::Dispatch` bound to the mock's own Tokio runtime
//! (`PORTING.md` §5.3).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, SystemTime};

use num_bigint::BigInt;
use parking_lot::{Mutex, RwLock};
use tracing::field::{Field, Visit};
use tracing::{Dispatch, Event, Id, Metadata, Subscriber};
use zenon_chain::cache::storage::{new_cache_db_manager, CacheManager};
use zenon_chain::{new_chain_with_params, Chain, ChainDb, ChainError};
use zenon_common::db::{debug_patch, new_leveldb_manager, new_mem_db};
use zenon_common::errors::{expect_amount, expect_string, fail_if_err, Expecter};
use zenon_common::logs::{log15_level_str, targets, SaveLogs};
use zenon_common::params::ProtocolParams;
use zenon_common::time::{unix_secs_to_system_time, Clock};
use zenon_common::types::{is_embedded_address, AccountHeader, Address, Hash, ZenonTokenStandard};
use zenon_consensus::{new_consensus_with_params, Consensus, ProducerEvent};
use zenon_genesis::mock as g;
use zenon_genesis::{new_genesis_with_params, GenesisConfig};
use zenon_nom::{
    AccountBlock, AccountBlockTransaction, DetailedMomentum, MomentumTransaction,
    BLOCK_TYPE_CONTRACT_RECEIVE, BLOCK_TYPE_USER_RECEIVE, BLOCK_TYPE_USER_SEND,
};
use zenon_pillar::{new_pillar_with_params, Manager as PillarManager};
use zenon_protocol::{Broadcaster, ProtocolManager, SyncInfo, SyncState};
use zenon_vm::verifier::Verifier;
use zenon_vm::{new_supervisor_with_params, SignFunc, Supervisor, VmError};

use crate::rpc::api::subscribe::SubscribeServer;
use crate::zenon::config::ZenonConfig;
use crate::zenon::interfaces::{BoxFuture, SubscribeHook, Zenon, ZenonError};
use crate::zenon::mock::interfaces::MockZenon;

/// Sentinel telling `insert_send_block` / `insert_receive_block` to skip VM-changes diffing
/// (`mock.SkipVmChanges`).
pub const SKIP_VM_CHANGES: &str = "PASS-VM-CHANGES";

/// Expected VM-changes string for a block touching neither storage nor any balance
/// (`mock.NoVmChanges`).
pub const NO_VM_CHANGES: &str = "\nstorage\nbalance";

thread_local! {
    static MOCK_RUNTIME_DISPATCH_GUARD: RefCell<Option<tracing::dispatcher::DefaultGuard>> =
        const { RefCell::new(None) };
}

/// Deterministic clock derived from a mock chain's frontier momentum timestamp
/// (`mock.mockClock`).
///
/// Advances only as momentums are committed and retains the last observed timestamp if the
/// chain database has already been stopped.
#[derive(Debug)]
pub struct ChainFrontierClock {
    chain: RwLock<Option<Weak<dyn Chain>>>,
    last_time: Mutex<SystemTime>,
}

impl ChainFrontierClock {
    /// Creates a new frontier clock initialized to `initial_unix` seconds.
    pub fn new(initial_unix: i64) -> Self {
        Self {
            chain: RwLock::new(None),
            last_time: Mutex::new(unix_secs_to_system_time(initial_unix)),
        }
    }

    /// Binds this clock to `chain` via a weak reference (breaking any `Arc` cycle).
    pub fn set_chain(&self, chain: Weak<dyn Chain>) {
        *self.chain.write() = Some(chain);
    }
}

impl Clock for ChainFrontierClock {
    fn now(&self) -> SystemTime {
        let maybe_chain = self.chain.read().as_ref().and_then(Weak::upgrade);
        if let Some(chain) = maybe_chain {
            if let Some(store) = chain.get_frontier_momentum_store() {
                if let Ok(Some(momentum)) = store.get_frontier_momentum() {
                    let t = momentum.timestamp_time();
                    *self.last_time.lock() = t;
                    return t;
                }
            }
        }
        *self.last_time.lock()
    }
}

type TargetSaverList = Vec<(Option<&'static str>, SaveLogs)>;

/// Per-instance `tracing::Subscriber` fanning events out to dynamically attached [`SaveLogs`]
/// buffers AND capturing `"generated embedded-block"` pillar records for
/// [`MockZenon::call_contract`], without requiring `tracing-subscriber` or global mutation.
#[derive(Clone)]
struct MockTracingSubscriber {
    next_span_id: Arc<AtomicU64>,
    savers: Arc<RwLock<TargetSaverList>>,
    producer_results: Arc<Mutex<HashMap<Hash, String>>>,
}

impl MockTracingSubscriber {
    fn new() -> Self {
        Self {
            next_span_id: Arc::new(AtomicU64::new(1)),
            savers: Arc::new(RwLock::new(Vec::new())),
            producer_results: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn add_saver(&self, target: &'static str, saver: SaveLogs) {
        self.savers.write().push((Some(target), saver));
    }
}

#[derive(Default)]
struct EventFieldCollector {
    message: Option<String>,
    fields: Vec<(String, String)>,
}

impl Visit for EventFieldCollector {
    fn record_i64(&mut self, field: &Field, value: i64) {
        self.fields
            .push((field.name().to_string(), value.to_string()));
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.fields
            .push((field.name().to_string(), value.to_string()));
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.fields
            .push((field.name().to_string(), value.to_string()));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message = Some(value.to_string());
        } else {
            self.fields
                .push((field.name().to_string(), value.to_string()));
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        let s = format!("{value:?}");
        if field.name() == "message" {
            self.message = Some(s);
        } else {
            self.fields.push((field.name().to_string(), s));
        }
    }
}

impl Subscriber for MockTracingSubscriber {
    fn enabled(&self, _metadata: &Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> Id {
        Id::from_u64(self.next_span_id.fetch_add(1, Ordering::Relaxed))
    }

    fn record(&self, _span: &Id, _values: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _span: &Id, _follows: &Id) {}

    fn event(&self, event: &Event<'_>) {
        let target = event.metadata().target();
        let mut collector = EventFieldCollector::default();
        event.record(&mut collector);
        let msg = collector.message.as_deref().unwrap_or_default();

        if target == targets::PILLAR && msg == "generated embedded-block" {
            let send_hash = collector
                .fields
                .iter()
                .find(|(k, _)| k == "send_block_hash")
                .map(|(_, v)| v.as_str());
            let ret_err = collector
                .fields
                .iter()
                .find(|(k, _)| k == "returned_error")
                .map(|(_, v)| v.as_str());
            if let Some(hash_str) = send_hash {
                if let Ok(hash) = hash_str.parse::<Hash>() {
                    let err_str = match ret_err {
                        None | Some("None") => String::new(),
                        Some(other) => other.to_string(),
                    };
                    self.producer_results.lock().entry(hash).or_insert(err_str);
                }
            }
        }

        let savers = self.savers.read().clone();
        if !savers.is_empty() {
            let lvl = log15_level_str(*event.metadata().level());
            let field_refs: Vec<(&str, &str)> = collector
                .fields
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            for (prefix, saver) in &savers {
                let matches = match prefix {
                    None => true,
                    Some(p) => target == *p || target.starts_with(&format!("{p}::")),
                };
                if matches {
                    saver.record(lvl, msg, &field_refs);
                }
            }
        }
    }

    fn enter(&self, _span: &Id) {}

    fn exit(&self, _span: &Id) {}
}

fn sign_func_for(address: Address) -> Box<SignFunc> {
    for kp in g::ALL_KEY_PAIRS.iter() {
        if kp.address == address {
            let kp = kp.clone();
            return Box::new(move |msg: &[u8]| {
                let sig = kp.sign(msg);
                Ok((sig.to_vec(), kp.address, kp.public.to_vec()))
            });
        }
    }
    panic!("Can't get sign func for {address}");
}

static MOCK_TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Minimal RAII temp directory for [`MockZenonImpl`] that requires no `[dev-dependencies]`
/// crate (so `zenon_node::mock` compiles cleanly in library builds and integration tests).
struct MockTempDir {
    path: PathBuf,
}

impl MockTempDir {
    fn new(tag: &str) -> Self {
        let pid = std::process::id();
        let seq = MOCK_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let salt: u64 = rand::random();
        let path = std::env::temp_dir().join(format!("zenon-mock-{tag}-{pid}-{seq}-{salt:016x}"));
        fs::create_dir_all(&path).expect("create mock temp directory");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for MockTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Self-contained mock Zenon node (`mock.mockZenon`).
pub struct MockZenonImpl {
    _chain_dir: MockTempDir,
    _cache_dir: MockTempDir,
    clock: Arc<ChainFrontierClock>,
    params: Arc<ProtocolParams>,
    dispatch: Dispatch,
    tracing_layer: MockTracingSubscriber,
    runtime: Mutex<Option<tokio::runtime::Runtime>>,

    chain: Arc<dyn Chain>,
    consensus: Arc<dyn Consensus>,
    supervisor: Arc<Supervisor>,
    pillars: RwLock<Vec<Arc<dyn PillarManager>>>,
    subscribe: RwLock<Option<Arc<dyn SubscribeHook>>>,

    /// Tracked `call_contract` send block hashes so `create_account_block` captures the
    /// exact `Display` string of any contract error before inserting the receive block.
    tracked_contract_calls: Mutex<HashSet<Hash>>,
    /// Exact contract error strings keyed by send block hash (`""` means success / `nil`).
    contract_results: Arc<Mutex<HashMap<Hash, String>>>,

    /// Self-weak reference breaking `MockZenonImpl -> PillarManager -> Broadcaster` `Arc` cycles.
    self_weak: Weak<Self>,
    /// Leaf lock for test-only fault injection (`hold_inserts_for`).
    pub(crate) fail_insert_for: Mutex<Option<Address>>,
    stopped: Mutex<bool>,
}

impl MockZenonImpl {
    /// Builds and starts a mock node using `g::EMBEDDED_GENESIS` and default Alphanet
    /// [`ProtocolParams`] (`mock.NewMockZenon`).
    pub fn new() -> Arc<Self> {
        Self::new_with_genesis_and_params(&g::EMBEDDED_GENESIS, ProtocolParams::alphanet())
    }

    /// Builds and starts a mock node with a custom consensus epoch duration
    /// (`mock.NewMockZenonWithCustomEpochDuration`), isolated per instance without mutating
    /// any process global.
    pub fn with_custom_epoch_duration(epoch_duration: Duration) -> Arc<Self> {
        let mut params = ProtocolParams::alphanet();
        params.epoch_duration = epoch_duration;
        Self::new_with_genesis_and_params(&g::EMBEDDED_GENESIS, params)
    }

    /// Builds and starts a mock node with custom [`ProtocolParams`].
    pub fn with_params(params: ProtocolParams) -> Arc<Self> {
        Self::new_with_genesis_and_params(&g::EMBEDDED_GENESIS, params)
    }

    /// Builds and starts a mock node with a custom [`GenesisConfig`] and [`ProtocolParams`].
    pub fn new_with_genesis_and_params(
        genesis_cfg: &GenesisConfig,
        mut params: ProtocolParams,
    ) -> Arc<Self> {
        let chain_dir = MockTempDir::new("chain");
        let cache_dir = MockTempDir::new("cache");

        let clock = Arc::new(ChainFrontierClock::new(genesis_cfg.genesis_timestamp_sec));
        params.clock = Arc::clone(&clock) as Arc<dyn Clock>;
        if params.spork_address.is_none() {
            params.spork_address = genesis_cfg.spork_address;
        }
        let params = Arc::new(params);

        let tracing_layer = MockTracingSubscriber::new();
        let contract_results = Arc::clone(&tracing_layer.producer_results);
        let dispatch = Dispatch::new(tracing_layer.clone());

        let dispatch_for_threads = dispatch.clone();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .max_blocking_threads(4)
            .enable_time()
            .on_thread_start(move || {
                let guard = tracing::dispatcher::set_default(&dispatch_for_threads);
                MOCK_RUNTIME_DISPATCH_GUARD.with(|cell| {
                    *cell.borrow_mut() = Some(guard);
                });
            })
            .on_thread_stop(|| {
                MOCK_RUNTIME_DISPATCH_GUARD.with(|cell| {
                    *cell.borrow_mut() = None;
                });
            })
            .build()
            .expect("build mock zenon tokio runtime");

        let chain_manager = new_leveldb_manager(chain_dir.path()).expect("open mock chain DB");
        let cache_manager = new_cache_db_manager(cache_dir.path()).expect("open mock cache DB");

        let genesis = new_genesis_with_params(genesis_cfg, Arc::clone(&params));
        let chain: Arc<dyn Chain> = new_chain_with_params(
            ChainDb::from_ldb(chain_manager),
            cache_manager as Arc<dyn CacheManager>,
            Some(genesis),
            Arc::clone(&params),
        );
        clock.set_chain(Arc::downgrade(&chain));

        let consensus: Arc<dyn Consensus> =
            new_consensus_with_params(new_mem_db(), Arc::clone(&chain), Arc::clone(&params), true);
        let supervisor = Arc::new(new_supervisor_with_params(
            Some(Arc::clone(&chain)),
            Some(Arc::clone(&consensus)),
            Arc::clone(&params),
        ));

        let mock = Arc::new_cyclic(|weak| Self {
            _chain_dir: chain_dir,
            _cache_dir: cache_dir,
            clock,
            params: Arc::clone(&params),
            dispatch,
            tracing_layer,
            runtime: Mutex::new(Some(runtime)),
            chain: Arc::clone(&chain),
            consensus: Arc::clone(&consensus),
            supervisor,
            pillars: RwLock::new(Vec::new()),
            subscribe: RwLock::new(Some(
                SubscribeServer::new(Arc::clone(&chain)) as Arc<dyn SubscribeHook>
            )),
            tracked_contract_calls: Mutex::new(HashSet::new()),
            contract_results,
            self_weak: weak.clone(),
            fail_insert_for: Mutex::new(None),
            stopped: Mutex::new(false),
        });

        let broadcaster: Arc<dyn Broadcaster> =
            Arc::new(WeakMockBroadcaster(mock.self_weak.clone()));
        let mut pillars: Vec<Arc<dyn PillarManager>> = Vec::with_capacity(g::PILLAR_KEYS.len());
        for key in g::PILLAR_KEYS.iter() {
            let p = new_pillar_with_params(
                Arc::clone(&chain),
                Arc::clone(&consensus),
                Arc::clone(&broadcaster),
                Arc::clone(&params),
            );
            p.set_coin_base(Some(Arc::new(key.clone())));
            pillars.push(p);
        }
        *mock.pillars.write() = pillars;

        fail_if_err(mock.init());
        fail_if_err(mock.start());

        mock
    }

    /// Attaches a per-instance [`SubscribeHook`] to this mock node.
    pub fn set_subscribe_server(&self, server: Arc<dyn SubscribeHook>) {
        *self.subscribe.write() = Some(server);
    }

    /// Returns the mock's frontier-derived [`ChainFrontierClock`].
    pub fn clock(&self) -> Arc<ChainFrontierClock> {
        Arc::clone(&self.clock)
    }

    /// Runs a future on the mock's dedicated isolated runtime without panicking even if the
    /// caller is already executing inside another Tokio runtime.
    fn run_on_mock_runtime<F, T>(&self, fut: F) -> T
    where
        F: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        {
            let guard = self.runtime.lock();
            let rt = guard.as_ref().expect("MockZenon runtime already shut down");
            rt.spawn(async move {
                let out = fut.await;
                let _ = tx.send(out);
            });
        }
        rx.recv().expect("mock runtime task panicked")
    }

    fn with_dispatch<F, R>(&self, f: F) -> R
    where
        F: FnOnce() -> R,
    {
        tracing::dispatcher::with_default(&self.dispatch, f)
    }

    /// Synchronous shutdown helper used by [`MockZenon::stop_panic`] and [`Drop`].
    fn stop_sync(&self) -> Result<(), ZenonError> {
        {
            let mut stopped = self.stopped.lock();
            if *stopped {
                return Ok(());
            }
            *stopped = true;
        }

        let pillars = std::mem::take(&mut *self.pillars.write());
        let sub = self.subscribe.write().take();

        if let Some(rt) = self.runtime.lock().take() {
            // Stop pillar managers and optional subscribe hook inside the dedicated runtime
            // (never calling block_on from another Tokio worker thread).
            let (tx, rx) = std::sync::mpsc::sync_channel::<Result<(), ZenonError>>(1);
            rt.spawn(async move {
                for p in &pillars {
                    if let Err(err) = p.stop().await {
                        let _ = tx.send(Err(ZenonError::Pillar(err)));
                        return;
                    }
                }
                if let Some(s) = sub {
                    if let Err(err) = s.stop().await {
                        let _ = tx.send(Err(err));
                        return;
                    }
                }
                let _ = tx.send(Ok(()));
            });
            let async_res = rx
                .recv()
                .map_err(|_| ZenonError::Other("mock stop task panicked".into()))?;
            if tokio::runtime::Handle::try_current().is_ok() {
                let _ = std::thread::spawn(move || {
                    rt.shutdown_timeout(Duration::from_secs(5));
                })
                .join();
            } else {
                rt.shutdown_timeout(Duration::from_secs(5));
            }
            async_res?;
        }

        self.consensus.stop()?;
        self.chain.stop()?;
        Ok(())
    }
}

impl Drop for MockZenonImpl {
    fn drop(&mut self) {
        let _ = self.stop_sync();
    }
}

impl Broadcaster for MockZenonImpl {
    fn sync_info(&self) -> SyncInfo {
        SyncInfo {
            state: SyncState::SyncDone,
            current_height: 0,
            target_height: 0,
        }
    }

    fn ready_to_produce(&self) -> bool {
        true
    }

    fn create_momentum(
        &self,
        momentum_transaction: MomentumTransaction,
        detailed: DetailedMomentum,
    ) {
        self.with_dispatch(|| {
            let insert = self.chain.acquire_insert("mock-zenon create-momentum");
            if let Err(err) =
                self.chain
                    .update_cache(&insert, &detailed, momentum_transaction.changes.as_ref())
            {
                panic!("failed to insert own momentum to chain cache. reason:{err}");
            }
            let height = momentum_transaction.momentum.height;
            let content = momentum_transaction.momentum.content.clone();
            if let Err(err) = self
                .chain
                .add_momentum_transaction(&insert, momentum_transaction)
            {
                panic!("failed to insert own momentum. reason:{err}");
            }
            for block in &content {
                tracing::info!(
                    target: targets::ZENON,
                    momentum_height = height,
                    identifier = ?block,
                    "added block to momentum"
                );
            }
        });
    }

    fn create_account_block(
        &self,
        account_block_transaction: AccountBlockTransaction,
    ) -> Result<(), ChainError> {
        self.with_dispatch(|| {
            // For tracked `call_contract` receives, capture the exact Display error string
            // from `Supervisor::generate_auto_receive` against the exact pre-insert state.
            if account_block_transaction.block.block_type == BLOCK_TYPE_CONTRACT_RECEIVE {
                let from_hash = account_block_transaction.block.from_block_hash;
                if self.tracked_contract_calls.lock().contains(&from_hash) {
                    if let Some(mstore) = self.chain.get_frontier_momentum_store() {
                        if let Ok(Some(send_block)) = mstore.get_account_block_by_hash(from_hash) {
                            let insert = self.chain.acquire_insert("mock-zenon inspect-contract");
                            let exec_res = self.supervisor.generate_auto_receive(&send_block);
                            insert.unlock();
                            if let Ok(exec) = exec_res {
                                let msg = exec
                                    .returned_error
                                    .map(|e| e.to_string())
                                    .unwrap_or_default();
                                self.contract_results.lock().insert(from_hash, msg);
                            }
                        }
                    }
                }
            }

            if let Some(held) = *self.fail_insert_for.lock() {
                if account_block_transaction.block.address == held {
                    return Err(ChainError::Other(format!(
                        "injected insert failure for {held}"
                    )));
                }
            }

            let header = account_block_transaction.block.header();
            let insert = self.chain.acquire_insert("mock-zenon create-account-block");
            let err = self
                .chain
                .add_account_block_transaction(&insert, account_block_transaction);
            insert.unlock();

            match &err {
                Ok(()) => {
                    tracing::info!(
                        target: targets::ZENON,
                        identifier = ?header,
                        "inserted block"
                    );
                }
                Err(e) => {
                    tracing::info!(
                        target: targets::ZENON,
                        reason = %e,
                        identifier = ?header,
                        "failed to insert block"
                    );
                    tracing::error!(
                        target: targets::ZENON,
                        reason = %e,
                        "failed to insert own account-block."
                    );
                }
            }
            err
        })
    }
}

impl Zenon for MockZenonImpl {
    fn init(&self) -> Result<(), ZenonError> {
        self.chain.init()?;
        self.consensus.init()?;
        if let Some(sub) = self.subscribe.read().clone() {
            sub.init()?;
        }
        let pillars = self.pillars.read().clone();
        for p in &pillars {
            p.init()?;
        }
        Ok(())
    }

    fn start(&self) -> Result<(), ZenonError> {
        self.chain.start()?;
        self.consensus.start()?;
        let sub = self.subscribe.read().clone();
        let pillars = self.pillars.read().clone();
        // Start subscribe server and pillars on the mock's dedicated runtime so their
        // background tasks capture the mock runtime handle even from synchronous tests.
        self.run_on_mock_runtime(async move {
            if let Some(sub) = sub {
                sub.start()?;
            }
            for p in &pillars {
                p.start()?;
            }
            Ok::<(), ZenonError>(())
        })
    }

    fn stop(&self) -> BoxFuture<'_, Result<(), ZenonError>> {
        Box::pin(async move { self.stop_sync() })
    }

    fn chain(&self) -> Arc<dyn Chain> {
        Arc::clone(&self.chain)
    }

    fn consensus(&self) -> Arc<dyn Consensus> {
        Arc::clone(&self.consensus)
    }

    fn verifier(&self) -> Option<Arc<dyn Verifier>> {
        None
    }

    fn protocol(&self) -> Option<Arc<ProtocolManager>> {
        None
    }

    fn producer(&self) -> Option<Arc<dyn PillarManager>> {
        None
    }

    fn config(&self) -> Option<&ZenonConfig> {
        None
    }

    fn broadcaster(&self) -> Arc<dyn Broadcaster> {
        Arc::new(WeakMockBroadcaster(self.self_weak.clone()))
    }

    fn supervisor(&self) -> Arc<Supervisor> {
        Arc::clone(&self.supervisor)
    }

    fn params(&self) -> Arc<ProtocolParams> {
        Arc::clone(&self.params)
    }

    fn subscribe_server(&self) -> Option<Arc<dyn SubscribeHook>> {
        self.subscribe.read().clone()
    }
}

/// Weakly-referencing [`Broadcaster`] forwarding to [`MockZenonImpl`] so pillars and external
/// callers honor `fail_insert_for`, `tracked_contract_calls`, and `with_dispatch` without
/// creating a strong `Arc` reference cycle.
struct WeakMockBroadcaster(Weak<MockZenonImpl>);

impl Broadcaster for WeakMockBroadcaster {
    fn sync_info(&self) -> SyncInfo {
        if let Some(m) = self.0.upgrade() {
            m.sync_info()
        } else {
            SyncInfo {
                state: SyncState::SyncDone,
                current_height: 0,
                target_height: 0,
            }
        }
    }

    fn ready_to_produce(&self) -> bool {
        self.0.upgrade().is_some_and(|m| m.ready_to_produce())
    }

    fn create_momentum(
        &self,
        momentum_transaction: MomentumTransaction,
        detailed: DetailedMomentum,
    ) {
        if let Some(m) = self.0.upgrade() {
            m.create_momentum(momentum_transaction, detailed);
        }
    }

    fn create_account_block(
        &self,
        account_block_transaction: AccountBlockTransaction,
    ) -> Result<(), ChainError> {
        if let Some(m) = self.0.upgrade() {
            m.create_account_block(account_block_transaction)
        } else {
            Ok(())
        }
    }
}

impl MockZenon for MockZenonImpl {
    fn stop_panic(&self) {
        self.with_dispatch(|| {
            tracing::debug!(target: targets::ZENON, "finished");
        });
        fail_if_err(self.stop_sync());
    }

    fn insert_new_momentum(&self) {
        let store = self
            .chain
            .get_frontier_momentum_store()
            .expect("frontier momentum store missing");
        let previous =
            fail_if_err(store.get_frontier_momentum()).expect("frontier momentum missing");
        let t = previous.timestamp_time() + Duration::from_secs(10);
        let expected = fail_if_err(self.consensus.get_momentum_producer(t));

        let pillars = self.pillars.read().clone();
        for p in pillars {
            if p.get_coin_base() == Some(expected) {
                let event = ProducerEvent {
                    start_time: t,
                    end_time: t + Duration::from_secs(10),
                    producer: expected,
                    name: String::new(),
                };
                self.run_on_mock_runtime(async move {
                    if let Some(task) = p.process(event).await {
                        task.wait().await;
                    }
                });
            }
        }
    }

    fn insert_momentums_to(&self, target_height: u64) {
        let current_height = self
            .chain
            .get_frontier_momentum_store()
            .expect("frontier momentum store missing")
            .identifier()
            .height;
        for _ in (current_height + 1)..=target_height {
            self.insert_new_momentum();
        }
    }

    fn call_contract(&self, mut template: AccountBlock) -> Expecter {
        template.block_type = BLOCK_TYPE_USER_SEND;
        if !is_embedded_address(template.to_address) {
            panic!(
                "Unable to CallContract for block {:?}. Reason: ToAddress is not a contract address",
                template
            );
        }

        let send_block = self
            .insert_send_block(template, None, SKIP_VM_CHANGES)
            .expect("call_contract send block failed");
        let send_hash = send_block.hash;
        self.tracked_contract_calls.lock().insert(send_hash);

        let results = Arc::clone(&self.contract_results);
        Expecter::late_caller(move || {
            let guard = results.lock();
            match guard.get(&send_hash) {
                None => Err(
                    "'can't find sendBlock of contract. Maybe the send-block is not cemented yet or the test doesn't end with a 'InsertNewMomentum()'?\n"
                        .to_string(),
                ),
                Some(err_str) if err_str.is_empty() => Ok(String::new()),
                Some(err_str) => Err(err_str.clone()),
            }
        })
    }

    fn insert_send_block(
        &self,
        mut template: AccountBlock,
        expected_error: Option<&str>,
        expected_vm_changes: &str,
    ) -> Option<AccountBlock> {
        template.block_type = BLOCK_TYPE_USER_SEND;
        let sign = sign_func_for(template.address);
        let res = self.with_dispatch(|| {
            self.supervisor
                .generate_from_template(&mut template, Some(&*sign))
        });
        match (res, expected_error) {
            (Ok(tx), None) => {
                if expected_vm_changes != SKIP_VM_CHANGES {
                    let got = tx
                        .changes
                        .as_ref()
                        .map(debug_patch)
                        .unwrap_or_else(|| NO_VM_CHANGES.to_string());
                    expect_string(&got, expected_vm_changes);
                }
                let block = tx.block.clone();
                fail_if_err(self.create_account_block(tx));
                Some(block)
            }
            (Ok(tx), Some(exp)) => {
                panic!(
                    "expected error '{exp}' generating send block {:?}, but succeeded",
                    tx.block.header()
                );
            }
            (Err(err), None) => {
                panic!("unexpected error generating send block: {err}");
            }
            (Err(err), Some(exp)) => {
                expect_string(&err.to_string(), exp);
                None
            }
        }
    }

    fn insert_send_block_rejected(&self, mut template: AccountBlock, expected_error: &str) {
        template.block_type = BLOCK_TYPE_USER_SEND;
        let sign = sign_func_for(template.address);
        let tx = fail_if_err(self.with_dispatch(|| {
            self.supervisor
                .generate_from_template(&mut template, Some(&*sign))
        }));
        let header = tx.block.header();
        match self.create_account_block(tx) {
            Ok(()) => {
                panic!(
                    "expected block {header:?} to be rejected with '{expected_error}' but it succeeded"
                );
            }
            Err(err) => {
                let got = err.to_string();
                if got != expected_error && !got.contains(expected_error) {
                    panic!(
                        "expected block {header:?} to be rejected with '{expected_error}' but got '{got}'"
                    );
                }
            }
        }
    }

    fn insert_receive_block(
        &self,
        from_header: AccountHeader,
        template: Option<AccountBlock>,
        expected_error: Option<&str>,
        expected_vm_changes: &str,
    ) -> Option<AccountBlock> {
        let store = self.chain.get_frontier_account_store(from_header.address);
        let from_block = fail_if_err(store.by_height(from_header.hash_height.height)).unwrap_or_else(|| {
            panic!("failed to get from-transaction from header {from_header:?}. Maybe is not cemented?")
        });
        if from_block.hash != from_header.hash_height.hash {
            panic!(
                "transaction has different identifier. Expected {:?} but got {:?}",
                from_header.identifier(),
                from_block.identifier()
            );
        }

        let mut tmpl = template.unwrap_or_default();
        if tmpl.block_type == 0 {
            tmpl.block_type = BLOCK_TYPE_USER_RECEIVE;
        }
        if tmpl.address.is_zero() {
            tmpl.address = from_block.to_address;
        }
        if tmpl.from_block_hash.is_zero() {
            tmpl.from_block_hash = from_block.hash;
        }

        let sign = sign_func_for(tmpl.address);
        let res = self.with_dispatch(|| {
            self.supervisor
                .generate_from_template(&mut tmpl, Some(&*sign))
        });
        match (res, expected_error) {
            (Ok(tx), None) => {
                if expected_vm_changes != SKIP_VM_CHANGES {
                    let got = tx
                        .changes
                        .as_ref()
                        .map(debug_patch)
                        .unwrap_or_else(|| NO_VM_CHANGES.to_string());
                    expect_string(&got, expected_vm_changes);
                }
                let block = tx.block.clone();
                fail_if_err(self.create_account_block(tx));
                Some(block)
            }
            (Ok(tx), Some(exp)) => {
                panic!(
                    "expected error '{exp}' generating receive block {:?}, but succeeded",
                    tx.block.header()
                );
            }
            (Err(err), None) => {
                panic!("unexpected error generating receive block: {err}");
            }
            (Err(err), Some(exp)) => {
                expect_string(&err.to_string(), exp);
                None
            }
        }
    }

    fn save_logs(&self, target: &'static str) -> Expecter {
        let saver = SaveLogs::with_target(Arc::clone(&self.clock) as Arc<dyn Clock>, target);
        let exp = saver.expecter();
        self.tracing_layer.add_saver(target, saver);
        exp
    }

    fn expect_balance(&self, address: Address, standard: ZenonTokenStandard, expected: i64) {
        let amount = fail_if_err(
            self.chain
                .get_frontier_account_store(address)
                .get_balance(standard),
        );
        expect_amount(&amount, &BigInt::from(expected));
    }

    fn expect_cache_fused_amount(&self, address: Address, expected: i64) {
        let cache_store = self
            .chain
            .get_frontier_cache_store()
            .expect("frontier cache store missing");
        let amount = fail_if_err(cache_store.get_stake_beneficial_amount(address));
        expect_amount(&amount, &BigInt::from(expected));
    }
}

/// Convenience constructor mirroring Go `mock.NewMockZenon`.
pub fn new_mock_zenon() -> Arc<MockZenonImpl> {
    MockZenonImpl::new()
}

/// Convenience constructor mirroring Go `mock.NewMockZenonWithCustomEpochDuration`.
pub fn new_mock_zenon_with_custom_epoch_duration(epoch_duration: Duration) -> Arc<MockZenonImpl> {
    MockZenonImpl::with_custom_epoch_duration(epoch_duration)
}

/// Convenience constructor with custom per-instance [`ProtocolParams`].
pub fn new_mock_zenon_with_params(params: ProtocolParams) -> Arc<MockZenonImpl> {
    MockZenonImpl::with_params(params)
}

/// Convenience constructor with custom [`GenesisConfig`] and [`ProtocolParams`].
pub fn new_mock_zenon_with_genesis(
    genesis_cfg: &GenesisConfig,
    params: ProtocolParams,
) -> Arc<MockZenonImpl> {
    MockZenonImpl::new_with_genesis_and_params(genesis_cfg, params)
}

/// Helper converting a [`VmError`] into its exact message string for `insert_send_block` /
/// `insert_receive_block`.
pub fn vm_err_str(err: VmError) -> String {
    err.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use zenon_abi::abi::AbiValue;
    use zenon_abi::constants::VmError;
    use zenon_abi::definition::{
        get_ptlc_info, get_ptlc_unlock_message, ABI_PTLC, ABI_SPORK, CREATE_PTLC_METHOD_NAME,
        POINT_TYPE_ED25519, SPORK_ACTIVATE_METHOD_NAME, SPORK_CREATE_METHOD_NAME,
        UNLOCK_PTLC_METHOD_NAME,
    };
    use zenon_common::errors::{expect_bytes, expect_string};
    use zenon_common::params::SporkKind;
    use zenon_common::types::{
        PILLAR_CONTRACT, PTLC_CONTRACT, SPORK_CONTRACT, ZERO_ADDRESS, ZNN_TOKEN_STANDARD,
    };
    use zenon_vm::verifier::VerifierError;

    /// Port of Go `TestStateGenesis` (`zenon/mock/zenon_test.go:15-31`).
    #[test]
    fn test_state_genesis() {
        let z = new_mock_zenon();

        let store = z
            .chain()
            .get_frontier_momentum_store()
            .expect("frontier momentum store");
        expect_bytes(
            store.identifier().hash.bytes(),
            "0x0385d849ee33b94c8783288c148e3ae741c2ecec98b08b3f59d6bcc219168fe5",
        );

        let cache_store = z
            .chain()
            .get_frontier_cache_store()
            .expect("frontier cache store");
        expect_bytes(
            cache_store.identifier().hash.bytes(),
            "0x0385d849ee33b94c8783288c148e3ae741c2ecec98b08b3f59d6bcc219168fe5",
        );

        let genesis = store
            .get_momentum_by_height(1)
            .expect("get genesis")
            .expect("genesis momentum");
        let prefix = std::str::from_utf8(&genesis.data[..43]).expect("utf8");
        expect_string(prefix, "This is the genesis config used for testing");

        z.expect_balance(g::USER1.address, ZNN_TOKEN_STANDARD, 12_000 * g::ZEXP);
        z.expect_cache_fused_amount(g::USER1.address, 10_000 * g::ZEXP);

        z.stop_panic();
    }

    /// Port of Go `TestStateProducer` (`zenon/mock/zenon_test.go:33-104`).
    #[test]
    fn test_state_producer() {
        let params = ProtocolParams::alphanet().with_update_min_num_momentums(5);
        let z = new_mock_zenon_with_params(params);
        let saver = SaveLogs::with_target(z.clock() as Arc<dyn Clock>, targets::PILLAR);
        z.tracing_layer.add_saver(targets::PILLAR, saver.clone());

        z.insert_momentums_to(10);

        let captured = zenon_common::errors::hide_hashes(&saver.contents());
        assert!(captured.contains("msg=\"producing momentum\""));
        assert!(captured.contains("msg=\"broadcasting own momentum\""));
        assert!(captured.contains("msg=\"start creating autoreceive blocks\""));
        assert!(captured.contains("msg=\"checking if can update contracts\""));
        assert!(captured.contains("msg=\"producing block to update embedded-contract\""));
        assert!(captured.contains("msg=\"generated embedded-block\""));
        assert!(captured.contains("msg=\"created autoreceive-block\""));
        assert!(captured.contains("msg=\"failed to update contracts\""));
        assert_eq!(
            z.chain()
                .get_frontier_momentum_store()
                .unwrap()
                .identifier()
                .height,
            10
        );

        z.stop_panic();
    }

    /// Port of Go `TestProducerContinuesAfterFailedContractInsert` (`zenon/mock/zenon_test.go:106-136`).
    #[test]
    fn test_producer_continues_after_failed_contract_insert() {
        let params = ProtocolParams::alphanet().with_update_min_num_momentums(5);
        let z = new_mock_zenon_with_params(params);
        z.insert_momentums_to(5); // warm-up: reaches the round that autoreceives

        z.hold_inserts_for(Some(PILLAR_CONTRACT));
        let saver = SaveLogs::with_target(z.clock() as Arc<dyn Clock>, targets::PILLAR);
        z.tracing_layer.add_saver(targets::PILLAR, saver.clone());

        z.insert_new_momentum();

        let captured = zenon_common::errors::hide_hashes(&saver.contents());
        assert!(
            captured.contains("unable to insert autoreceive block for contract"),
            "expected failed pillar insert log, got:\n{captured}"
        );
        assert!(
            captured.contains(&format!("injected insert failure for {PILLAR_CONTRACT}")),
            "expected injected failure reason, got:\n{captured}"
        );
        // Other contracts (sentinel, stake, liquidity) must STILL succeed in the same round.
        assert!(
            captured.contains("created autoreceive-block"),
            "other contracts must continue after pillar insert failure, got:\n{captured}"
        );

        z.stop_panic();
    }

    /// Port of Go `TestStopRestoresGlobalState` (`zenon/mock/zenon_test.go:141-162`):
    /// verifies per-instance `ProtocolParams` isolation (custom epoch duration does not leak
    /// into concurrent/subsequent instances or defaults).
    #[test]
    fn test_per_instance_isolation_on_stop() {
        let default_epoch = ProtocolParams::alphanet().epoch_duration;
        let z1 = new_mock_zenon_with_custom_epoch_duration(Duration::from_secs(3600));
        assert_eq!(z1.params().epoch_duration, Duration::from_secs(3600));

        let z2 = new_mock_zenon();
        assert_eq!(z2.params().epoch_duration, default_epoch);

        z1.stop_panic();
        z2.stop_panic();
        assert_eq!(ProtocolParams::alphanet().epoch_duration, default_epoch);
    }

    /// Port of Go `TestMomentumStore_UnknownHashLookup` (`zenon/mock/store_lookup_test.go:15-39`).
    #[test]
    fn test_momentum_store_unknown_hash_lookup() {
        let z = new_mock_zenon();
        z.insert_momentums_to(10);
        let store = z.chain().get_frontier_momentum_store().unwrap();

        let unknown = Hash::new(b"no momentum has this hash");
        let momentum = store.get_momentum_by_hash(unknown).expect("lookup");
        assert!(
            momentum.is_none(),
            "expected no momentum for unknown hash, got {:?}",
            momentum.map(|m| m.identifier())
        );

        for higher in [true, false] {
            let momentums = store
                .get_momentums_by_hash(unknown, higher, 10)
                .expect("range lookup");
            assert!(
                momentums.is_empty(),
                "higher={higher}: expected no momentums for unknown hash, got {}",
                momentums.len()
            );
        }

        z.stop_panic();
    }

    /// Port of Go `TestMomentumStore_AbsentHeightLookup` (`zenon/mock/store_lookup_test.go:41-59`).
    #[test]
    fn test_momentum_store_absent_height_lookup() {
        let z = new_mock_zenon();
        z.insert_momentums_to(10);
        let store = z.chain().get_frontier_momentum_store().unwrap();
        let frontier = store.identifier().height;

        for height in [frontier + 1, frontier + 1000, u64::MAX] {
            let momentum = store.get_momentum_by_height(height).expect("lookup");
            assert!(
                momentum.is_none(),
                "expected no momentum at height {height}, got {:?}",
                momentum.map(|m| m.identifier())
            );
        }

        z.stop_panic();
    }

    /// Port of Go `TestPtlcDelayedReceiveKeepsTheConfirmingMomentum`
    /// (`zenon/mock/ptlc_delayed_receive_test.go:54-165`), using per-instance `ProtocolParams`
    /// with zero global spork mutation!
    #[test]
    fn test_ptlc_delayed_receive_keeps_confirming_momentum() {
        // First determine the deterministic create-spork block hash on a throwaway mock
        // (zero globals touched!), then construct the test mock with PtlcSpork mapped to it.
        let ptlc_spork_hash = {
            let probe = new_mock_zenon();
            let create = probe
                .insert_send_block(
                    AccountBlock {
                        address: g::SPORK.address,
                        to_address: SPORK_CONTRACT,
                        data: ABI_SPORK
                            .pack_method(
                                SPORK_CREATE_METHOD_NAME,
                                &[
                                    AbiValue::String("spork-ptlc".into()),
                                    AbiValue::String("activate spork for ptlc".into()),
                                ],
                            )
                            .expect("pack CreateSpork"),
                        ..AccountBlock::default()
                    },
                    None,
                    SKIP_VM_CHANGES,
                )
                .expect("create spork block");
            let h = create.hash;
            probe.stop_panic();
            h
        };

        let params =
            ProtocolParams::alphanet().with_spork_override(SporkKind::Ptlc, ptlc_spork_hash);
        let z = new_mock_zenon_with_params(params);

        let create = z
            .insert_send_block(
                AccountBlock {
                    address: g::SPORK.address,
                    to_address: SPORK_CONTRACT,
                    data: ABI_SPORK
                        .pack_method(
                            SPORK_CREATE_METHOD_NAME,
                            &[
                                AbiValue::String("spork-ptlc".into()),
                                AbiValue::String("activate spork for ptlc".into()),
                            ],
                        )
                        .expect("pack CreateSpork"),
                    ..AccountBlock::default()
                },
                None,
                SKIP_VM_CHANGES,
            )
            .expect("create spork");
        assert_eq!(create.hash, ptlc_spork_hash);
        z.insert_new_momentum();
        z.insert_send_block(
            AccountBlock {
                address: g::SPORK.address,
                to_address: SPORK_CONTRACT,
                data: ABI_SPORK
                    .pack_method(SPORK_ACTIVATE_METHOD_NAME, &[AbiValue::Hash(create.hash)])
                    .expect("pack ActivateSpork"),
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        );
        z.insert_new_momentum();
        z.insert_momentums_to(20);

        let frontier = || {
            z.chain()
                .get_frontier_momentum_store()
                .unwrap()
                .get_frontier_momentum()
                .unwrap()
                .unwrap()
        };
        let entry_exists = |id: Hash| -> bool {
            let storage = z
                .chain()
                .get_frontier_account_store(PTLC_CONTRACT)
                .storage();
            match get_ptlc_info(&*storage, id) {
                Ok(_) => true,
                Err(err)
                    if err
                        .to_string()
                        .contains(&VmError::DataNonExistent.to_string()) =>
                {
                    false
                }
                Err(err) => panic!("unexpected get_ptlc_info error: {err}"),
            }
        };

        let expiration = frontier().timestamp_unix + 45;
        let ptlc_create = z
            .insert_send_block(
                AccountBlock {
                    address: g::USER1.address,
                    to_address: PTLC_CONTRACT,
                    data: ABI_PTLC
                        .pack_method(
                            CREATE_PTLC_METHOD_NAME,
                            &[
                                AbiValue::Int64(expiration as i64),
                                AbiValue::Uint8(POINT_TYPE_ED25519),
                                AbiValue::Bytes(g::USER2.public.to_vec()),
                                AbiValue::Address(ZERO_ADDRESS),
                            ],
                        )
                        .expect("pack CreatePtlc"),
                    token_standard: ZNN_TOKEN_STANDARD,
                    amount: BigInt::from(10 * g::ZEXP),
                    ..AccountBlock::default()
                },
                None,
                SKIP_VM_CHANGES,
            )
            .expect("create ptlc");
        z.insert_new_momentum();
        z.insert_new_momentum();
        let id = ptlc_create.hash;
        assert!(entry_exists(id), "the entry was not created");

        let msg = get_ptlc_unlock_message(
            z.chain().chain_identifier(),
            POINT_TYPE_ED25519,
            id,
            g::USER2.address,
        );
        let signature = g::USER2.sign(&msg);
        let unlock = z
            .insert_send_block(
                AccountBlock {
                    address: g::USER2.address,
                    to_address: PTLC_CONTRACT,
                    data: ABI_PTLC
                        .pack_method(
                            UNLOCK_PTLC_METHOD_NAME,
                            &[AbiValue::Hash(id), AbiValue::Bytes(signature.to_vec())],
                        )
                        .expect("pack UnlockPtlc"),
                    ..AccountBlock::default()
                },
                None,
                SKIP_VM_CHANGES,
            )
            .expect("unlock ptlc");

        // Hold back PTLC contract receives past expiration.
        z.hold_inserts_for(Some(PTLC_CONTRACT));
        z.insert_new_momentum();
        let confirming = frontier();
        assert!(
            confirming.timestamp_unix < expiration,
            "unlock confirmed at {}, not before expiration {expiration}",
            confirming.timestamp_unix
        );
        while frontier().timestamp_unix < expiration {
            z.insert_new_momentum();
        }
        let late = frontier();
        assert!(
            entry_exists(id),
            "unlock was received while its receive was held back"
        );

        let chain = z.chain();
        let insert = chain.acquire_insert("ptlc delayed receive test");
        let execution = z
            .supervisor()
            .generate_auto_receive(&unlock)
            .expect("generate_auto_receive");
        insert.unlock();
        assert!(
            execution.returned_error.is_none(),
            "unlock confirmed before expiration was refused after it: {:?}",
            execution.returned_error
        );
        let receive = execution.transaction.block;
        assert_eq!(receive.momentum_acknowledged, confirming.identifier());
        assert_eq!(receive.descendant_blocks.len(), 1);
        assert_eq!(receive.descendant_blocks[0].to_address, g::USER2.address);

        // Forging MomentumAcknowledged to the later momentum must be refused by the verifier.
        let mut forged = receive.clone();
        forged.momentum_acknowledged = late.identifier();
        for desc in &mut forged.descendant_blocks {
            desc.momentum_acknowledged = late.identifier();
            desc.hash = desc.compute_hash();
        }
        forged.hash = forged.compute_hash();
        let insert = chain.acquire_insert("ptlc delayed receive test");
        let err = z
            .supervisor()
            .apply_block(&mut forged)
            .expect_err("forged late MA must be rejected");
        insert.unlock();
        expect_string(
            &err.to_string(),
            &VerifierError::AbMaInvalidForAutoGenerated.to_string(),
        );
        assert!(
            entry_exists(id),
            "the refused receive changed the contract's state"
        );

        // Release the contract: next round retries and pays out using confirming momentum.
        z.hold_inserts_for(None);
        z.insert_new_momentum();
        assert!(
            !entry_exists(id),
            "entry is still there after receive was let through"
        );
        let stored = z
            .chain()
            .get_frontier_account_store(PTLC_CONTRACT)
            .frontier()
            .expect("frontier")
            .expect("stored block");
        assert_eq!(stored.from_block_hash, unlock.hash);
        assert_eq!(stored.momentum_acknowledged, confirming.identifier());
        assert!(frontier().timestamp_unix >= expiration);
        z.expect_balance(PTLC_CONTRACT, ZNN_TOKEN_STANDARD, 0);

        z.stop_panic();
    }

    #[test]
    fn test_mock_zenon_has_no_arc_cycle_and_broadcaster_honors_hold_inserts_for() {
        let z = MockZenonImpl::new();
        // WeakMockBroadcaster breaks the MockZenonImpl -> PillarManager -> Broadcaster cycle.
        assert_eq!(
            Arc::strong_count(&z),
            1,
            "MockZenonImpl must not hold strong self-references via pillars"
        );

        // Broadcaster returned by Zenon::broadcaster() must honor hold_inserts_for.
        let target_addr = g::USER1.address;
        z.hold_inserts_for(Some(target_addr));
        let dummy = AccountBlock {
            address: target_addr,
            ..AccountBlock::default()
        };
        let err = z
            .broadcaster()
            .create_account_block(AccountBlockTransaction {
                block: dummy,
                changes: None,
            })
            .expect_err("broadcaster() must honor hold_inserts_for");
        assert!(err.to_string().contains("injected insert failure"));
        z.hold_inserts_for(None);

        // Dropping `z` without explicit `stop_panic()` must run Drop and clean up temp dirs.
        let chain_path = z._chain_dir.path().to_path_buf();
        let cache_path = z._cache_dir.path().to_path_buf();
        assert!(chain_path.exists() && cache_path.exists());
        drop(z);
        assert!(
            !chain_path.exists() && !cache_path.exists(),
            "Drop must clean up MockZenonImpl temp directories when strong_count reaches 0"
        );
    }
}
