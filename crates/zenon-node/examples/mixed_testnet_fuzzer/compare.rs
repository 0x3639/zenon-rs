//! Whole-answer comparison between the nodes of the net.
//!
//! After every phase the same questions go to every node, with the same request ids, and the
//! answers have to be the same byte for byte (HTTP status and the whole body). What is asked comes
//! from the chain itself: every momentum, every account that ever had a block or was sent one,
//! every block hash, every hash that could be the id of a contract entry, every call that was ever
//! made (for the price of a block), and a fixed set of wrong parameters for every method.
//!
//! An answer depends on the frontier, so a question counts as answered differently only when all
//! nodes had the same frontier before and after it. A difference that stays over
//! [`MAX_DIFFERENT_TRIPS`] momentums is a finding.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use tokio::time::sleep;
use zenon_common::types::Address;

use crate::cluster::{MixedCluster, NodeImpl};
use crate::rpc_client::{RpcClient, RpcMomentum};
use crate::shim::{join_all, Result};

/// Questions sent in one JSON-RPC batch.
const BATCH: usize = 48;
/// Momentums over which a difference has to stay before it is a finding.
const MAX_DIFFERENT_TRIPS: usize = 5;
/// Upper bound for one comparison.
const COMPARE_TIMEOUT: Duration = Duration::from_secs(420);
/// Every momentum is asked for in pages of this size.
const MOMENTUM_PAGE: u64 = 20;
/// Every account chain is asked for in pages of this size.
const BLOCK_PAGE: u64 = 40;

/// Every method that go-zenon-v1 registers (`internal/rpc/api_*.go`). The comparison fails when it
/// leaves one of them out.
const ALL_METHODS: &[&str] = &[
    "embedded.accelerator.getAll",
    "embedded.accelerator.getPhaseById",
    "embedded.accelerator.getPillarVotes",
    "embedded.accelerator.getProjectById",
    "embedded.accelerator.getVoteBreakdown",
    "embedded.bridge.getAllNetworks",
    "embedded.bridge.getAllUnsignedWrapTokenRequests",
    "embedded.bridge.getAllUnwrapTokenRequests",
    "embedded.bridge.getAllUnwrapTokenRequestsByToAddress",
    "embedded.bridge.getAllWrapTokenRequests",
    "embedded.bridge.getAllWrapTokenRequestsByToAddress",
    "embedded.bridge.getAllWrapTokenRequestsByToAddressNetworkClassAndChainId",
    "embedded.bridge.getBridgeInfo",
    "embedded.bridge.getFeeTokenPair",
    "embedded.bridge.getNetworkInfo",
    "embedded.bridge.getOrchestratorInfo",
    "embedded.bridge.getSecurityInfo",
    "embedded.bridge.getTimeChallengesInfo",
    "embedded.bridge.getUnwrapTokenRequestByHashAndLog",
    "embedded.bridge.getWrapTokenRequestById",
    "embedded.htlc.getById",
    "embedded.htlc.getProxyUnlockStatus",
    "embedded.liquidity.getFrontierRewardByPage",
    "embedded.liquidity.getLiquidityInfo",
    "embedded.liquidity.getLiquidityStakeEntriesByAddress",
    "embedded.liquidity.getSecurityInfo",
    "embedded.liquidity.getTimeChallengesInfo",
    "embedded.liquidity.getUncollectedReward",
    "embedded.pillar.checkNameAvailability",
    "embedded.pillar.getAll",
    "embedded.pillar.getByName",
    "embedded.pillar.getByOwner",
    "embedded.pillar.getDelegatedPillar",
    "embedded.pillar.getDepositedQsr",
    "embedded.pillar.getFrontierRewardByPage",
    "embedded.pillar.getPillarEpochHistory",
    "embedded.pillar.getPillarsHistoryByEpoch",
    "embedded.pillar.getQsrRegistrationCost",
    "embedded.pillar.getUncollectedReward",
    "embedded.plasma.get",
    "embedded.plasma.getEntriesByAddress",
    "embedded.plasma.getRequiredPoWForAccountBlock",
    "embedded.plasma.getVariables",
    "embedded.ptlc.getById",
    "embedded.ptlc.getReclaimLockById",
    "embedded.sentinel.getAllActive",
    "embedded.sentinel.getByOwner",
    "embedded.sentinel.getDepositedQsr",
    "embedded.sentinel.getFrontierRewardByPage",
    "embedded.sentinel.getUncollectedReward",
    "embedded.spork.getAll",
    "embedded.stake.getEntriesByAddress",
    "embedded.stake.getFrontierRewardByPage",
    "embedded.stake.getUncollectedReward",
    "embedded.swap.getAssets",
    "embedded.swap.getAssetsByKeyIdHash",
    "embedded.swap.getLegacyPillars",
    "embedded.token.getAll",
    "embedded.token.getByOwner",
    "embedded.token.getByZts",
    "ledger.getAccountBlockByHash",
    "ledger.getAccountBlocksByHeight",
    "ledger.getAccountBlocksByPage",
    "ledger.getAccountInfoByAddress",
    "ledger.getDetailedMomentumsByHeight",
    "ledger.getFrontierAccountBlock",
    "ledger.getFrontierMomentum",
    "ledger.getMomentumBeforeTime",
    "ledger.getMomentumByHash",
    "ledger.getMomentumsByHeight",
    "ledger.getMomentumsByPage",
    "ledger.getUnconfirmedBlocksByAddress",
    "ledger.getUnreceivedBlocksByAddress",
    "ledger.publishRawTransaction",
    "ledger.string",
    "ledger.subscribe",
    "ledger.unsubscribe",
    "rpc.modules",
    "stats.networkInfo",
    "stats.osInfo",
    "stats.processInfo",
    "stats.syncInfo",
];

/// Methods whose good answer describes the process and not the chain; [`compare_stats`] compares
/// them field by field.
const PROCESS_METHODS: &[&str] = &["stats.networkInfo", "stats.osInfo", "stats.processInfo"];

/// One question: a method and its parameters (`None` leaves `params` out of the request).
#[derive(Debug, Clone, PartialEq)]
pub struct Query {
    pub method: String,
    pub params: Option<Value>,
}

fn ask(method: &str, params: Value) -> Query {
    Query {
        method: method.to_owned(),
        params: Some(params),
    }
}

impl Query {
    fn request(&self, id: usize) -> Value {
        let mut req = json!({ "jsonrpc": "2.0", "id": id, "method": self.method });
        if let Some(params) = &self.params {
            req["params"] = params.clone();
        }
        req
    }
}

/// What the chain holds, read from the detailed momentums of one node.
#[derive(Debug, Default)]
pub struct ChainView {
    pub tip: u64,
    /// `(hash, timestamp)` of every momentum.
    pub momentums: Vec<(String, i64)>,
    /// Every address that has a block or was sent one, with the height of its last block.
    pub accounts: BTreeMap<String, u64>,
    /// Every account block, descendants included.
    pub blocks: BTreeSet<String>,
    /// Hashes of the sends to each embedded contract: the ids of its entries are among them.
    pub sends_to: BTreeMap<String, BTreeSet<String>>,
    /// One `data` (base64) for every method that was called on an address.
    pub calls: BTreeMap<(String, String), String>,
}

impl ChainView {
    fn add_block(&mut self, b: &Value) {
        let text = |k: &str| b.get(k).and_then(Value::as_str).unwrap_or_default();
        let (hash, address, to) = (text("hash"), text("address"), text("toAddress"));
        let data = text("data");
        let height = b.get("height").and_then(Value::as_u64).unwrap_or(0);
        self.blocks.insert(hash.to_owned());
        let last = self.accounts.entry(address.to_owned()).or_insert(0);
        *last = (*last).max(height);
        // User and contract sends (block types 2 and 4) name a receiver.
        if matches!(b.get("blockType").and_then(Value::as_u64), Some(2 | 4)) {
            self.accounts.entry(to.to_owned()).or_insert(0);
            if to.starts_with("z1qxemdedded") {
                self.sends_to
                    .entry(to.to_owned())
                    .or_default()
                    .insert(hash.to_owned());
            }
            // Eight base64 characters hold the four bytes of the method id.
            let method: String = data.chars().take(8).collect();
            self.calls
                .entry((to.to_owned(), method))
                .or_insert_with(|| data.to_owned());
        }
        if let Some(list) = b.get("descendantBlocks").and_then(Value::as_array) {
            for d in list {
                self.add_block(d);
            }
        }
    }

    /// Reads the whole chain of `rpc` up to its frontier.
    pub async fn read(rpc: &RpcClient) -> Result<Self> {
        let mut view = Self {
            tip: rpc.frontier_momentum().await?.height,
            ..Self::default()
        };
        let mut h = 1;
        while h <= view.tip {
            let count = MOMENTUM_PAGE.min(view.tip - h + 1);
            let page: Value = rpc
                .call("ledger.getDetailedMomentumsByHeight", json!([h, count]))
                .await?;
            let list = page
                .get("list")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            if list.is_empty() {
                bail!("{}: no detailed momentum at height {h}", rpc.name);
            }
            for item in &list {
                let m = item.get("momentum").cloned().unwrap_or_default();
                view.momentums.push((
                    m.get("hash")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    m.get("timestamp")
                        .and_then(Value::as_i64)
                        .unwrap_or_default(),
                ));
                if let Some(blocks) = item.get("blocks").and_then(Value::as_array) {
                    for b in blocks {
                        view.add_block(b);
                    }
                }
            }
            h += list.len() as u64;
        }
        Ok(view)
    }
}

/// Reads the whole list behind a paged method of `rpc`.
async fn list_of(rpc: &RpcClient, method: &str) -> Result<Vec<Value>> {
    let page: Value = rpc.call(method, json!([0, 1000])).await?;
    Ok(page
        .get("list")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default())
}

fn text_of(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// Wrong or odd parameters, put to every method. The refusals have to be the same text.
fn odd_params(method: &str) -> Vec<Option<Value>> {
    let mut all = vec![
        None,
        Some(Value::Null),
        Some(json!({})),
        Some(json!("x")),
        Some(json!([])),
        Some(json!([null])),
        Some(json!([null, null])),
        Some(json!([null, null, null, null, null])),
        Some(json!(["x", "y"])),
        Some(json!([-1, 2])),
        Some(json!([1.5, 2])),
        Some(json!([0, 1025])),
        Some(json!([18_446_744_073_709_551_615u64, 1])),
        Some(json!([true, {}, []])),
        Some(json!([["x"], ["y"]])),
        Some(json!([{ "address": 1 }])),
        Some(json!(["z1qxemdeddedxplasmaxxxxxxxxxxxxxxxxsctrz", 0, 1025])),
        Some(json!([1, 2, 3, 4, 5, 6, 7])),
    ];
    if PROCESS_METHODS.contains(&method) {
        // These three describe the process: `compare_stats` compares their good answers.
        all.retain(|p| !matches!(p, None | Some(Value::Null)) && p != &Some(json!([])));
    }
    all
}

/// Every question that the chain in `view` gives rise to.
async fn questions(
    cluster: &MixedCluster,
    rpc: &RpcClient,
    view: &ChainView,
) -> Result<Vec<Query>> {
    let mut q = Vec::new();
    let unknown = "00000000000000000000000000000000000000000000000000000000000000ff";

    // Ledger: the momentums.
    let mut h = 1;
    while h <= view.tip {
        q.push(ask(
            "ledger.getDetailedMomentumsByHeight",
            json!([h, MOMENTUM_PAGE]),
        ));
        h += MOMENTUM_PAGE;
    }
    h = 1;
    while h <= view.tip {
        q.push(ask("ledger.getMomentumsByHeight", json!([h, 100])));
        h += 100;
    }
    for (hash, ts) in &view.momentums {
        q.push(ask("ledger.getMomentumByHash", json!([hash])));
        q.push(ask("ledger.getMomentumBeforeTime", json!([ts])));
        q.push(ask("ledger.getMomentumBeforeTime", json!([ts + 1])));
    }
    q.push(ask("ledger.getMomentumByHash", json!([unknown])));
    for t in [0i64, 1, -5, i64::MAX, 4_000_000_000] {
        q.push(ask("ledger.getMomentumBeforeTime", json!([t])));
    }
    for page in [[0, 10], [1, 10], [0, 0], [3, 7], [1000, 100], [0, 1024]] {
        q.push(ask("ledger.getMomentumsByPage", json!(page)));
    }
    for range in [[view.tip, 5], [view.tip + 1, 5], [0, 5], [1, 0], [1, 1025]] {
        q.push(ask("ledger.getMomentumsByHeight", json!(range)));
        q.push(ask("ledger.getDetailedMomentumsByHeight", json!(range)));
    }
    q.push(ask("ledger.getFrontierMomentum", json!([])));
    q.push(ask("ledger.string", json!([])));
    q.push(ask("rpc.modules", json!([])));
    q.push(ask("stats.syncInfo", json!([])));

    // Ledger: every account block by its hash.
    for hash in &view.blocks {
        q.push(ask("ledger.getAccountBlockByHash", json!([hash])));
    }
    q.push(ask("ledger.getAccountBlockByHash", json!([unknown])));

    // Every account, with the ones of the harness that have no block yet.
    let mut accounts = view.accounts.clone();
    for a in cluster.test_addresses() {
        accounts.entry(a.to_string()).or_insert(0);
    }
    accounts.entry(Address::ZERO.to_string()).or_insert(0);
    for (a, last) in &accounts {
        for method in [
            "ledger.getAccountInfoByAddress",
            "ledger.getFrontierAccountBlock",
            "embedded.pillar.getDepositedQsr",
            "embedded.pillar.getUncollectedReward",
            "embedded.pillar.getByOwner",
            "embedded.pillar.getDelegatedPillar",
            "embedded.plasma.get",
            "embedded.sentinel.getByOwner",
            "embedded.sentinel.getDepositedQsr",
            "embedded.sentinel.getUncollectedReward",
            "embedded.stake.getUncollectedReward",
            "embedded.liquidity.getUncollectedReward",
            "embedded.htlc.getProxyUnlockStatus",
        ] {
            q.push(ask(method, json!([a])));
        }
        for method in [
            "ledger.getUnconfirmedBlocksByAddress",
            "ledger.getUnreceivedBlocksByAddress",
            "embedded.pillar.getFrontierRewardByPage",
            "embedded.plasma.getEntriesByAddress",
            "embedded.sentinel.getFrontierRewardByPage",
            "embedded.stake.getFrontierRewardByPage",
            "embedded.stake.getEntriesByAddress",
            "embedded.liquidity.getFrontierRewardByPage",
            "embedded.liquidity.getLiquidityStakeEntriesByAddress",
            "embedded.token.getByOwner",
            "embedded.bridge.getAllUnwrapTokenRequestsByToAddress",
        ] {
            for page in [[0, 50], [1, 3]] {
                q.push(ask(method, json!([a, page[0], page[1]])));
            }
        }
        // The account chain, once from the first block and once from the last.
        let (mut from, mut page) = (1, 0);
        while from == 1 || from <= *last {
            q.push(ask(
                "ledger.getAccountBlocksByHeight",
                json!([a, from, BLOCK_PAGE]),
            ));
            q.push(ask(
                "ledger.getAccountBlocksByPage",
                json!([a, page, BLOCK_PAGE]),
            ));
            from += BLOCK_PAGE;
            page += 1;
        }
    }

    // What a block costs, for every call that was ever made and every block type.
    let payers = [
        cluster.users[0].address,
        cluster.users[18].address,
        cluster.users[19].address,
    ];
    for ((to, _), data) in &view.calls {
        for payer in &payers {
            q.push(ask(
                "embedded.plasma.getRequiredPoWForAccountBlock",
                json!([{ "address": payer.to_string(), "blockType": 2, "toAddress": to, "data": data }]),
            ));
        }
    }
    for block_type in 0..=6 {
        for data in ["", "AAAA", "AAECAwQFBgcICQ=="] {
            q.push(ask(
                "embedded.plasma.getRequiredPoWForAccountBlock",
                json!([{ "address": payers[0].to_string(), "blockType": block_type, "data": data }]),
            ));
        }
    }
    q.push(ask("embedded.plasma.getVariables", json!([])));

    // Contract entries: each send to a contract could have made one.
    let ids = |contract: &str| -> Vec<String> {
        view.sends_to
            .get(contract)
            .into_iter()
            .flatten()
            .cloned()
            .chain([unknown.to_owned()])
            .collect()
    };
    let pillars: Vec<String> = list_of(rpc, "embedded.pillar.getAll")
        .await?
        .iter()
        .map(|p| text_of(p, "name"))
        .chain(["no-such-pillar".to_owned(), String::new(), "a b".to_owned()])
        .collect();
    for (contract, methods) in [
        (
            zenon_common::types::HTLC_CONTRACT,
            &["embedded.htlc.getById"][..],
        ),
        (
            zenon_common::types::PTLC_CONTRACT,
            &["embedded.ptlc.getById", "embedded.ptlc.getReclaimLockById"][..],
        ),
        (
            zenon_common::types::ACCELERATOR_CONTRACT,
            &[
                "embedded.accelerator.getProjectById",
                "embedded.accelerator.getPhaseById",
                "embedded.accelerator.getVoteBreakdown",
            ][..],
        ),
        (
            zenon_common::types::BRIDGE_CONTRACT,
            &["embedded.bridge.getWrapTokenRequestById"][..],
        ),
    ] {
        for id in ids(&contract.to_string()) {
            for method in methods {
                q.push(ask(method, json!([id])));
            }
        }
    }
    let projects = ids(&zenon_common::types::ACCELERATOR_CONTRACT.to_string());
    for name in &pillars {
        q.push(ask("embedded.pillar.getByName", json!([name])));
        q.push(ask("embedded.pillar.checkNameAvailability", json!([name])));
        q.push(ask(
            "embedded.pillar.getPillarEpochHistory",
            json!([name, 0, 10]),
        ));
        q.push(ask(
            "embedded.accelerator.getPillarVotes",
            json!([name, projects]),
        ));
    }
    for epoch in 0..3 {
        q.push(ask(
            "embedded.pillar.getPillarsHistoryByEpoch",
            json!([epoch, 0, 100]),
        ));
    }

    // Lists.
    for method in [
        "embedded.pillar.getAll",
        "embedded.token.getAll",
        "embedded.sentinel.getAllActive",
        "embedded.spork.getAll",
        "embedded.accelerator.getAll",
        "embedded.bridge.getAllNetworks",
        "embedded.bridge.getAllWrapTokenRequests",
        "embedded.bridge.getAllUnsignedWrapTokenRequests",
        "embedded.bridge.getAllUnwrapTokenRequests",
    ] {
        for page in [[0, 1000], [1, 3], [0, 0], [500, 10]] {
            q.push(ask(method, json!(page)));
        }
    }
    for method in [
        "embedded.pillar.getQsrRegistrationCost",
        "embedded.bridge.getBridgeInfo",
        "embedded.bridge.getSecurityInfo",
        "embedded.bridge.getOrchestratorInfo",
        "embedded.bridge.getTimeChallengesInfo",
        "embedded.liquidity.getLiquidityInfo",
        "embedded.liquidity.getSecurityInfo",
        "embedded.liquidity.getTimeChallengesInfo",
        "embedded.swap.getAssets",
        "embedded.swap.getLegacyPillars",
    ] {
        q.push(ask(method, json!([])));
    }
    for entry in &cluster.swap_entries {
        q.push(ask(
            "embedded.swap.getAssetsByKeyIdHash",
            json!([entry.key_id_hash.to_string()]),
        ));
    }
    q.push(ask("embedded.swap.getAssetsByKeyIdHash", json!([unknown])));

    // Tokens and the bridge.
    for t in list_of(rpc, "embedded.token.getAll").await? {
        let zts = text_of(&t, "tokenStandard");
        q.push(ask("embedded.token.getByZts", json!([zts])));
        q.push(ask("embedded.bridge.getFeeTokenPair", json!([zts])));
    }
    let zero_zts = zenon_common::types::ZenonTokenStandard::ZERO.to_string();
    q.push(ask("embedded.token.getByZts", json!([zero_zts])));
    let mut networks: BTreeSet<(u64, u64)> = BTreeSet::from([(0, 0), (9, 9)]);
    for n in list_of(rpc, "embedded.bridge.getAllNetworks").await? {
        networks.insert((
            n.get("networkClass").and_then(Value::as_u64).unwrap_or(0),
            n.get("chainId").and_then(Value::as_u64).unwrap_or(0),
        ));
    }
    let mut to_addresses: BTreeSet<String> = BTreeSet::from([String::new(), "0xAB".to_owned()]);
    for w in list_of(rpc, "embedded.bridge.getAllWrapTokenRequests").await? {
        to_addresses.insert(text_of(&w, "toAddress"));
    }
    for (class, chain) in &networks {
        q.push(ask("embedded.bridge.getNetworkInfo", json!([class, chain])));
        for to in &to_addresses {
            q.push(ask(
                "embedded.bridge.getAllWrapTokenRequestsByToAddressNetworkClassAndChainId",
                json!([to, class, chain, 0, 100]),
            ));
        }
    }
    for to in &to_addresses {
        q.push(ask(
            "embedded.bridge.getAllWrapTokenRequestsByToAddress",
            json!([to, 0, 100]),
        ));
    }
    let mut unwraps: BTreeSet<(String, u64)> = BTreeSet::from([(unknown.to_owned(), 0)]);
    for u in list_of(rpc, "embedded.bridge.getAllUnwrapTokenRequests").await? {
        let log = u.get("logIndex").and_then(Value::as_u64).unwrap_or(0);
        unwraps.insert((text_of(&u, "transactionHash"), log));
        unwraps.insert((text_of(&u, "transactionHash"), log + 1));
    }
    for (hash, log) in &unwraps {
        q.push(ask(
            "embedded.bridge.getUnwrapTokenRequestByHashAndLog",
            json!([hash, log]),
        ));
    }

    // Wrong parameters for every method, and a method that does not exist.
    for method in ALL_METHODS.iter().copied().chain(["ledger.noSuchMethod"]) {
        for params in odd_params(method) {
            q.push(Query {
                method: method.to_owned(),
                params,
            });
        }
    }
    let left_out: Vec<&str> = ALL_METHODS
        .iter()
        .copied()
        .filter(|m| !q.iter().any(|x| x.method == *m))
        .collect();
    if !left_out.is_empty() {
        bail!("the comparison never asks for {}", left_out.join(", "));
    }
    Ok(q)
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// The frontier of every node of `rpcs`, or `None` when they are not all the same.
pub async fn same_frontier(rpcs: &[RpcClient]) -> Option<RpcMomentum> {
    let all = join_all(rpcs.iter().map(RpcClient::frontier_momentum).collect()).await;
    let mut first: Option<RpcMomentum> = None;
    for m in all {
        let m = m.ok()?;
        match &first {
            Some(f) if f.hash != m.hash => return None,
            Some(_) => {}
            None => first = Some(m),
        }
    }
    first
}

/// Waits until all nodes have the same frontier and at least 2.5 s are left before the next slot.
/// A chain that stands still (halted net) is always quiet.
pub async fn quiet_frontier(rpcs: &[RpcClient], within: Duration) -> Result<RpcMomentum> {
    let deadline = Instant::now() + within;
    loop {
        if let Some(m) = same_frontier(rpcs).await {
            let into_slot = now_ms().rem_euclid(10_000);
            let halted = now_ms() - m.timestamp * 1000 > 60_000;
            if halted || (300..=7_500).contains(&into_slot) {
                return Ok(m);
            }
        }
        if Instant::now() > deadline {
            let mut at = Vec::new();
            for r in rpcs {
                match r.frontier_momentum().await {
                    Ok(m) => at.push(format!("{}={} {}", r.name, m.height, &m.hash[..8])),
                    Err(e) => at.push(format!("{}: {e}", r.name)),
                }
            }
            bail!("the nodes never had the same frontier: {}", at.join(", "));
        }
        sleep(Duration::from_millis(200)).await;
    }
}

/// Puts `body` to every node and returns `"<status> <body>"` of each.
async fn ask_all(rpcs: &[RpcClient], body: &str) -> Vec<String> {
    join_all(rpcs.iter().map(|r| r.post_raw_body(body)).collect())
        .await
        .into_iter()
        .map(|r| match r {
            Ok((status, text)) => format!("{status} {text}"),
            Err(e) => format!("no answer: {e}"),
        })
        .collect()
}

fn body_of(queries: &[Query]) -> String {
    match queries {
        [one] => one.request(1).to_string(),
        many => Value::Array(
            many.iter()
                .enumerate()
                .map(|(i, x)| x.request(i + 1))
                .collect(),
        )
        .to_string(),
    }
}

/// One group of questions that still has no equal answers.
struct Open {
    queries: Vec<Query>,
    /// Frontiers at which a single question was answered differently.
    different_at: BTreeSet<u64>,
    answers: Vec<String>,
}

/// A question that the nodes keep answering differently, with the answer of each node.
pub struct Difference {
    pub query: Query,
    pub answers: Vec<(String, String)>,
}

/// Puts every question to every node until all answers agree, and returns the ones that are still
/// answered differently at `trips` frontiers.
pub async fn compare_queries(
    rpcs: &[RpcClient],
    queries: Vec<Query>,
    batch: usize,
    trips: usize,
) -> Result<Vec<Difference>> {
    let deadline = Instant::now() + COMPARE_TIMEOUT;
    let mut open: Vec<Open> = queries
        .chunks(batch)
        .map(|c| Open {
            queries: c.to_vec(),
            different_at: BTreeSet::new(),
            answers: Vec::new(),
        })
        .collect();
    let mut found = Vec::new();
    while !open.is_empty() {
        let mut next = Vec::new();
        let left = || deadline.saturating_duration_since(Instant::now());
        let mut frontier = quiet_frontier(rpcs, left()).await?;
        for mut o in open {
            if !(300..=8_500).contains(&now_ms().rem_euclid(10_000)) {
                frontier = quiet_frontier(rpcs, left()).await?;
            }
            let answers = ask_all(rpcs, &body_of(&o.queries)).await;
            if answers.iter().all(|a| a == &answers[0]) && !answers[0].starts_with("no answer") {
                continue;
            }
            let after = same_frontier(rpcs).await;
            if after.as_ref().map(|m| &m.hash) != Some(&frontier.hash) {
                next.push(o); // a momentum came in between: the answers may differ
                frontier = quiet_frontier(rpcs, left()).await?;
                continue;
            }
            if o.queries.len() > 1 {
                next.extend(o.queries.into_iter().map(|x| Open {
                    queries: vec![x],
                    different_at: BTreeSet::new(),
                    answers: Vec::new(),
                }));
                continue;
            }
            o.different_at.insert(frontier.height);
            o.answers = answers;
            next.push(o);
        }
        let out_of_time = Instant::now() > deadline;
        let halted = now_ms() - frontier.timestamp * 1000 > 60_000;
        open = Vec::new();
        for o in next {
            let stays = o.different_at.len() >= trips
                || (!o.different_at.is_empty() && (out_of_time || halted));
            if stays {
                found.push(Difference {
                    query: o.queries[0].clone(),
                    answers: rpcs.iter().map(|r| r.name.clone()).zip(o.answers).collect(),
                });
            } else if out_of_time {
                bail!(
                    "the comparison did not come to an end: {:?} was never asked at a quiet moment",
                    o.queries[0]
                );
            } else {
                open.push(o);
            }
        }
        if open.iter().any(|o| !o.different_at.is_empty()) {
            // Ask again after the next momentum.
            let h = frontier.height;
            let until = Instant::now() + Duration::from_secs(15);
            while Instant::now() < until {
                match same_frontier(rpcs).await {
                    Some(m) if m.height > h => break,
                    _ => sleep(Duration::from_millis(300)).await,
                }
            }
        }
    }
    Ok(found)
}

/// The part of two texts around the first byte that differs.
pub fn first_difference(a: &str, b: &str) -> String {
    let at = a
        .bytes()
        .zip(b.bytes())
        .position(|(x, y)| x != y)
        .unwrap_or_else(|| a.len().min(b.len()));
    let cut = |s: &str| -> String {
        let bytes = s.as_bytes();
        let from = at.saturating_sub(60).min(bytes.len());
        let to = (at + 100).min(bytes.len());
        String::from_utf8_lossy(&bytes[from..to]).into_owned()
    };
    format!("at byte {at}: `{}` against `{}`", cut(a), cut(b))
}

impl MixedCluster {
    /// Addresses of all test accounts and all embedded contracts.
    pub fn test_addresses(&self) -> Vec<Address> {
        let mut all: Vec<Address> = zenon_common::types::EMBEDDED_CONTRACTS.to_vec();
        for n in &self.nodes {
            all.push(n.owner_account.address);
            all.push(n.producer_account.address);
        }
        all.push(self.spork_account.address);
        all.push(self.funder.address);
        all.extend(self.users.iter().map(|u| u.address));
        all
    }

    /// A control for the comparison: go1 and rs1 name another program in `stats.processInfo`, and
    /// that has to show, also as one question among others.
    pub async fn assert_differences_are_found(&self) -> Result<()> {
        let mut queries: Vec<Query> = (0..5).map(|_| ask("rpc.modules", json!([]))).collect();
        queries.insert(2, ask("stats.processInfo", json!([])));
        let found = compare_queries(&self.clients(&[0, 3]), queries, BATCH, 1).await?;
        match found.as_slice() {
            [d] if d.query.method == "stats.processInfo" => Ok(()),
            other => bail!(
                "the comparison is broken: it found {} differences instead of the one in stats.processInfo",
                other.len()
            ),
        }
    }

    /// Compares everything that the nodes in `indices` say about the chain, text against text.
    /// Differences become CRITICAL findings, with the whole answers in a file.
    pub async fn assert_same_answers(&mut self, phase: &str, indices: &[usize]) -> Result<()> {
        let rpcs = self.clients(indices);
        self.compare_answers(phase, &rpcs).await
    }

    /// [`Self::assert_same_answers`] for any set of clients.
    pub async fn compare_answers(&mut self, phase: &str, rpcs: &[RpcClient]) -> Result<()> {
        let started = Instant::now();
        let view = ChainView::read(&rpcs[0]).await?;
        let queries = questions(self, &rpcs[0], &view).await?;
        let asked = queries.len();
        let different = self.compare_bodies(phase, rpcs, queries, BATCH).await?;
        println!(
            "  [SAME] {asked} questions to {} nodes at h={}: {different} answered differently ({} blocks of {} accounts, {:.1}s).",
            rpcs.len(),
            view.tip,
            view.blocks.len(),
            view.accounts.len(),
            started.elapsed().as_secs_f64()
        );
        Ok(())
    }

    /// Puts one request body to every node and records it when the answers are not the same.
    pub async fn compare_raw(&mut self, phase: &str, rpcs: &[RpcClient], body: &str) -> Result<()> {
        let mut answers = Vec::new();
        for _ in 0..4 {
            quiet_frontier(rpcs, Duration::from_secs(60)).await?;
            answers = ask_all(rpcs, body).await;
            if answers.iter().all(|a| a == &answers[0]) {
                return Ok(());
            }
        }
        let other = answers.iter().position(|a| a != &answers[0]).unwrap_or(0);
        let shown: String = body.chars().take(120).collect();
        self.record_finding(
            "CRITICAL",
            phase,
            format!(
                "{} and {} answer a raw request differently",
                rpcs[0].name, rpcs[other].name
            ),
            format!(
                "`{shown}`: {}",
                first_difference(&answers[0], &answers[other])
            ),
        );
        Ok(())
    }

    /// Puts `queries` to every node in batches of `batch`. Returns how many the nodes answer
    /// differently; each of them becomes a finding.
    pub async fn compare_bodies(
        &mut self,
        phase: &str,
        rpcs: &[RpcClient],
        queries: Vec<Query>,
        batch: usize,
    ) -> Result<usize> {
        let found = compare_queries(rpcs, queries, batch, MAX_DIFFERENT_TRIPS).await?;
        for d in &found {
            let n = self.findings.len();
            let path = self.work_dir.join(format!("DIFFERENT_{phase}_{n}.json"));
            fs::write(
                &path,
                serde_json::to_string_pretty(&json!({
                    "method": d.query.method,
                    "params": d.query.params,
                    "answers": d.answers.iter().map(|(name, text)| json!({ "node": name, "text": text })).collect::<Vec<_>>(),
                }))?,
            )?;
            let (first_name, first) = &d.answers[0];
            let (other_name, other) = d
                .answers
                .iter()
                .find(|(_, t)| t != first)
                .unwrap_or(&d.answers[0]);
            self.record_finding(
                "CRITICAL",
                phase,
                format!(
                    "{first_name} and {other_name} answer {} differently",
                    d.query.method
                ),
                format!(
                    "{} (whole answers in {path:?})",
                    first_difference(first, other)
                ),
            );
        }
        Ok(found.len())
    }

    /// The three `stats` answers that describe the process: the fields and their order are the
    /// same everywhere, and so are the values that do not belong to one process.
    pub async fn compare_stats(&mut self, phase: &str, indices: &[usize]) -> Result<()> {
        let mut os = Vec::new();
        let mut process = Vec::new();
        let mut network = Vec::new();
        for &i in indices {
            let n = &self.nodes[i];
            let mut texts = Vec::new();
            for method in ["stats.osInfo", "stats.processInfo", "stats.networkInfo"] {
                let (_, text) = n
                    .rpc
                    .post_raw_body(&ask(method, json!([])).request(1).to_string())
                    .await?;
                texts.push(text);
            }
            let [o, p, w] = <[String; 3]>::try_from(texts).expect("three answers");
            os.push((
                n.name.clone(),
                without_values(&o, &["memoryFree", "numGoroutine"]),
            ));
            // The version and the commit name the program, so only nodes of one kind share them.
            let program = match n.kind {
                NodeImpl::Go => "go",
                NodeImpl::Rust => "rs",
            };
            process.push((n.name.clone(), program, p));
            network.push((n.name.clone(), known_peers(&w, &n.name)?));
        }
        let mut wrong = Vec::new();
        for (name, text) in &os[1..] {
            if text != &os[0].1 {
                wrong.push(format!(
                    "stats.osInfo of {} and {name}: {}",
                    os[0].0,
                    first_difference(&os[0].1, text)
                ));
            }
        }
        for (name, program, text) in &process[1..] {
            let shape = without_values(text, &["version", "commit"]);
            if shape != without_values(&process[0].2, &["version", "commit"]) {
                wrong.push(format!(
                    "stats.processInfo of {name} has other fields: {text}"
                ));
            }
            if let Some((other, _, same)) = process.iter().find(|(_, p, _)| p == program) {
                if same != text {
                    wrong.push(format!(
                        "stats.processInfo of {other} and {name}: {same} and {text}"
                    ));
                }
            }
        }
        // Peers come in the order in which they connected, so each node's list is sorted.
        for (name, peers) in &network[1..] {
            if peers != &network[0].1 {
                wrong.push(format!(
                    "stats.networkInfo: {} knows {:?}, {name} knows {peers:?}",
                    network[0].0, network[0].1
                ));
            }
        }
        for w in wrong {
            self.record_finding("HIGH", phase, "stats answers differ", w);
        }
        Ok(())
    }
}

/// Replaces the values of the named members of a flat JSON object by `_`; everything else, also
/// the order of the members, stays as it is in `text`.
fn without_values(text: &str, names: &[&str]) -> String {
    let mut out = text.to_owned();
    for name in names {
        let key = format!("\"{name}\":");
        if let Some(from) = out.find(&key).map(|p| p + key.len()) {
            let quoted = out[from..].starts_with('"');
            let len = if quoted {
                out[from + 1..].find('"').map(|p| p + 2)
            } else {
                out[from..].find([',', '}'])
            };
            if let Some(len) = len {
                out.replace_range(from..from + len, "_");
            }
        }
    }
    out
}

/// All nodes that a `stats.networkInfo` answer names, in the form `publicKey ip name`. The node
/// itself is in there as `*self*` and gets its `own_name`. Checks that `numPeers` counts the peers.
fn known_peers(text: &str, own_name: &str) -> Result<BTreeSet<String>> {
    let v: Value = serde_json::from_str(text)?;
    let result = v.get("result").cloned().unwrap_or_default();
    let peers = result
        .get("peers")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if result.get("numPeers").and_then(Value::as_u64) != Some(peers.len() as u64) {
        bail!("stats.networkInfo counts its peers wrong: {text}");
    }
    let own = result.get("self").cloned().unwrap_or_default();
    if text_of(&own, "name") != "*self*" {
        bail!("stats.networkInfo does not call its own node *self*: {text}");
    }
    let mut all = BTreeSet::from([format!(
        "{} {} {own_name}",
        text_of(&own, "publicKey"),
        text_of(&own, "ip")
    )]);
    for p in &peers {
        all.insert(format!(
            "{} {} {}",
            text_of(p, "publicKey"),
            text_of(p, "ip"),
            text_of(p, "name")
        ));
    }
    Ok(all)
}
