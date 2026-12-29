//! Whole-answer comparison between the nodes of the net.
//!
//! After every phase the same questions go to every node, with the same request ids, and the
//! answers have to be the same byte for byte (HTTP status and the whole body). What is asked comes
//! from the chain itself: every momentum, every account that ever had a block or was sent one,
//! every block hash, every hash that could be the id of a contract entry, every call that was ever
//! made (for the price of a block), and a fixed set of wrong parameters for every method.
//!
//! When answers count as different is said in [`crate::answers`].

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::ops::RangeInclusive;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use tokio::time::sleep;
use zenon_common::types::Address;

use crate::answers::{
    ask, body_of, compare, compare_body, Difference, Nodes, Query, Round, NO_ANSWER,
};
use crate::cluster::MixedCluster;
use crate::rpc_client::{RpcClient, RpcMomentum};
use crate::shim::{join_all, Result};

/// Questions sent in one JSON-RPC batch.
const BATCH: usize = 48;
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

/// Methods whose good answer describes the process and not the chain. [`crate::stats`] compares
/// them.
const PROCESS_METHODS: &[&str] = &["stats.networkInfo", "stats.osInfo", "stats.processInfo"];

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
        // Their good answers are compared in `stats.rs`.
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

/// The slot of a time in milliseconds, and how far into it that is.
fn slot_of(ms: i64) -> (i64, i64) {
    (ms.div_euclid(10_000), ms.rem_euclid(10_000))
}

/// Whether `asked` and `now` (in milliseconds) are in the same slot and both `into` it so far. What
/// nodes said when they were asked at `asked` is of that slot then, however long they took for it.
pub fn both_in_slot(asked: i64, now: i64, into: RangeInclusive<i64>) -> bool {
    let ((slot, from), (same, to)) = (slot_of(asked), slot_of(now));
    slot == same && into.contains(&from) && into.contains(&to)
}

/// Milliseconds into a slot from which on its momentum is with all nodes.
const MOMENTUM_THERE: i64 = 1_000;

/// Whether a frontier that all nodes had at `then` is one to go on with at `now` (in milliseconds).
/// Not in another slot, and not when the next momentum is near.
fn still_quiet(then: i64, now: i64) -> bool {
    let (slot, into) = slot_of(now);
    slot == slot_of(then).0 && (MOMENTUM_THERE..=8_500).contains(&into)
}

/// Waits until all nodes have the same frontier and at least 2.5 s are left before the next slot.
/// A chain that stands still (halted net) is always quiet.
pub async fn quiet_frontier(rpcs: &[RpcClient], within: Duration) -> Result<RpcMomentum> {
    let deadline = Instant::now() + within;
    // Before anything else: nodes that always agree would never come to an end.
    while Instant::now() < deadline {
        let asked = now_ms();
        if let Some(m) = same_frontier(rpcs).await {
            let now = now_ms();
            let halted = now - m.timestamp * 1000 > 60_000;
            if halted || both_in_slot(asked, now, MOMENTUM_THERE..=7_500) {
                return Ok(m);
            }
        }
        sleep(Duration::from_millis(200)).await;
    }
    let mut at = Vec::new();
    for r in rpcs {
        match r.frontier_momentum().await {
            Ok(m) => at.push(format!("{}={} {}", r.name, m.height, &m.hash[..8])),
            Err(e) => at.push(format!("{}: {e}", r.name)),
        }
    }
    bail!(
        "no quiet moment with the same frontier within {within:?}: {}",
        at.join(", ")
    );
}

/// Puts `body` to every node and returns `"<status> <body>"` of each.
async fn ask_all(rpcs: &[RpcClient], body: &str) -> Vec<String> {
    join_all(rpcs.iter().map(|r| r.post_raw_body(body)).collect())
        .await
        .into_iter()
        .map(|r| match r {
            Ok((status, text)) => format!("{status} {text}"),
            Err(e) => format!("{NO_ANSWER}: {e}"),
        })
        .collect()
}

/// Nodes that answer over HTTP.
struct Live<'a> {
    rpcs: &'a [RpcClient],
    /// The accounts whose waiting blocks make up the pool.
    accounts: Vec<String>,
    /// The frontier that all nodes had last, and when they had it.
    frontier: Option<(RpcMomentum, i64)>,
    /// What each node had in its pool at this frontier.
    pools: Option<Vec<String>>,
    deadline: Instant,
}

/// Accounts in one question for the pool. A node takes 1,000 calls in one request.
const POOL_ACCOUNTS: usize = 500;

impl<'a> Live<'a> {
    fn new(rpcs: &'a [RpcClient], accounts: Vec<String>) -> Self {
        Self {
            rpcs,
            accounts,
            frontier: None,
            pools: None,
            deadline: Instant::now() + COMPARE_TIMEOUT,
        }
    }

    fn left(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }

    /// All account blocks that wait in each node. The text also tells their order.
    async fn waiting(&self) -> Vec<String> {
        let mut all = vec![String::new(); self.rpcs.len()];
        for some in self.accounts.chunks(POOL_ACCOUNTS) {
            let method = "ledger.getUnconfirmedBlocksByAddress";
            let queries: Vec<Query> = some
                .iter()
                .map(|a| ask(method, json!([a, 0, 1024])))
                .collect();
            for (text, answer) in all
                .iter_mut()
                .zip(ask_all(self.rpcs, &body_of(&queries)).await)
            {
                text.push_str(&answer);
            }
        }
        all
    }
}

impl Nodes for Live<'_> {
    async fn ask(&mut self, body: &str, pools: bool) -> Result<Round> {
        let now = now_ms();
        let kept = self.frontier.take();
        let before = match kept.filter(|(_, then)| still_quiet(*then, now)) {
            Some(kept) => kept,
            None => {
                self.pools = None;
                (quiet_frontier(self.rpcs, self.left()).await?, now_ms())
            }
        };
        if pools && self.pools.is_none() {
            self.pools = Some(self.waiting().await);
        }
        let answers = ask_all(self.rpcs, body).await;
        // Nodes that agree have shown all there is to see.
        if answers.iter().all(|a| *a == answers[0]) {
            let height = Some(before.0.height);
            self.frontier = Some(before);
            return Ok(Round {
                answers,
                height,
                same_pools: true,
            });
        }
        let mut same_pools = false;
        if pools {
            // At one frontier blocks only come into a pool, so what was there before and is there
            // now was there in between.
            let now = self.waiting().await;
            same_pools = self.pools.as_ref() == Some(&now) && now.iter().all(|p| *p == now[0]);
            self.pools = Some(now);
        }
        let after = same_frontier(self.rpcs).await;
        let moved = after.is_none_or(|m| m.hash != before.0.hash);
        let height = (!moved).then_some(before.0.height);
        self.frontier = (!moved).then_some(before);
        Ok(Round {
            answers,
            height,
            same_pools,
        })
    }

    async fn next_frontier(&mut self) -> Result<bool> {
        let last = match self.frontier.take() {
            Some((m, _)) => m,
            None => quiet_frontier(self.rpcs, self.left()).await?,
        };
        self.pools = None;
        loop {
            let halted = now_ms() - last.timestamp * 1000 > 60_000;
            if halted || Instant::now() > self.deadline {
                return Ok(false);
            }
            match same_frontier(self.rpcs).await {
                Some(m) if m.height > last.height => return Ok(true),
                _ => sleep(Duration::from_millis(300)).await,
            }
        }
    }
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
        let rpcs = self.clients(&[0, 3]);
        let compared = compare(&mut Live::new(&rpcs, Vec::new()), queries, BATCH).await?;
        match compared.found.as_slice() {
            [d] if matches!(&d.queries[..], [q] if q.method == "stats.processInfo") => Ok(()),
            other => bail!(
                "the comparison is broken: it found {other:?} instead of the difference in stats.processInfo"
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
        if rpcs.len() < 2 {
            bail!("nothing to compare: {} nodes", rpcs.len());
        }
        let started = Instant::now();
        let view = ChainView::read(&rpcs[0]).await?;
        let queries = questions(self, &rpcs[0], &view).await?;
        let asked = queries.len();
        let mut accounts: BTreeSet<String> = view.accounts.keys().cloned().collect();
        accounts.extend(self.test_addresses().iter().map(ToString::to_string));
        let mut nodes = Live::new(rpcs, accounts.into_iter().collect());
        let compared = compare(&mut nodes, queries, BATCH).await?;
        for d in &compared.found {
            self.record_difference(phase, rpcs, d)?;
        }
        let again: Vec<String> = compared
            .again
            .iter()
            .map(|(method, n)| format!("{n} {method}"))
            .collect();
        println!(
            "  [{}] {asked} questions to {} nodes at h={}: {} answered differently ({} blocks of {} accounts, {:.1}s). Put again: {}.",
            if compared.found.is_empty() { "SAME" } else { "DIFFERENT" },
            rpcs.len(),
            view.tip,
            compared.found.len(),
            view.blocks.len(),
            view.accounts.len(),
            started.elapsed().as_secs_f64(),
            if again.is_empty() { "none".to_owned() } else { again.join(", ") }
        );
        Ok(())
    }

    /// Makes a finding of a difference, with the whole answers in a file.
    fn record_difference(&mut self, phase: &str, rpcs: &[RpcClient], d: &Difference) -> Result<()> {
        let what = match &d.queries[..] {
            [one] => one.method.clone(),
            many => format!("a batch of {} calls, but none of them alone,", many.len()),
        };
        self.record_answers(phase, rpcs, &what, &body_of(&d.queries), &d.answers)
    }

    fn record_answers(
        &mut self,
        phase: &str,
        rpcs: &[RpcClient],
        what: &str,
        body: &str,
        answers: &[String],
    ) -> Result<()> {
        let n = self.findings.len();
        let path = self.work_dir.join(format!("DIFFERENT_{phase}_{n}.json"));
        let of_each: Vec<Value> = rpcs
            .iter()
            .zip(answers)
            .map(|(r, text)| json!({ "node": r.name, "text": text }))
            .collect();
        let whole = json!({ "request": body, "answers": of_each });
        fs::write(&path, serde_json::to_string_pretty(&whole)?)?;
        let (title, details) = match answers.iter().position(|a| *a != answers[0]) {
            Some(i) => (
                format!(
                    "{} and {} answer {what} differently",
                    rpcs[0].name, rpcs[i].name
                ),
                first_difference(&answers[0], &answers[i]),
            ),
            None => (
                format!("No node answers {what} as go-zenon-v1 does"),
                format!("all of them: {}", answers[0]),
            ),
        };
        let details = format!("{details} (whole answers in {path:?})");
        self.record_finding("CRITICAL", phase, title, details);
        Ok(())
    }

    /// Puts one request body to every node and records it when the answers are not the same. Again
    /// only if a momentum comes in between.
    pub async fn compare_raw(&mut self, phase: &str, rpcs: &[RpcClient], body: &str) -> Result<()> {
        let found = compare_body(&mut Live::new(rpcs, Vec::new()), body).await?;
        if let Some(answers) = found {
            let shown: String = body.chars().take(120).collect();
            let what = format!("the raw request `{shown}`");
            self.record_answers(phase, rpcs, &what, body, &answers)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;

    use super::*;

    #[test]
    fn a_frontier_is_not_kept_for_another_slot() {
        let slot = 1_798_479_480_000;
        assert!(still_quiet(slot + 1_000, slot + 1_000));
        assert!(still_quiet(slot + 1_000, slot + 8_500));
        // The momentum of the next slot may come at any time.
        assert!(!still_quiet(slot + 1_000, slot + 8_501));
        // Late in one slot, and early in one of the next.
        assert!(!still_quiet(slot + 8_400, slot + 11_000));
        assert!(!still_quiet(slot + 2_000, slot + 22_000));
        // That of this slot is still on its way.
        assert!(!still_quiet(slot, slot + 999));
    }

    #[test]
    fn a_frontier_counts_only_in_the_slot_in_which_the_nodes_were_asked() {
        let slot = 1_798_479_480_000;
        let quiet = |asked: i64, now: i64| both_in_slot(slot + asked, slot + now, 300..=6_000);
        assert!(quiet(300, 300));
        assert!(quiet(300, 6_000));
        // The next momentum is near.
        assert!(!quiet(5_900, 6_001));
        // They were asked before the momentum of the slot was there, or in an earlier slot.
        assert!(!quiet(299, 2_000));
        assert!(!quiet(5_900, 12_000));
    }

    /// A node with a chain that stands still, which is always quiet.
    fn node_of_a_halted_chain() -> RpcClient {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
        let port = listener.local_addr().expect("an address").port();
        std::thread::spawn(move || {
            for connection in listener.incoming() {
                let mut tcp = connection.expect("a connection");
                let mut request = String::new();
                let mut buf = [0u8; 4096];
                // The body ends with the request, and its id is all that it is asked for.
                while !request.ends_with('}') {
                    let n = tcp.read(&mut buf).expect("a request");
                    request.push_str(&String::from_utf8_lossy(&buf[..n]));
                }
                let (_, body) = request.split_once("\r\n\r\n").expect("a body");
                let body: Value = serde_json::from_str(body).expect("json");
                let momentum = json!({
                    "version": 1, "chainIdentifier": 69, "hash": "00".repeat(32),
                    "previousHash": "00".repeat(32), "height": 7, "timestamp": 1,
                });
                let answer =
                    json!({ "jsonrpc": "2.0", "id": body["id"], "result": momentum }).to_string();
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    answer.len()
                );
                tcp.write_all((head + &answer).as_bytes()).expect("sent");
            }
        });
        RpcClient::new("halted", port, 0)
    }

    #[tokio::test]
    async fn time_that_is_up_is_up_also_if_the_nodes_agree() {
        let nodes = [node_of_a_halted_chain()];
        let there = quiet_frontier(&nodes, Duration::from_secs(20)).await;
        assert_eq!(there.expect("a quiet chain").height, 7);
        let late = quiet_frontier(&nodes, Duration::ZERO).await;
        let e = late.expect_err("no time").to_string();
        assert!(e.ends_with("within 0ns: halted=7 00000000"), "{e}");
    }
}
