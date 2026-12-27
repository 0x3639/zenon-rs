//! Self-contained deterministic mock Zenon node (`zenon/mock/zenon.go`).
//!
//! v2 runs the real chain, consensus, VM supervisor and pillar producers over an in-memory
//! `zenon-store` (`VersionedStore::open_mem`) with per-instance `Arc<ProtocolParams>` and a
//! frontier-derived [`ChainFrontierClock`] (zero process globals, `PORTING.md` §5.3). One
//! `Arc<Supervisor>` is shared by the mock and all pillar producers.
//!
//! Observability is typed instead of log-scraped (v1 installed a per-runtime `tracing`
//! subscriber and parsed pillar log strings):
//! - every block/momentum the producers hand to the mock broadcaster is recorded as a
//!   [`MockEvent`] ([`MockZenonImpl::events`]);
//! - [`MockZenon::call_contract`] resolves from a typed [`ContractCallResult`] (the contract
//!   method's [`ExecutionReceipt`] plus its exact error text) reported by the producing pillar's
//!   receipt listener from the single VM execution that generated the contract-receive block
//!   (v1 re-ran `generate_auto_receive` a second time to recover it).

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::future::Future;
use std::sync::{Arc, Weak};
use std::time::{Duration, SystemTime};

use zenon_chain::{Chain, ChainError};
use zenon_common::encoding::hex::encode_hex;
use zenon_common::errors::{expect_amount, expect_string, fail_if_err, Expecter};
use zenon_common::fs_lock::ScratchDir;
use zenon_common::logs::{targets, ChannelLogger, Level, LogRecord, LogSink, SaveLogs};
use zenon_common::math::U256;
use zenon_common::params::ProtocolParams;
use zenon_common::sync::{Mutex, RwLock};
use zenon_common::time::{unix_secs_to_system_time, Clock};
use zenon_common::types::{
    is_embedded_address, AccountHeader, Address, Hash, HashHeight, ZenonTokenStandard,
};
use zenon_consensus::{Consensus, ConsensusImpl, ProducerEvent};
use zenon_genesis::mock as g;
use zenon_genesis::{new_genesis_with_params, GenesisConfig};
use zenon_nom::{
    AccountBlock, AccountBlockTransaction, BLOCK_TYPE_USER_RECEIVE, BLOCK_TYPE_USER_SEND,
};
use zenon_pillar::{
    new_pillar_with_supervisor, ExecutionReceipt, Manager as PillarManager, ReceiptListener,
};
use zenon_protocol::{
    Broadcaster, BuildMomentum, InsertAccountBlock, ProtocolManager, SyncInfo, SyncState,
};
use zenon_store::{Patch, StoreConfig, VersionedStore};
use zenon_vm::verifier::Verifier;
use zenon_vm::{new_supervisor_with_params, SignFunc, Supervisor, VmError, VmExecError, VmResult};
use zenon_wallet::KeyPair;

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

/// Renders `patch` as one `"<hex key> - <hex value>"` / `"<hex key> - DELETE"` line per entry
/// (`db.DebugPatch`).
#[must_use]
pub fn debug_patch(patch: &Patch) -> String {
    let mut out = String::new();
    for (k, v) in patch.iter() {
        match v {
            Some(v) => {
                let _ = writeln!(out, "{} - {}", encode_hex(k), encode_hex(v));
            }
            None => {
                let _ = writeln!(out, "{} - DELETE", encode_hex(k));
            }
        }
    }
    out
}

/// Deterministic clock derived from a mock chain's frontier momentum timestamp
/// (`mock.mockClock`).
///
/// Advances only as momentums are committed and retains the last observed timestamp if the
/// chain has already been stopped.
#[derive(Debug)]
pub struct ChainFrontierClock {
    chain: RwLock<Option<Weak<Chain>>>,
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
    pub fn set_chain(&self, chain: Weak<Chain>) {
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

/// One typed observation of the mock broadcaster.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MockEvent {
    /// A producer's momentum was inserted.
    MomentumInserted {
        identifier: HashHeight,
        producer: Address,
        blocks: usize,
    },
    /// An account block was inserted into the account pool.
    AccountBlockInserted {
        header: AccountHeader,
        block_type: u64,
        to_address: Address,
        data: Vec<u8>,
    },
    /// An account block was refused (pool rejection or `hold_inserts_for`).
    AccountBlockRejected {
        header: AccountHeader,
        block_type: u64,
        to_address: Address,
        reason: String,
    },
}

/// Typed outcome of a [`MockZenon::call_contract`] send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContractCallResult {
    /// The contract method's receipt (send/receive hashes and its protocol sentinel, if any).
    pub receipt: ExecutionReceipt,
    /// Exact display text of the method's returned error (`None` on success).
    pub error: Option<String>,
}

/// Builds the pillar [`ReceiptListener`] recording the typed outcome of every tracked
/// `call_contract` send, straight from the producer's single auto-receive execution.
fn contract_receipt_listener(
    tracked: Arc<Mutex<HashSet<Hash>>>,
    results: Arc<Mutex<HashMap<Hash, ContractCallResult>>>,
) -> ReceiptListener {
    Arc::new(
        move |receipt: &ExecutionReceipt, returned: Option<&VmExecError>| {
            if !tracked.lock().contains(&receipt.send_hash) {
                return;
            }
            let result = ContractCallResult {
                receipt: *receipt,
                error: returned.map(ToString::to_string),
            };
            results.lock().insert(receipt.send_hash, result);
        },
    )
}

/// Fan-out log sink whose [`SaveLogs`] targets can be attached at runtime.
#[derive(Default)]
struct MockLogSink {
    savers: RwLock<Vec<SaveLogs>>,
}

impl LogSink for MockLogSink {
    fn on_record(&self, record: &LogRecord) {
        for saver in self.savers.read().iter() {
            saver.on_record(record);
        }
    }
}

type SignOutput = (Vec<u8>, Address, Vec<u8>);

fn sign_func_for(address: Address) -> impl Fn(&[u8]) -> VmResult<SignOutput> {
    let kp = g::ALL_KEY_PAIRS
        .iter()
        .find(|kp| kp.address == address)
        .cloned()
        .unwrap_or_else(|| panic!("Can't get sign func for {address}"));
    move |msg: &[u8]| Ok((kp.sign(msg).to_vec(), kp.address, kp.public.to_vec()))
}

fn as_sign_func<F>(f: &F) -> &SignFunc
where
    F: Fn(&[u8]) -> VmResult<SignOutput> + 'static,
{
    f
}

/// Self-contained mock Zenon node (`mock.mockZenon`).
pub struct MockZenonImpl {
    store_dir: ScratchDir,
    clock: Arc<ChainFrontierClock>,
    params: Arc<ProtocolParams>,
    runtime: Mutex<Option<tokio::runtime::Runtime>>,
    logger: Arc<ChannelLogger>,
    log_sink: Arc<MockLogSink>,

    chain: Arc<Chain>,
    consensus: Arc<ConsensusImpl>,
    supervisor: Arc<Supervisor>,
    pillars: RwLock<Vec<Arc<dyn PillarManager>>>,
    subscribe: RwLock<Option<Arc<dyn SubscribeHook>>>,

    /// `call_contract` send hashes whose contract-receive outcome is captured.
    tracked_contract_calls: Arc<Mutex<HashSet<Hash>>>,
    /// Typed contract-call outcomes keyed by send block hash.
    contract_results: Arc<Mutex<HashMap<Hash, ContractCallResult>>>,
    events: Mutex<Vec<MockEvent>>,

    /// Self-weak reference breaking `MockZenonImpl -> PillarManager -> Broadcaster` cycles.
    self_weak: Weak<Self>,
    /// Leaf lock for test-only fault injection (`hold_inserts_for`).
    pub(crate) fail_insert_for: Mutex<Option<Address>>,
    pub(crate) peer_inserts_first_for: Mutex<Option<Address>>,
    stopped: Mutex<bool>,
}

/// v2 name of the mock node.
pub type MockNode = MockZenonImpl;

impl MockZenonImpl {
    /// Builds and starts a mock node using `g::EMBEDDED_GENESIS` and default Alphanet
    /// [`ProtocolParams`] (`mock.NewMockZenon`).
    pub fn new() -> Arc<Self> {
        Self::new_with_genesis_and_params(&g::EMBEDDED_GENESIS, ProtocolParams::alphanet())
    }

    /// Builds and starts a mock node with a custom consensus epoch duration
    /// (`mock.NewMockZenonWithCustomEpochDuration`), isolated per instance.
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
        let store_dir = ScratchDir::new("zenon-mock-store").expect("create mock store directory");

        let clock = Arc::new(ChainFrontierClock::new(genesis_cfg.genesis_timestamp_sec));
        params.clock = Arc::clone(&clock) as Arc<dyn Clock>;
        if params.spork_address.is_none() {
            params.spork_address = genesis_cfg.spork_address;
        }
        let params = Arc::new(params);

        let log_sink = Arc::new(MockLogSink::default());
        let logger = ChannelLogger::with_sink(
            Level::DEBUG,
            Arc::clone(&clock) as Arc<dyn Clock>,
            Arc::clone(&log_sink) as Arc<dyn LogSink>,
        );

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .max_blocking_threads(4)
            .enable_time()
            .thread_name("zenon-mock")
            .build()
            .expect("build mock zenon tokio runtime");

        let store = VersionedStore::open_mem(store_dir.path(), StoreConfig::default())
            .expect("open mock in-memory store");
        let genesis = new_genesis_with_params(genesis_cfg, Arc::clone(&params));
        let chain =
            Chain::with_params(store, "mock-mem", false, Some(genesis), Arc::clone(&params));
        clock.set_chain(Arc::downgrade(&chain));

        let consensus =
            ConsensusImpl::from_chain_with_params(Arc::clone(&chain), Arc::clone(&params), true);
        let consensus_dyn: Arc<dyn Consensus> = Arc::clone(&consensus) as Arc<dyn Consensus>;
        let supervisor = Arc::new(new_supervisor_with_params(
            Some(Arc::clone(&chain)),
            Some(Arc::clone(&consensus_dyn)),
            Arc::clone(&params),
        ));

        let mock = Arc::new_cyclic(|weak| Self {
            store_dir,
            clock,
            params: Arc::clone(&params),
            runtime: Mutex::new(Some(runtime)),
            logger,
            log_sink,
            chain: Arc::clone(&chain),
            consensus,
            supervisor: Arc::clone(&supervisor),
            pillars: RwLock::new(Vec::new()),
            subscribe: RwLock::new(Some(
                SubscribeServer::new(Arc::clone(&chain)) as Arc<dyn SubscribeHook>
            )),
            tracked_contract_calls: Arc::new(Mutex::new(HashSet::new())),
            contract_results: Arc::new(Mutex::new(HashMap::new())),
            events: Mutex::new(Vec::new()),
            self_weak: weak.clone(),
            fail_insert_for: Mutex::new(None),
            peer_inserts_first_for: Mutex::new(None),
            stopped: Mutex::new(false),
        });

        let broadcaster: Arc<dyn Broadcaster> =
            Arc::new(WeakMockBroadcaster(mock.self_weak.clone()));
        let receipts = contract_receipt_listener(
            Arc::clone(&mock.tracked_contract_calls),
            Arc::clone(&mock.contract_results),
        );
        let mut pillars: Vec<Arc<dyn PillarManager>> = Vec::with_capacity(g::PILLAR_KEYS.len());
        for key in g::PILLAR_KEYS.iter() {
            let p = new_pillar_with_supervisor(
                Arc::clone(&chain),
                Arc::clone(&consensus_dyn),
                Arc::clone(&broadcaster),
                Arc::clone(&supervisor),
                Arc::clone(&params),
            );
            p.set_receipt_listener(Some(Arc::clone(&receipts)));
            p.set_coin_base(Some(Arc::new(KeyPair::from_seed(key.seed()))));
            pillars.push(p as Arc<dyn PillarManager>);
        }
        *mock.pillars.write() = pillars;

        fail_if_err(mock.init());
        fail_if_err(mock.start());

        mock
    }

    fn insert_into_pool(&self, transaction: AccountBlockTransaction) -> Result<(), ChainError> {
        let insert = self.chain.acquire_insert("mock-zenon insert into the pool");
        self.chain
            .add_account_block_transaction(&insert, transaction)
    }

    /// Attaches a per-instance [`SubscribeHook`] to this mock node.
    pub fn set_subscribe_server(&self, server: Arc<dyn SubscribeHook>) {
        *self.subscribe.write() = Some(server);
    }

    /// Has the pillar of the next slot run it 4 s late, which leaves no time for the momentum. The
    /// contracts' receives and updates of the slot stay pending.
    pub fn insert_receives(&self) {
        let frontier = self.frontier_time();
        self.run_next_slot(frontier - Duration::from_secs(4));
        assert_eq!(self.frontier_time(), frontier, "the slot made a momentum");
    }

    /// The time of the last momentum, which is also that of the mock's clock.
    fn frontier_time(&self) -> SystemTime {
        let store = self
            .chain
            .get_frontier_momentum_store()
            .expect("frontier momentum store missing");
        let frontier =
            fail_if_err(store.get_frontier_momentum()).expect("frontier momentum missing");
        frontier.timestamp_time()
    }

    /// Has the pillar whose turn is next run a slot that starts at `start_time`.
    fn run_next_slot(&self, start_time: SystemTime) {
        let next = self.frontier_time() + Duration::from_secs(10);
        let expected = fail_if_err(self.consensus.get_momentum_producer(next));

        let pillars = self.pillars.read().clone();
        for p in pillars {
            if p.get_coin_base() == Some(expected) {
                let event = ProducerEvent {
                    start_time,
                    end_time: next + Duration::from_secs(10),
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

    /// Returns the mock's frontier-derived [`ChainFrontierClock`].
    pub fn clock(&self) -> Arc<ChainFrontierClock> {
        Arc::clone(&self.clock)
    }

    /// Directory backing the mock store's height log (removed when the mock is dropped).
    pub fn store_dir(&self) -> &std::path::Path {
        self.store_dir.path()
    }

    /// A snapshot of every typed broadcaster observation so far.
    pub fn events(&self) -> Vec<MockEvent> {
        self.events.lock().clone()
    }

    /// Clears the recorded [`MockEvent`]s.
    pub fn clear_events(&self) {
        self.events.lock().clear();
    }

    /// The typed outcome of the contract call answered by `send_hash`, if its receive block
    /// has been produced.
    pub fn contract_call_result(&self, send_hash: Hash) -> Option<ContractCallResult> {
        self.contract_results.lock().get(&send_hash).cloned()
    }

    fn record(&self, event: MockEvent) {
        self.events.lock().push(event);
    }

    /// Runs `f` with this mock's per-instance logger active on the current thread.
    fn with_logs<F, R>(&self, f: F) -> R
    where
        F: FnOnce() -> R,
    {
        zenon_common::logs::with_logger(Arc::clone(&self.logger), f)
    }

    /// Runs a future on the mock's dedicated runtime without panicking even if the caller is
    /// already executing inside another Tokio runtime.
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
            // Stop pillar managers and the subscribe hook inside the dedicated runtime (never
            // calling block_on from another Tokio worker thread).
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
        self.logger.flush();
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

    fn create_momentum(&self, build: &BuildMomentum<'_>) {
        self.with_logs(|| {
            // v2 order (as the protocol broadcaster): insert the momentum, then advance the
            // coalesced chain cache, which must align with the new frontier.
            let insert = self.chain.acquire_insert("mock-zenon create-momentum");
            let Some((momentum_transaction, detailed)) = build() else {
                return;
            };
            let momentum = momentum_transaction.momentum.clone();
            let changes_for_cache = momentum_transaction.changes.clone();
            if let Err(err) = self
                .chain
                .add_momentum_transaction(&insert, momentum_transaction)
            {
                panic!("failed to insert own momentum. reason:{err}");
            }
            if let Err(err) =
                self.chain
                    .update_cache(&insert, &detailed, changes_for_cache.as_ref())
            {
                panic!("failed to insert own momentum to chain cache. reason:{err}");
            }
            insert.unlock();
            for block in &momentum.content {
                zenon_common::zinfo!(
                    target: targets::ZENON,
                    momentum_height = momentum.height,
                    identifier = ?block,
                    "added block to momentum"
                );
            }
            self.record(MockEvent::MomentumInserted {
                identifier: momentum.identifier(),
                producer: momentum.producer(),
                blocks: momentum.content.len(),
            });
        });
    }

    fn create_account_block(
        &self,
        transaction: AccountBlockTransaction,
        insert: &InsertAccountBlock<'_>,
    ) -> Result<(), ChainError> {
        self.with_logs(|| {
            let block = &transaction.block;
            let header = block.header();
            let (block_type, to_address) = (block.block_type, block.to_address);
            let data = block.data.clone();

            if let Some(held) = *self.fail_insert_for.lock() {
                if block.address == held {
                    let err = ChainError::Other(format!("injected insert failure for {held}"));
                    self.record(MockEvent::AccountBlockRejected {
                        header,
                        block_type,
                        to_address,
                        reason: err.to_string(),
                    });
                    return Err(err);
                }
            }

            let mut peer_first_for = self.peer_inserts_first_for.lock();
            let peer_first = peer_first_for.take_if(|address| *address == header.address);
            drop(peer_first_for);
            if peer_first.is_some() {
                self.insert_into_pool(transaction.clone())
                    .expect("peer's copy");
            }
            let res = insert(transaction);

            match &res {
                Ok(()) => {
                    zenon_common::zinfo!(
                        target: targets::ZENON,
                        identifier = ?header,
                        "inserted block"
                    );
                    self.record(MockEvent::AccountBlockInserted {
                        header,
                        block_type,
                        to_address,
                        data,
                    });
                }
                Err(e) => {
                    zenon_common::zerror!(
                        target: targets::ZENON,
                        reason = %e,
                        identifier = ?header,
                        "failed to insert own account-block."
                    );
                    self.record(MockEvent::AccountBlockRejected {
                        header,
                        block_type,
                        to_address,
                        reason: e.to_string(),
                    });
                }
            }
            res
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
        // Start the subscribe server and pillars on the mock's dedicated runtime so their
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

    fn chain(&self) -> Arc<Chain> {
        Arc::clone(&self.chain)
    }

    fn consensus(&self) -> Arc<dyn Consensus> {
        Arc::clone(&self.consensus) as Arc<dyn Consensus>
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
/// callers honor `fail_insert_for` and contract-call tracking without an `Arc` cycle.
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

    fn create_momentum(&self, build: &BuildMomentum<'_>) {
        if let Some(m) = self.0.upgrade() {
            m.create_momentum(build);
        }
    }

    fn create_account_block(
        &self,
        transaction: AccountBlockTransaction,
        insert: &InsertAccountBlock<'_>,
    ) -> Result<(), ChainError> {
        if let Some(m) = self.0.upgrade() {
            m.create_account_block(transaction, insert)
        } else {
            Ok(())
        }
    }
}

impl MockZenon for MockZenonImpl {
    fn stop_panic(&self) {
        self.with_logs(|| {
            zenon_common::zdebug!(target: targets::ZENON, "finished");
        });
        fail_if_err(self.stop_sync());
    }

    fn insert_new_momentum(&self) {
        let start_time = self.frontier_time() + Duration::from_secs(10);
        self.run_next_slot(start_time);
    }

    fn insert_momentums_to(&self, target_height: u64) {
        let current_height = fail_if_err(
            self.chain
                .get_frontier_momentum_store()
                .expect("frontier momentum store missing")
                .identifier(),
        )
        .height;
        for _ in (current_height + 1)..=target_height {
            self.insert_new_momentum();
        }
    }

    fn call_contract(&self, mut template: AccountBlock) -> Expecter {
        template.block_type = BLOCK_TYPE_USER_SEND;
        if !is_embedded_address(template.to_address) {
            panic!(
                "Unable to CallContract for block {template:?}. Reason: ToAddress is not a contract address"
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
                Some(ContractCallResult { error: None, .. }) => Ok(String::new()),
                Some(ContractCallResult {
                    error: Some(err), ..
                }) => Err(err.clone()),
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
        let res = self.with_logs(|| {
            self.supervisor
                .generate_from_template(&mut template, Some(as_sign_func(&sign)))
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
                fail_if_err(self.create_account_block(tx, &|tx| self.insert_into_pool(tx)));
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
        let tx = fail_if_err(self.with_logs(|| {
            self.supervisor
                .generate_from_template(&mut template, Some(as_sign_func(&sign)))
        }));
        let header = tx.block.header();
        match self.create_account_block(tx, &|tx| self.insert_into_pool(tx)) {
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
        let res = self.with_logs(|| {
            self.supervisor
                .generate_from_template(&mut tmpl, Some(as_sign_func(&sign)))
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
                fail_if_err(self.create_account_block(tx, &|tx| self.insert_into_pool(tx)));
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
        self.log_sink.savers.write().push(saver.clone());
        let logger = Arc::clone(&self.logger);
        Expecter::late_caller(move || {
            logger.flush();
            Ok(saver.contents())
        })
    }

    fn expect_balance(&self, address: Address, standard: ZenonTokenStandard, expected: i64) {
        let amount = fail_if_err(
            self.chain
                .get_frontier_account_store(address)
                .get_balance(standard),
        );
        expect_amount(&amount, &U256::from(expected as u64));
    }

    fn expect_cache_fused_amount(&self, address: Address, expected: i64) {
        let cache_store = self
            .chain
            .get_frontier_cache_store()
            .expect("frontier cache store missing");
        let amount = fail_if_err(cache_store.get_stake_beneficial_amount(address));
        expect_amount(&amount, &U256::from(expected as u64));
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
    use zenon_abi::constants::ERR_DATA_NON_EXISTENT;
    use zenon_abi::definition::{
        get_ptlc_info, get_ptlc_unlock_message, DefinitionError, ABI_COMMON, ABI_PILLARS,
        ABI_PLASMA, ABI_PTLC, ABI_SPORK, COLLECT_REWARD_METHOD_NAME, CREATE_PTLC_METHOD_NAME,
        DEPOSIT_QSR_METHOD_NAME, FUSE_METHOD_NAME, POINT_TYPE_ED25519, SPORK_ACTIVATE_METHOD_NAME,
        SPORK_CREATE_METHOD_NAME, UNLOCK_PTLC_METHOD_NAME, UPDATE_METHOD_NAME,
    };
    use zenon_chain::Genesis as _;
    use zenon_common::errors::expect_bytes;
    use zenon_common::math::WireInt;
    use zenon_common::params::SporkKind;
    use zenon_common::types::{
        ACCELERATOR_CONTRACT, LIQUIDITY_CONTRACT, PILLAR_CONTRACT, PLASMA_CONTRACT, PTLC_CONTRACT,
        QSR_TOKEN_STANDARD, SENTINEL_CONTRACT, SPORK_CONTRACT, STAKE_CONTRACT, ZERO_ADDRESS,
        ZNN_TOKEN_STANDARD,
    };
    use zenon_nom::BLOCK_TYPE_CONTRACT_RECEIVE;
    use zenon_vm::verifier::VerifierError;

    /// The send block `address` just published (its account-chain frontier).
    fn last_send(z: &MockZenonImpl, address: Address) -> AccountBlock {
        z.chain()
            .get_frontier_account_store(address)
            .frontier()
            .expect("frontier lookup")
            .expect("account chain")
    }

    /// The contract-receive block on chain answering `send_hash`.
    fn receive_of(z: &MockZenonImpl, send_hash: Hash) -> AccountBlock {
        z.chain()
            .get_frontier_momentum_store()
            .expect("frontier store")
            .get_block_which_receives(send_hash)
            .expect("receive lookup")
            .expect("send was received")
    }

    // `MockNode` records the typed receipt the producer's single auto-receive execution
    // returned (v2 §7.3 #6), for a failing and a succeeding contract method.
    #[test]
    fn call_contract_records_the_producers_execution_receipt() {
        let z = MockZenonImpl::new();

        let failing = z.call_contract(AccountBlock {
            address: g::USER1.address,
            to_address: PILLAR_CONTRACT,
            data: ABI_PILLARS
                .pack_method(COLLECT_REWARD_METHOD_NAME, &[])
                .unwrap(),
            ..AccountBlock::default()
        });
        let failing_send = last_send(&z, g::USER1.address);
        let succeeding = z.call_contract(AccountBlock {
            address: g::USER1.address,
            to_address: PLASMA_CONTRACT,
            data: ABI_PLASMA
                .pack_method(FUSE_METHOD_NAME, &[AbiValue::Address(g::USER1.address)])
                .unwrap(),
            token_standard: QSR_TOKEN_STANDARD,
            amount: WireInt::from(10 * g::ZEXP),
            ..AccountBlock::default()
        });
        let succeeding_send = last_send(&z, g::USER1.address);
        assert!(z.contract_call_result(failing_send.hash).is_none());
        z.insert_momentums_to(5);

        failing.expect_error(Some(&VmError::NothingToWithdraw.to_string()));
        let result = z
            .contract_call_result(failing_send.hash)
            .expect("receipt of the failing call");
        assert_eq!(
            result,
            ContractCallResult {
                receipt: ExecutionReceipt {
                    send_hash: failing_send.hash,
                    receive_hash: Some(receive_of(&z, failing_send.hash).hash),
                    vm_error: Some(VmError::NothingToWithdraw),
                },
                error: Some(VmError::NothingToWithdraw.to_string()),
            }
        );

        succeeding.expect_error(None);
        let result = z
            .contract_call_result(succeeding_send.hash)
            .expect("receipt of the succeeding call");
        assert_eq!(
            result,
            ContractCallResult {
                receipt: ExecutionReceipt {
                    send_hash: succeeding_send.hash,
                    receive_hash: Some(receive_of(&z, succeeding_send.hash).hash),
                    vm_error: None,
                },
                error: None,
            }
        );
        z.stop_panic();
    }

    fn momentum_heights(events: &[MockEvent]) -> Vec<u64> {
        events
            .iter()
            .filter_map(|e| match e {
                MockEvent::MomentumInserted { identifier, .. } => Some(identifier.height),
                _ => None,
            })
            .collect()
    }

    /// Index of the `MomentumInserted` event for `height`.
    fn momentum_index(events: &[MockEvent], height: u64) -> usize {
        events
            .iter()
            .position(|e| {
                matches!(e, MockEvent::MomentumInserted { identifier, .. } if identifier.height == height)
            })
            .unwrap_or_else(|| panic!("no momentum at height {height} in {events:?}"))
    }

    /// Contract-receive blocks inserted (or rejected) for embedded contracts, in event order.
    fn contract_receives(events: &[MockEvent]) -> Vec<(Address, bool)> {
        events
            .iter()
            .filter_map(|e| match e {
                MockEvent::AccountBlockInserted {
                    header, block_type, ..
                } if *block_type == BLOCK_TYPE_CONTRACT_RECEIVE => Some((header.address, true)),
                MockEvent::AccountBlockRejected {
                    header, block_type, ..
                } if *block_type == BLOCK_TYPE_CONTRACT_RECEIVE => Some((header.address, false)),
                _ => None,
            })
            .collect()
    }

    /// `Update()` sends inserted for embedded contracts, as `(sender, contract)` in event order.
    fn update_sends(events: &[MockEvent]) -> Vec<(Address, Address)> {
        let update = ABI_COMMON
            .pack_method(UPDATE_METHOD_NAME, &[])
            .expect("pack Update");
        events
            .iter()
            .filter_map(|e| match e {
                MockEvent::AccountBlockInserted {
                    header,
                    block_type,
                    to_address,
                    data,
                } if *block_type == BLOCK_TYPE_USER_SEND && *data == update => {
                    Some((header.address, *to_address))
                }
                _ => None,
            })
            .collect()
    }

    fn producer_of(events: &[MockEvent], height: u64) -> Address {
        match &events[momentum_index(events, height)] {
            MockEvent::MomentumInserted { producer, .. } => *producer,
            _ => unreachable!("momentum_index returns a MomentumInserted event"),
        }
    }

    /// Port of Go `TestStateGenesis` (`zenon/mock/zenon_test.go:15-31`).
    #[test]
    fn test_state_genesis() {
        let z = new_mock_zenon();

        let store = z
            .chain()
            .get_frontier_momentum_store()
            .expect("frontier momentum store");
        expect_bytes(
            store
                .identifier()
                .expect("frontier identifier")
                .hash
                .bytes(),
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
    ///
    /// The Go test compares the pillar log; pillar workers log from their own blocking threads,
    /// so the same observations are asserted on the mock's typed broadcaster journal: who
    /// produced every momentum, when the embedded-contract `Update()` sends and their
    /// auto-receives were inserted, and that there is no Accelerator update before its spork.
    #[test]
    fn test_state_producer() {
        let params = ProtocolParams::alphanet().with_update_min_num_momentums(5);
        let z = new_mock_zenon_with_params(params);

        z.insert_momentums_to(10);
        let events = z.events();

        // "producing momentum" / "broadcasting own momentum" for heights 2..=10.
        assert_eq!(momentum_heights(&events), (2..=10).collect::<Vec<_>>());
        let a = Address::parse("z1qz8v73ea2vy2rrlq7skssngu8cm8mknjjkr2ju").unwrap();
        let b = Address::parse("z1qqc8hqalt8je538849rf78nhgek30axq8h0g69").unwrap();
        let c = Address::parse("z1qqq43dyrswfehx9w9td43exflqzcxrt7g6alah").unwrap();
        let producers: Vec<Address> = (2..=10).map(|h| producer_of(&events, h)).collect();
        assert_eq!(producers, vec![a, b, a, a, c, a, a, a, b]);

        // "producing block to update embedded-contract": the first slot after momentum 5 sends
        // `Update()` to Pillar, Stake, Sentinel and Liquidity before it makes momentum 6; the
        // Accelerator has none before its spork.
        let updates = update_sends(&events);
        assert_eq!(
            updates,
            vec![
                (c, PILLAR_CONTRACT),
                (c, STAKE_CONTRACT),
                (c, SENTINEL_CONTRACT),
                (c, LIQUIDITY_CONTRACT),
            ]
        );
        let (m5, m6, m7) = (
            momentum_index(&events, 5),
            momentum_index(&events, 6),
            momentum_index(&events, 7),
        );
        let first_update = events
            .iter()
            .position(|e| matches!(e, MockEvent::AccountBlockInserted { block_type, .. } if *block_type == BLOCK_TYPE_USER_SEND))
            .expect("update send");
        assert!(m5 < first_update && first_update < m6);

        // "generated embedded-block" / "created autoreceive-block": the next slot auto-receives
        // every update, in contract order, before it makes momentum 7.
        assert_eq!(
            contract_receives(&events),
            vec![
                (PILLAR_CONTRACT, true),
                (SENTINEL_CONTRACT, true),
                (STAKE_CONTRACT, true),
                (LIQUIDITY_CONTRACT, true),
            ]
        );
        let first_receive = events
            .iter()
            .position(|e| matches!(e, MockEvent::AccountBlockInserted { block_type, .. } if *block_type == BLOCK_TYPE_CONTRACT_RECEIVE))
            .expect("auto-receive");
        assert!(m6 < first_receive && first_receive < m7);
        assert!(!events
            .iter()
            .any(|e| matches!(e, MockEvent::AccountBlockRejected { .. })));

        // Before its spork the Accelerator contract has no `Update()` method, so such a block can't
        // be generated.
        z.insert_send_block(
            AccountBlock {
                address: g::USER1.address,
                to_address: ACCELERATOR_CONTRACT,
                data: ABI_COMMON
                    .pack_method(UPDATE_METHOD_NAME, &[])
                    .expect("pack Update"),
                ..AccountBlock::default()
            },
            Some("method not found in the abi"),
            SKIP_VM_CHANGES,
        );
        assert_eq!(
            z.chain()
                .get_frontier_momentum_store()
                .unwrap()
                .identifier()
                .unwrap()
                .height,
            10
        );

        z.stop_panic();
    }

    /// Port of Go `TestProducerContinuesAfterFailedContractInsert`
    /// (`zenon/mock/zenon_test.go:106-136`), asserted on the typed broadcaster journal.
    #[test]
    fn test_producer_continues_after_failed_contract_insert() {
        let params = ProtocolParams::alphanet().with_update_min_num_momentums(5);
        let z = new_mock_zenon_with_params(params);
        z.insert_momentums_to(6); // warm-up: the next slot receives the updates of this one

        z.hold_inserts_for(Some(PILLAR_CONTRACT));
        z.clear_events();

        z.insert_new_momentum();
        let events = z.events();

        assert_eq!(momentum_heights(&events), vec![7]);
        // "unable to insert autoreceive block for contract" for the Pillar contract, while the
        // other contracts (sentinel, stake, liquidity) STILL succeed in the same round; the
        // Pillar contract is retried once more on the next pass of the round.
        assert_eq!(
            contract_receives(&events),
            vec![
                (PILLAR_CONTRACT, false),
                (SENTINEL_CONTRACT, true),
                (STAKE_CONTRACT, true),
                (LIQUIDITY_CONTRACT, true),
                (PILLAR_CONTRACT, false),
            ]
        );
        let injected = format!("injected insert failure for {PILLAR_CONTRACT}");
        for e in &events {
            if let MockEvent::AccountBlockRejected { reason, .. } = e {
                assert_eq!(reason, &injected);
            }
        }
        // "producing block to update embedded-contract" for the Pillar contract (whose update
        // was never received) after the failed inserts.
        let producer = producer_of(&events, 7);
        assert_eq!(update_sends(&events), vec![(producer, PILLAR_CONTRACT)]);

        z.stop_panic();
    }

    /// A peer's copy of a contract receive that comes first counts as nothing to receive, so the
    /// contract is tried again only if another one received something in between. This is what
    /// `AutoReceiver.GenerateRoundRobin` (go-zenon-v1 `internal/pillar/updater.go`) does.
    #[test]
    fn test_producer_after_a_peer_inserted_the_same_receive() {
        let amount = WireInt::from_u64(10 * 100_000_000);
        for other_contract_has_work in [false, true] {
            let z = new_mock_zenon();
            z.insert_new_momentum();
            for _ in 0..3 {
                z.insert_send_block(
                    AccountBlock {
                        address: g::USER1.address,
                        to_address: PLASMA_CONTRACT,
                        token_standard: QSR_TOKEN_STANDARD,
                        amount: amount.clone(),
                        data: ABI_PLASMA
                            .pack_method(FUSE_METHOD_NAME, &[AbiValue::Address(g::USER1.address)])
                            .unwrap(),
                        ..AccountBlock::default()
                    },
                    None,
                    SKIP_VM_CHANGES,
                );
            }
            if other_contract_has_work {
                z.insert_send_block(
                    AccountBlock {
                        address: g::USER1.address,
                        to_address: PILLAR_CONTRACT,
                        token_standard: QSR_TOKEN_STANDARD,
                        amount: amount.clone(),
                        data: ABI_COMMON
                            .pack_method(DEPOSIT_QSR_METHOD_NAME, &[])
                            .unwrap(),
                        ..AccountBlock::default()
                    },
                    None,
                    SKIP_VM_CHANGES,
                );
            }
            z.insert_new_momentum();
            z.clear_events();
            z.peer_inserts_first(PLASMA_CONTRACT);
            z.insert_new_momentum();

            let mut expected = vec![(PLASMA_CONTRACT, false)];
            if other_contract_has_work {
                expected.extend([
                    (PILLAR_CONTRACT, true),
                    (PLASMA_CONTRACT, true),
                    (PLASMA_CONTRACT, true),
                ]);
            }
            assert_eq!(contract_receives(&z.events()), expected);
            z.stop_panic();
        }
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
        let frontier = store.identifier().unwrap().height;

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
    /// with zero global spork mutation.
    #[test]
    fn test_ptlc_delayed_receive_keeps_confirming_momentum() {
        let create_spork = || AccountBlock {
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
        };
        // First determine the deterministic create-spork block hash on a throwaway mock
        // (zero globals touched), then construct the test mock with PtlcSpork mapped to it.
        let ptlc_spork_hash = {
            let probe = new_mock_zenon();
            let create = probe
                .insert_send_block(create_spork(), None, SKIP_VM_CHANGES)
                .expect("create spork block");
            let h = create.hash;
            probe.stop_panic();
            h
        };

        let params =
            ProtocolParams::alphanet().with_spork_override(SporkKind::Ptlc, ptlc_spork_hash);
        let z = new_mock_zenon_with_params(params);

        let create = z
            .insert_send_block(create_spork(), None, SKIP_VM_CHANGES)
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
            let store = z.chain().get_frontier_account_store(PTLC_CONTRACT);
            match get_ptlc_info(&store.storage(), id) {
                Ok(_) => true,
                Err(DefinitionError::Vm(ERR_DATA_NON_EXISTENT)) => false,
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
                    amount: WireInt::from(10 * g::ZEXP),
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
        let applied = z.supervisor().apply_block(&mut forged);
        insert.unlock();
        let Err(err) = applied else {
            panic!("forged late MA must be rejected");
        };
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
            .create_account_block(
                AccountBlockTransaction {
                    block: dummy,
                    changes: None,
                },
                &|_| panic!("held back"),
            )
            .expect_err("broadcaster() must honor hold_inserts_for");
        assert!(err.to_string().contains("injected insert failure"));
        assert!(matches!(
            z.events().last(),
            Some(MockEvent::AccountBlockRejected { header, .. }) if header.address == target_addr
        ));
        z.hold_inserts_for(None);

        // Dropping `z` without explicit `stop_panic()` must run Drop and clean up its store dir.
        let store_path = z.store_dir().to_path_buf();
        assert!(store_path.exists());
        drop(z);
        assert!(
            !store_path.exists(),
            "Drop must clean up the MockZenonImpl store directory when strong_count reaches 0"
        );
    }

    // `SporkActivationListener` (wired by `ZenonImpl::set_libp2p_switcher`) stays silent while
    // the Libp2pSpork is only created, and wakes the P2P switcher through
    // `SwitcherServer::notify_activation` once the spork is active on the chain.
    #[test]
    fn spork_activation_listener_notifies_switcher_once_active() {
        use crate::zenon::zenon::SporkActivationListener;
        use zenon_chain::MomentumEventListener;
        use zenon_p2p::switcher::{SwitcherConfig, SwitcherServer};

        let create_spork = || AccountBlock {
            address: g::SPORK.address,
            to_address: SPORK_CONTRACT,
            data: ABI_SPORK
                .pack_method(
                    SPORK_CREATE_METHOD_NAME,
                    &[
                        AbiValue::String("spork-libp2p".into()),
                        AbiValue::String("activate spork for libp2p".into()),
                    ],
                )
                .expect("pack CreateSpork"),
            ..AccountBlock::default()
        };
        let spork_hash = {
            let probe = new_mock_zenon();
            let create = probe
                .insert_send_block(create_spork(), None, SKIP_VM_CHANGES)
                .expect("create spork block");
            let h = create.hash;
            probe.stop_panic();
            h
        };
        let params = ProtocolParams::alphanet().with_spork_override(SporkKind::Libp2p, spork_hash);
        let z = new_mock_zenon_with_params(params.clone());

        let notify = Arc::new(tokio::sync::Notify::new());
        let switcher = SwitcherServer::new(SwitcherConfig {
            activation_notify: Some(Arc::clone(&notify)),
            ..SwitcherConfig::default()
        });
        let listener = SporkActivationListener::new(&z.chain(), params.spork_ids.libp2p, &switcher);
        z.chain()
            .register(Arc::clone(&listener) as Arc<dyn MomentumEventListener>);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("runtime");
        let mut notified = std::pin::pin!(notify.notified());
        notified.as_mut().enable();

        let create = z
            .insert_send_block(create_spork(), None, SKIP_VM_CHANGES)
            .expect("create spork");
        assert_eq!(create.hash, spork_hash);
        z.insert_new_momentum();
        assert!(
            !listener.fired(),
            "a created but inactive spork must not wake the switcher"
        );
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
        assert!(
            z.chain().is_spork_active(&params.spork_ids.libp2p),
            "test setup: the spork is active"
        );
        assert!(listener.fired(), "the active spork fires the listener");
        let woke = rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(5), notified)
                .await
                .is_ok()
        });
        assert!(woke, "the switcher's activation watcher was notified");

        z.stop_panic();
    }

    // `Zenon::start` attaches the spork listener with `attach_spork_listener`, which checks the
    // stored frontier once: a Libp2pSpork that is ALREADY active when the node starts wakes the
    // P2P switcher immediately, without waiting for another momentum.
    #[test]
    fn spork_listener_attached_at_start_fires_for_an_already_active_spork() {
        use crate::zenon::zenon::{attach_spork_listener, SporkActivationListener};
        use zenon_p2p::switcher::{SwitcherConfig, SwitcherServer};

        let create_spork = || AccountBlock {
            address: g::SPORK.address,
            to_address: SPORK_CONTRACT,
            data: ABI_SPORK
                .pack_method(
                    SPORK_CREATE_METHOD_NAME,
                    &[
                        AbiValue::String("spork-libp2p".into()),
                        AbiValue::String("activate spork for libp2p".into()),
                    ],
                )
                .expect("pack CreateSpork"),
            ..AccountBlock::default()
        };
        let spork_hash = {
            let probe = new_mock_zenon();
            let create = probe
                .insert_send_block(create_spork(), None, SKIP_VM_CHANGES)
                .expect("create spork block");
            let h = create.hash;
            probe.stop_panic();
            h
        };
        let params = ProtocolParams::alphanet().with_spork_override(SporkKind::Libp2p, spork_hash);
        let z = new_mock_zenon_with_params(params.clone());
        let create = z
            .insert_send_block(create_spork(), None, SKIP_VM_CHANGES)
            .expect("create spork");
        assert_eq!(create.hash, spork_hash);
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
        assert!(
            z.chain().is_spork_active(&params.spork_ids.libp2p),
            "test setup: the spork is active before the listener exists"
        );

        let notify = Arc::new(tokio::sync::Notify::new());
        let switcher = SwitcherServer::new(SwitcherConfig {
            activation_notify: Some(Arc::clone(&notify)),
            ..SwitcherConfig::default()
        });
        let listener = SporkActivationListener::new(&z.chain(), params.spork_ids.libp2p, &switcher);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("runtime");
        let mut notified = std::pin::pin!(notify.notified());
        notified.as_mut().enable();

        assert!(!listener.fired());
        attach_spork_listener(&z.chain(), &listener);
        assert!(
            listener.fired(),
            "start must check the stored frontier, not only later momentums"
        );
        let woke = rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(5), notified)
                .await
                .is_ok()
        });
        assert!(woke, "the switcher was notified at start");

        z.stop_panic();
    }
}
