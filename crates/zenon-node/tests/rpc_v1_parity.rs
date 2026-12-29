//! Byte-for-byte JSON-RPC parity with go-zenon-v1 (`testdata/vectors/rpc_v1_*.json`).
//!
//! `tools/rpc-oracle-v1` lets the real go-zenon-v1 node commit a chain and records the raw
//! responses of its RPC server together with every momentum and its state patch. This suite
//! commits the same momentums and patches to a zenon-rs chain, sends the same raw requests and
//! compares the raw response bytes. Nothing is parsed before comparing: key order, escaping,
//! number formatting, error codes and messages are all part of the contract.

#[path = "rpc_v1_parity/ended.rs"]
mod ended;
#[path = "rpc_v1_parity/framing.rs"]
mod framing;
#[path = "rpc_v1_parity/http.rs"]
mod http;
#[path = "rpc_v1_parity/panics.rs"]
mod panics;
#[path = "rpc_v1_parity/ws.rs"]
mod ws;

use std::collections::BTreeMap;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use zenon_chain::{Chain, ChainError, Genesis};
use zenon_common::cancel::CancellationToken;
use zenon_common::encoding::hex::{decode_hex, encode_hex};
use zenon_common::fs_lock::ScratchDir;
use zenon_common::metadata;
use zenon_common::params::ProtocolParams;
use zenon_common::types::{Address, Hash};
use zenon_consensus::{Consensus, ConsensusImpl};
use zenon_node::node::register_apis_from_whitelist;
use zenon_node::rpc::api::stats::remote_host;
use zenon_node::rpc::server::RpcContext;
use zenon_node::rpc::subscribe::SubscribeServer;
use zenon_node::rpc::{get_public_apis, Api, Server};
use zenon_node::zenon::{BoxFuture, SubscribeHook, Zenon, ZenonConfig, ZenonError};
use zenon_nom::{
    deserialize_account_block, deserialize_momentum, AccountBlockTransaction, Momentum,
    MomentumTransaction,
};
use zenon_p2p::discover::{Node as P2pNode, NodeId};
use zenon_p2p::{Cap, DiscReason, P2pError, Peer, RemoteAddr, Server as P2pServer};
use zenon_pillar::Manager as PillarManager;
use zenon_protocol::{
    Broadcaster, BuildMomentum, InsertAccountBlock, ProtocolManager, SyncInfo, SyncState,
};
use zenon_store::{FlushPolicy, Patch, StoreConfig, VersionedStore};
use zenon_vm::verifier::Verifier;
use zenon_vm::{new_supervisor_with_params, Supervisor};

// ---------------------------------------------------------------------------
// Vector files
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct VectorFile {
    scenarios: BTreeMap<String, Scenario>,
}

#[derive(Deserialize)]
struct Scenario {
    #[serde(default)]
    spork_address: String,
    momentums: Vec<CommittedMomentum>,
    #[serde(default)]
    pool: Option<Vec<PoolBlock>>,
    cases: Vec<Case>,
}

#[derive(Deserialize)]
struct CommittedMomentum {
    momentum: String,
    changes: String,
}

impl CommittedMomentum {
    fn transaction(&self) -> MomentumTransaction {
        MomentumTransaction::new(
            deserialize_momentum(&unhex(&self.momentum)).expect("momentum"),
            Patch::from_dump(&unhex(&self.changes)).expect("momentum patch"),
        )
    }
}

#[derive(Deserialize)]
struct PoolBlock {
    block: String,
    changes: String,
}

impl PoolBlock {
    fn transaction(&self) -> AccountBlockTransaction {
        AccountBlockTransaction::new(
            deserialize_account_block(&unhex(&self.block)).expect("pool block"),
            Patch::from_dump(&unhex(&self.changes)).expect("pool patch"),
        )
    }
}

#[derive(Deserialize)]
struct Case {
    #[serde(default)]
    request: String,
    #[serde(default)]
    request_hex: String,
    /// The default if zero.
    #[serde(default)]
    batch_response_budget: usize,
    /// The namespaces that the server was told to serve.
    #[serde(default)]
    endpoints: Vec<String>,
    #[serde(default)]
    response: String,
    #[serde(default)]
    response_hex: String,
    #[serde(default)]
    response_len: usize,
    #[serde(default)]
    response_sha256: String,
    #[serde(default)]
    no_reply: bool,
    /// How much of the scenario was committed and pooled when the request came. All of it if zero.
    #[serde(default)]
    momentums: usize,
    #[serde(default)]
    pool_blocks: usize,
}

impl Case {
    fn request_bytes(&self) -> Vec<u8> {
        if self.request_hex.is_empty() {
            self.request.clone().into_bytes()
        } else {
            unhex(&self.request_hex)
        }
    }

    /// `None` when `reply` is exactly what go-zenon-v1 answered, else what differs.
    fn mismatch(&self, reply: Option<&[u8]>) -> Option<String> {
        let Some(got) = reply else {
            return (!self.no_reply).then(|| format!("no reply, want {}", clip(&self.response)));
        };
        if self.no_reply {
            return Some(format!("want no reply, got {}", clip_bytes(got)));
        }
        if !self.response_sha256.is_empty() {
            let sum = encode_hex(&Sha256::digest(got));
            return (got.len() != self.response_len || sum != self.response_sha256).then(|| {
                format!(
                    "want {} bytes with SHA-256 {}, got {} bytes with {sum}: {}",
                    self.response_len,
                    self.response_sha256,
                    got.len(),
                    clip_bytes(got)
                )
            });
        }
        let want = if self.response_hex.is_empty() {
            // The build version and commit are this binary's own.
            let text = self
                .response
                .replace("v1.0.0-test", metadata::VERSION)
                .replace("deadbeef", metadata::commit_hash());
            text.into_bytes()
        } else {
            unhex(&self.response_hex)
        };
        if want == got {
            return None;
        }
        let at = want
            .iter()
            .zip(got.iter())
            .take_while(|(a, b)| a == b)
            .count();
        let from = at.saturating_sub(60);
        Some(format!(
            "differs at byte {at}\n    want …{}\n    got  …{}",
            clip_bytes(&want[from..]),
            clip_bytes(&got[from.min(got.len())..])
        ))
    }
}

fn clip(s: &str) -> String {
    clip_bytes(s.as_bytes())
}

fn clip_bytes(b: &[u8]) -> String {
    let text = String::from_utf8_lossy(&b[..b.len().min(260)]).into_owned();
    if b.len() > 260 {
        text + "…"
    } else {
        text
    }
}

fn unhex(s: &str) -> Vec<u8> {
    decode_hex(s).expect("vector hex")
}

fn load<T: DeserializeOwned>(name: &str) -> T {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/vectors")
        .join(name);
    let raw = std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    serde_json::from_slice(&raw).unwrap_or_else(|e| panic!("parse {}: {e}", path.display()))
}

// ---------------------------------------------------------------------------
// A node serving the committed chain
// ---------------------------------------------------------------------------

struct VectorGenesis {
    transaction: MomentumTransaction,
    spork_address: Option<Address>,
}

impl Genesis for VectorGenesis {
    fn chain_identifier(&self) -> u64 {
        self.transaction.momentum.chain_identifier
    }
    fn is_genesis_momentum(&self, hash: Hash) -> bool {
        hash == self.transaction.momentum.hash
    }
    fn get_genesis_momentum(&self) -> Momentum {
        self.transaction.momentum.clone()
    }
    fn get_genesis_transaction(&self) -> MomentumTransaction {
        self.transaction.clone()
    }
    fn get_spork_address(&self) -> Option<Address> {
        self.spork_address
    }
}

/// The peers `rpcTestEnv` reports on the Go side.
#[derive(Debug)]
struct VectorPeer {
    id: u8,
    addr: SocketAddr,
    name: &'static str,
}

impl fmt::Display for VectorPeer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name)
    }
}

impl Peer for VectorPeer {
    fn id(&self) -> NodeId {
        NodeId([self.id; 64])
    }
    fn name(&self) -> String {
        self.name.to_owned()
    }
    fn caps(&self) -> Vec<Cap> {
        Vec::new()
    }
    fn remote_addr(&self) -> RemoteAddr {
        RemoteAddr::Tcp(self.addr)
    }
    fn disconnect(&self, _reason: DiscReason) {}
}

struct VectorP2p;

impl P2pServer for VectorP2p {
    fn start(&self) -> zenon_node::zenon::BoxFuture<'_, Result<(), P2pError>> {
        Box::pin(async { Ok(()) })
    }
    fn stop(&self) -> zenon_node::zenon::BoxFuture<'_, ()> {
        Box::pin(async {})
    }
    fn peers(&self) -> Vec<Arc<dyn Peer>> {
        vec![
            Arc::new(VectorPeer {
                id: 0xab,
                addr: "10.0.0.2:35995".parse().expect("peer address"),
                name: "peer-1",
            }),
            Arc::new(VectorPeer {
                id: 0x01,
                addr: "[2001:db8::7]:35995".parse().expect("peer address"),
                name: "peer <2> & \u{2028}",
            }),
        ]
    }
    fn peer_count(&self) -> usize {
        2
    }
    fn add_peer(&self, _node: P2pNode) {}
    fn self_node(&self) -> P2pNode {
        P2pNode::new(NodeId([0xcd; 64]), IpAddr::V4(Ipv4Addr::LOCALHOST), 0, 0)
    }
}

/// There is no network to tell, and nothing produces.
struct VectorBroadcaster;

impl Broadcaster for VectorBroadcaster {
    fn sync_info(&self) -> SyncInfo {
        SyncInfo {
            state: SyncState::SyncDone,
            current_height: 7,
            target_height: 9,
        }
    }
    fn ready_to_produce(&self) -> bool {
        false
    }
    fn create_momentum(&self, _build: &BuildMomentum<'_>) {
        unreachable!("the vectors never produce")
    }
    fn create_account_block(
        &self,
        _transaction: AccountBlockTransaction,
        _insert: &InsertAccountBlock<'_>,
    ) -> Result<(), ChainError> {
        unreachable!("the vectors never produce")
    }
}

struct VectorNode {
    chain: Arc<Chain>,
    consensus: Arc<ConsensusImpl>,
    supervisor: Arc<Supervisor>,
    subscriptions: Arc<SubscribeServer>,
    _dir: ScratchDir,
}

impl VectorNode {
    fn replay(scenario: &Scenario) -> Arc<Self> {
        let pool_blocks = scenario.pool.iter().flatten().count();
        Self::replay_first(scenario, scenario.momentums.len(), pool_blocks)
    }

    /// Commits the first `momentums` of a scenario and puts its first `pool_blocks` in the pool.
    fn replay_first(scenario: &Scenario, momentums: usize, pool_blocks: usize) -> Arc<Self> {
        let dir = ScratchDir::new("zenon-rpc-v1").expect("scratch dir");
        let store = VersionedStore::open_mem(
            dir.path(),
            StoreConfig {
                hot_cache_bytes: 64 * 1024,
                redb_cache_bytes: 1024 * 1024,
                flush_policy: FlushPolicy {
                    max_count: 1,
                    ..FlushPolicy::default()
                },
                ..StoreConfig::default()
            },
        )
        .expect("store");

        let mut transactions = scenario.momentums[..momentums]
            .iter()
            .map(CommittedMomentum::transaction);
        let genesis = VectorGenesis {
            transaction: transactions.next().expect("genesis momentum"),
            spork_address: (!scenario.spork_address.is_empty()).then(|| {
                Address::from_bytes(&unhex(&scenario.spork_address)).expect("spork address")
            }),
        };
        let chain = Chain::new(store, "", false, Some(Arc::new(genesis)));
        chain.init().expect("chain init");
        {
            let guard = chain.acquire_insert("vectors");
            for transaction in transactions {
                let height = transaction.momentum.height;
                chain
                    .add_momentum_transaction(&guard, transaction)
                    .unwrap_or_else(|e| panic!("commit momentum {height}: {e}"));
            }
            for (i, pooled) in scenario.pool.iter().flatten().take(pool_blocks).enumerate() {
                chain
                    .force_add_account_block_transaction(&guard, pooled.transaction())
                    .unwrap_or_else(|e| panic!("pool block {i}: {e}"));
            }
        }

        let consensus = ConsensusImpl::from_chain(Arc::clone(&chain));
        let supervisor = Arc::new(new_supervisor_with_params(
            Some(Arc::clone(&chain)),
            Some(Arc::clone(&consensus) as Arc<dyn Consensus>),
            Arc::clone(chain.params()),
        ));
        let subscriptions = SubscribeServer::new(Arc::clone(&chain));
        subscriptions.init().expect("subscriptions init");
        subscriptions.start().expect("subscriptions start");
        Arc::new(Self {
            chain,
            consensus,
            supervisor,
            subscriptions,
            _dir: dir,
        })
    }

    fn commit(&self, momentum: &CommittedMomentum) {
        let guard = self.chain.acquire_insert("vectors");
        self.chain
            .add_momentum_transaction(&guard, momentum.transaction())
            .expect("commit momentum");
    }

    fn pool(&self, pooled: &PoolBlock) {
        let guard = self.chain.acquire_insert("vectors");
        self.chain
            .force_add_account_block_transaction(&guard, pooled.transaction())
            .expect("pool block");
    }

    fn apis(self: &Arc<Self>) -> Vec<Api> {
        let z: Arc<dyn Zenon> = Arc::clone(self) as Arc<dyn Zenon>;
        let p2p: Arc<dyn P2pServer> = Arc::new(VectorP2p);
        get_public_apis(&z, Some(p2p))
    }

    fn serve(self: &Arc<Self>) -> Arc<Server> {
        serve(&self.apis(), &[])
    }
}

impl Zenon for VectorNode {
    fn init(&self) -> Result<(), ZenonError> {
        Ok(())
    }
    fn start(&self) -> Result<(), ZenonError> {
        Ok(())
    }
    fn stop(&self) -> BoxFuture<'_, Result<(), ZenonError>> {
        Box::pin(async { Ok(()) })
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
        Arc::new(VectorBroadcaster)
    }
    fn supervisor(&self) -> Arc<Supervisor> {
        Arc::clone(&self.supervisor)
    }
    fn params(&self) -> Arc<ProtocolParams> {
        Arc::clone(self.chain.params())
    }
    fn subscribe_server(&self) -> Option<Arc<dyn SubscribeHook>> {
        Some(Arc::clone(&self.subscriptions) as Arc<dyn SubscribeHook>)
    }
}

fn serve(apis: &[Api], endpoints: &[String]) -> Arc<Server> {
    let server = Server::new();
    register_apis_from_whitelist(apis, endpoints, &server).expect("register namespaces");
    server
}

async fn ask(server: &Server, request: &[u8]) -> Option<Vec<u8>> {
    let mut reply = server
        .serve_single_request_bytes(RpcContext::new(CancellationToken::new()), request)
        .await?;
    // The transport ends each HTTP reply with a newline that the dispatcher does not write.
    if reply.ends_with(b"\n") {
        reply.pop();
    }
    Some(reply)
}

/// Sends every request of `scenario` and fails listing all differing responses.
async fn assert_scenario(file: &str, name: &str) {
    let vectors: VectorFile = load(file);
    let scenario = vectors
        .scenarios
        .get(name)
        .unwrap_or_else(|| panic!("{file} has no scenario {name}"));
    assert!(!scenario.cases.is_empty(), "{name} has no cases");
    let first = &scenario.cases[0];
    let node = if first.momentums == 0 {
        VectorNode::replay(scenario)
    } else {
        VectorNode::replay_first(scenario, first.momentums, first.pool_blocks)
    };
    let server = node.serve();

    let mut failures = Vec::new();
    let (mut momentums, mut pool_blocks) = (first.momentums, first.pool_blocks);
    for case in &scenario.cases {
        for momentum in &scenario.momentums[momentums..case.momentums] {
            node.commit(momentum);
        }
        for pooled in scenario
            .pool
            .iter()
            .flatten()
            .take(case.pool_blocks)
            .skip(pool_blocks)
        {
            node.pool(pooled);
        }
        (momentums, pool_blocks) = (case.momentums, case.pool_blocks);
        let request = case.request_bytes();
        let server = if case.endpoints.is_empty() {
            Arc::clone(&server)
        } else {
            serve(&node.apis(), &case.endpoints)
        };
        server.set_max_batch_response_bytes(case.batch_response_budget);
        if let Some(diff) = case.mismatch(ask(&server, &request).await.as_deref()) {
            failures.push(format!(
                "{} {:?}\n  {diff}",
                clip_bytes(&request),
                case.endpoints
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{name}: {} of {} responses differ from go-zenon-v1:\n{}",
        failures.len(),
        scenario.cases.len(),
        failures.join("\n")
    );
}

macro_rules! scenario_tests {
    ($file:literal: $($test:ident => $scenario:literal),+ $(,)?) => {
        $(
            #[tokio::test]
            async fn $test() {
                assert_scenario($file, $scenario).await;
            }
        )+

        #[test]
        fn every_recorded_scenario_is_replayed() {
            let recorded: Vec<String> = load::<VectorFile>($file).scenarios.into_keys().collect();
            let mut replayed = vec![$($scenario.to_owned()),+];
            replayed.sort();
            assert_eq!(recorded, replayed);
        }
    };
}

scenario_tests! { "rpc_v1_results.json":
    results_on_a_fresh_chain => "fresh",
    results_of_the_ledger_namespace => "ledger",
    results_without_a_lost_account_block => "lost_account_block",
    results_with_foreign_sends => "foreign_sends",
    results_of_the_embedded_namespaces => "embedded",
    results_under_dynamic_plasma => "dynamic_plasma",
    results_at_the_ends_of_the_plasma_prices => "plasma_prices",
    rankings_of_the_pillars_as_the_chain_grows => "pillar_ranking",
    results_cut_at_the_response_budget => "budget",
    results_of_publishing => "publish",
    results_of_publishing_after_sporks => "publish_after_sporks",
    results_of_publishing_a_token_of_the_pool => "publish_pooled_token",
    results_of_publishing_blocks_in_other_forms => "publish_forms",
    refusals_of_parameters => "params",
    results_around_the_limits => "ranges",
    replies_to_every_kind_of_envelope => "envelope",
    replies_to_batches => "batch",
    replies_with_other_namespaces => "namespaces",
    replies_to_batches_cut_at_the_response_budget => "batch_response_budget",
}

/// Port of Go `TestOversizedParamsArrayParityAcrossAllMethods`: whatever a method accepts, an
/// array of a hundred thousand arguments is refused with the same bytes as one of six.
#[tokio::test]
async fn every_method_refuses_a_long_array_like_a_short_one() {
    let vectors: VectorFile = load("rpc_v1_results.json");
    let scenario = &vectors.scenarios["params"];
    let mut methods = std::collections::BTreeSet::new();
    for case in &scenario.cases {
        let request = String::from_utf8_lossy(&case.request_bytes()).into_owned();
        let (_, rest) = request.split_once(r#""method":""#).expect("a method");
        let (method, _) = rest.split_once('"').expect("a method name");
        if !case.response.contains(r#""code":-32601"#) {
            methods.insert(method.to_owned());
        }
    }
    assert_eq!(methods.len(), 82);

    let server = VectorNode::replay(scenario).serve();
    let ask_with = |method: &str, arguments: usize| {
        let params = vec!["0"; arguments].join(",");
        let request =
            format!(r#"{{"jsonrpc":"2.0","id":7,"method":"{method}","params":[{params}]}}"#);
        let server = Arc::clone(&server);
        async move {
            let reply = ask(&server, request.as_bytes()).await.expect("reply");
            String::from_utf8(reply).expect("UTF-8")
        }
    };
    for method in &methods {
        let short = ask_with(method, 6).await;
        assert_eq!(ask_with(method, 100_000).await, short, "{method}");
        // Subscribing is refused over HTTP before its arguments are looked at.
        let refusal = if method == "ledger.subscribe" {
            "notifications not supported on HTTP"
        } else {
            "too many arguments, want at most "
        };
        assert!(short.contains(refusal), "{method}: {short}");
    }
}

#[derive(Deserialize)]
struct NetworkInfoVectors {
    request: String,
    without_p2p: String,
    remote_addrs: Vec<PeerIp>,
    tcp_addrs: Vec<PeerIp>,
}

#[derive(Deserialize)]
struct PeerIp {
    addr: String,
    ip: String,
}

#[tokio::test]
async fn network_info_of_a_node_without_p2p() {
    let vectors: NetworkInfoVectors = load("rpc_v1_network_info.json");
    let fresh = &load::<VectorFile>("rpc_v1_results.json").scenarios["fresh"];
    let z: Arc<dyn Zenon> = VectorNode::replay(fresh);
    let server = serve(&get_public_apis(&z, None), &[]);
    let reply = ask(&server, vectors.request.as_bytes()).await;
    let reply = String::from_utf8(reply.expect("reply")).expect("UTF-8");
    assert_eq!(reply, vectors.without_p2p);
}

#[test]
fn ip_reported_for_a_peer() {
    let vectors: NetworkInfoVectors = load("rpc_v1_network_info.json");
    let texts = vectors.remote_addrs.iter().map(|peer| {
        let addr = RemoteAddr::Custom {
            network: "any".to_owned(),
            addr: peer.addr.clone(),
        };
        (peer, addr)
    });
    let sockets = vectors.tcp_addrs.iter().map(|peer| {
        let addr = RemoteAddr::Tcp(peer.addr.parse().expect("socket address"));
        (peer, addr)
    });
    let wrong: Vec<String> = texts
        .chain(sockets)
        .filter(|(peer, addr)| remote_host(addr) != peer.ip)
        .map(|(peer, addr)| {
            format!(
                "{:?}: {:?}, not {:?}",
                peer.addr,
                remote_host(&addr),
                peer.ip
            )
        })
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
