//! Async JSON-RPC HTTP/WS client, transaction builder, PoW solver, and differential publisher
//! for the 6-node mixed-validator adversarial testbed.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::compare::{quiet_frontier, same_frontier};
use crate::shim::{Context, Result};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::time::sleep;
use zenon_common::math::{WireInt, I512};
use zenon_common::types::{
    Address, Hash, HashHeight, ZenonTokenStandard, QSR_TOKEN_STANDARD, ZNN_TOKEN_STANDARD,
};
use zenon_node::rpc::transport::client as http_client;
use zenon_nom::{AccountBlock, BLOCK_TYPE_USER_RECEIVE, BLOCK_TYPE_USER_SEND};
use zenon_pow::pow::{get_account_block_hash, get_pow_nonce};
use zenon_wallet::KeyPair;

pub const ONE_COIN: u64 = 100_000_000;

pub fn coins(n: u64) -> I512 {
    I512::from(n)
        .checked_mul(I512::from(ONE_COIN))
        .expect("coin amount fits i512")
}

/// Checked `a + b` for harness amounts.
pub fn add_amounts(a: I512, b: I512) -> I512 {
    a.checked_add(b).expect("amount sum fits i512")
}

const HTTP_TIMEOUT: Duration = Duration::from_secs(15);

pub fn znn() -> ZenonTokenStandard {
    ZNN_TOKEN_STANDARD
}

pub fn qsr() -> ZenonTokenStandard {
    QSR_TOKEN_STANDARD
}

#[derive(Clone)]
pub struct RpcClient {
    pub name: String,
    pub http_url: String,
    pub ws_url: String,
    next_id: std::sync::Arc<AtomicU64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RpcErrorObj {
    pub code: i64,
    pub message: String,
}

impl std::fmt::Display for RpcErrorObj {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "RPC error {}: {}", self.code, self.message)
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RpcMomentum {
    pub version: u64,
    pub chain_identifier: u64,
    pub hash: String,
    pub previous_hash: String,
    pub height: u64,
    pub timestamp: i64,
    #[serde(default)]
    pub data: Option<String>,
    #[serde(default)]
    pub content: Vec<Value>,
    #[serde(default)]
    pub changes_hash: String,
    #[serde(default)]
    pub public_key: Option<String>,
    #[serde(default)]
    pub signature: Option<String>,
    #[serde(default)]
    pub producer: String,
    #[serde(default)]
    pub next_fusion_price: Option<u64>,
    #[serde(default)]
    pub next_work_price: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
pub struct RpcSyncInfo {
    pub state: i32,
    pub current_height: u64,
    pub target_height: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
pub struct RpcNetworkInfo {
    pub num_peers: usize,
    #[serde(default)]
    pub peers: Vec<Value>,
    #[serde(rename = "self", default)]
    pub self_info: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
pub struct RpcPlasmaInfo {
    pub current_plasma: u64,
    pub max_plasma: u64,
    #[serde(default)]
    pub qsr_amount: Value,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RpcPowResponse {
    pub available_plasma: u64,
    pub base_plasma: u64,
    pub required_difficulty: u64,
    #[serde(default)]
    pub required_fused_plasma: u64,
}

impl RpcClient {
    pub fn new(name: impl Into<String>, http_port: u16, ws_port: u16) -> Self {
        Self {
            name: name.into(),
            http_url: format!("http://127.0.0.1:{http_port}"),
            ws_url: format!("ws://127.0.0.1:{ws_port}"),
            next_id: std::sync::Arc::new(AtomicU64::new(1)),
        }
    }

    pub async fn call_raw(
        &self,
        method: &str,
        params: Value,
    ) -> Result<Result<Value, RpcErrorObj>> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let body = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let body = serde_json::to_vec(&body)?;
        let (status, text) = self
            .post_json(&body)
            .await
            .with_context(|| format!("{} HTTP POST {method}", self.name))?;
        if !(200..300).contains(&status) {
            if let Ok(parsed) = serde_json::from_str::<Value>(&text) {
                if let Some(err) = parsed.get("error").filter(|v| !v.is_null()) {
                    let rpc_err: RpcErrorObj =
                        serde_json::from_value(err.clone()).unwrap_or_else(|_| RpcErrorObj {
                            code: i64::from(status),
                            message: err.to_string(),
                        });
                    return Ok(Err(rpc_err));
                }
            }
            bail!(
                "{} HTTP {status} transport/protocol failure for {method}: {text}",
                self.name
            );
        }
        let parsed: Value = serde_json::from_str(&text)
            .with_context(|| format!("{} invalid JSON for {method}: {text}", self.name))?;
        if let Some(err) = parsed.get("error").filter(|v| !v.is_null()) {
            let rpc_err: RpcErrorObj =
                serde_json::from_value(err.clone()).unwrap_or_else(|_| RpcErrorObj {
                    code: -32000,
                    message: err.to_string(),
                });
            return Ok(Err(rpc_err));
        }
        let resp_id = parsed.get("id").and_then(Value::as_u64);
        if resp_id != Some(id) {
            bail!(
                "{} JSON-RPC response id mismatch for {method}: expected {id}, got {:?} (body={text})",
                self.name,
                parsed.get("id")
            );
        }
        let Some(result) = parsed.get("result") else {
            bail!(
                "{} invalid JSON-RPC success envelope missing `result` for {method}: {text}",
                self.name
            );
        };
        Ok(Ok(result.clone()))
    }

    pub async fn post_raw_body(&self, raw_body: &str) -> Result<(u16, String)> {
        self.post_json(raw_body.as_bytes())
            .await
            .with_context(|| format!("{} raw POST", self.name))
    }

    /// `POST`s a JSON body to the node's HTTP endpoint, returning `(status, body text)`.
    async fn post_json(&self, body: &[u8]) -> Result<(u16, String)> {
        let resp = http_client::post(
            &self.http_url,
            &[("Content-Type".to_owned(), "application/json".to_owned())],
            body,
            Some(HTTP_TIMEOUT),
        )
        .await?;
        Ok((
            resp.status.as_u16(),
            String::from_utf8_lossy(&resp.body).into_owned(),
        ))
    }

    pub async fn call<T: DeserializeOwned>(&self, method: &str, params: Value) -> Result<T> {
        match self.call_raw(method, params).await? {
            Ok(val) => serde_json::from_value(val.clone())
                .with_context(|| format!("{} decode {method} result: {val}", self.name)),
            Err(e) => bail!("{} {method} failed: {e}", self.name),
        }
    }

    pub async fn frontier_momentum(&self) -> Result<RpcMomentum> {
        self.call("ledger.getFrontierMomentum", json!([])).await
    }

    pub async fn momentums_by_height(&self, height: u64, count: u64) -> Result<Vec<RpcMomentum>> {
        let val: Value = self
            .call("ledger.getMomentumsByHeight", json!([height, count]))
            .await?;
        let list = val
            .get("list")
            .cloned()
            .unwrap_or_else(|| Value::Array(Vec::new()));
        Ok(serde_json::from_value(list)?)
    }

    pub async fn momentum_at(&self, height: u64) -> Result<RpcMomentum> {
        let mut list = self.momentums_by_height(height, 1).await?;
        list.pop()
            .ok_or_else(|| anyhow!("{} missing momentum at height {height}", self.name))
    }

    #[allow(dead_code)]
    pub async fn sync_info(&self) -> Result<RpcSyncInfo> {
        self.call("stats.syncInfo", json!([])).await
    }

    pub async fn network_info(&self) -> Result<RpcNetworkInfo> {
        self.call("stats.networkInfo", json!([])).await
    }

    pub async fn account_info(&self, addr: Address) -> Result<Value> {
        self.call("ledger.getAccountInfoByAddress", json!([addr.to_string()]))
            .await
    }

    #[allow(dead_code)]
    pub async fn balance(&self, addr: Address, zts: ZenonTokenStandard) -> Result<I512> {
        let info = self.account_info(addr).await?;
        let key = zts.to_string();
        let bal_str = info
            .pointer(&format!("/balanceInfoMap/{key}/balance"))
            .and_then(Value::as_str)
            .unwrap_or("0");
        bal_str
            .parse::<I512>()
            .map_err(|_| anyhow!("invalid balance string {bal_str:?}"))
    }

    pub async fn frontier_account_block(&self, addr: Address) -> Result<Option<Value>> {
        let val: Value = self
            .call("ledger.getFrontierAccountBlock", json!([addr.to_string()]))
            .await?;
        if val.is_null() {
            Ok(None)
        } else {
            Ok(Some(val))
        }
    }

    pub async fn unconfirmed_blocks(&self, addr: Address) -> Result<Vec<Value>> {
        let val: Value = self
            .call(
                "ledger.getUnconfirmedBlocksByAddress",
                json!([addr.to_string(), 0, 500]),
            )
            .await?;
        Ok(val
            .get("list")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default())
    }

    pub async fn unreceived_blocks(&self, addr: Address) -> Result<Vec<Value>> {
        let val: Value = self
            .call(
                "ledger.getUnreceivedBlocksByAddress",
                json!([addr.to_string(), 0, 50]),
            )
            .await?;
        Ok(val
            .get("list")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default())
    }

    pub async fn block_by_hash(&self, hash: Hash) -> Result<Option<Value>> {
        let val: Value = self
            .call("ledger.getAccountBlockByHash", json!([hash.to_string()]))
            .await?;
        if val.is_null() {
            Ok(None)
        } else {
            Ok(Some(val))
        }
    }

    pub async fn plasma_info(&self, addr: Address) -> Result<RpcPlasmaInfo> {
        self.call("embedded.plasma.get", json!([addr.to_string()]))
            .await
    }

    pub async fn required_pow(
        &self,
        addr: Address,
        block_type: u64,
        to_addr: Address,
        data: &[u8],
    ) -> Result<RpcPowResponse> {
        let data_b64 = zenon_common::encoding::base64::encode_base64_std(data);
        let mut param = json!({
            "address": addr.to_string(),
            "blockType": block_type,
            "data": data_b64,
        });
        if block_type == BLOCK_TYPE_USER_SEND {
            param["toAddress"] = json!(to_addr.to_string());
        }
        self.call(
            "embedded.plasma.getRequiredPoWForAccountBlock",
            json!([param]),
        )
        .await
    }

    pub async fn sporks(&self) -> Result<Vec<Value>> {
        let val: Value = self.call("embedded.spork.getAll", json!([0, 100])).await?;
        Ok(val
            .get("list")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default())
    }

    pub async fn publish_block(&self, block: &AccountBlock) -> Result<Result<(), RpcErrorObj>> {
        let wire = serde_json::to_value(block.to_nom_marshal_json())?;
        match self
            .call_raw("ledger.publishRawTransaction", json!([wire]))
            .await?
        {
            Ok(_) => Ok(Ok(())),
            Err(e) => Ok(Err(e)),
        }
    }

    pub async fn publish_raw_json(&self, wire: Value) -> Result<Result<(), RpcErrorObj>> {
        match self
            .call_raw("ledger.publishRawTransaction", json!([wire]))
            .await?
        {
            Ok(_) => Ok(Ok(())),
            Err(e) => Ok(Err(e)),
        }
    }

    /// Waits until `hash` appears confirmed in a momentum (returns confirmation momentum height).
    pub async fn wait_confirmed(&self, hash: Hash, timeout: Duration) -> Result<u64> {
        let start = Instant::now();
        while start.elapsed() < timeout {
            if let Ok(Some(blk)) = self.block_by_hash(hash).await {
                if let Some(h) = blk
                    .pointer("/confirmationDetail/momentumHeight")
                    .and_then(Value::as_u64)
                {
                    if h > 0 {
                        return Ok(h);
                    }
                }
            }
            sleep(Duration::from_millis(500)).await;
        }
        bail!(
            "{}: block {hash} not confirmed within {}s",
            self.name,
            timeout.as_secs()
        )
    }

    /// Waits until the frontier momentum height reaches at least `target_height`.
    pub async fn wait_height(&self, target_height: u64, timeout: Duration) -> Result<RpcMomentum> {
        let start = Instant::now();
        while start.elapsed() < timeout {
            if let Ok(fm) = self.frontier_momentum().await {
                if fm.height >= target_height {
                    return Ok(fm);
                }
            }
            sleep(Duration::from_millis(500)).await;
        }
        let cur = self
            .frontier_momentum()
            .await
            .map(|m| m.height)
            .unwrap_or(0);
        bail!(
            "{}: did not reach height {target_height} within {}s (stuck at {cur})",
            self.name,
            timeout.as_secs()
        )
    }
}

/// Helper to build, PoW-solve, hash, and Ed25519-sign an `AccountBlock` against a live node's view.
#[derive(Clone)]
pub struct TestAccount {
    pub label: String,
    pub keypair: KeyPair,
    pub address: Address,
    pub chain_id: u64,
}

pub type BlockHook<'a> = Box<dyn FnOnce(&mut AccountBlock) + 'a>;

/// Optional mutation hooks applied during block construction for adversarial testing.
#[derive(Default)]
pub struct BlockMutator<'a> {
    /// Applied BEFORE `compute_hash()` and Ed25519 signing (valid signature over mutated fields).
    pub before_hash: Option<BlockHook<'a>>,
    /// Applied AFTER `compute_hash()` and Ed25519 signing (breaks hash/sig or tampers wire fields).
    pub after_sign: Option<BlockHook<'a>>,
    /// If true, skip automatic PoW solving (lets tests explicitly set `difficulty`/`nonce`).
    pub skip_pow: bool,
    /// Override PoW difficulty offset relative to required difficulty (e.g. `Some(-1)` for off-by-one).
    pub difficulty_delta: Option<i64>,
    /// Force PoW even if fused plasma is available.
    pub force_pow: bool,
}

impl TestAccount {
    pub fn new(label: impl Into<String>, keypair: KeyPair, chain_id: u64) -> Self {
        let address = keypair.address;
        Self {
            label: label.into(),
            keypair,
            address,
            chain_id,
        }
    }

    /// Determines `(height, previous_hash)` using the latest unconfirmed block if any, else frontier.
    pub async fn next_chain_tip(&self, rpc: &RpcClient) -> Result<(u64, Hash)> {
        let unconfirmed = rpc
            .unconfirmed_blocks(self.address)
            .await
            .unwrap_or_default();
        if let Some(last) = unconfirmed
            .iter()
            .max_by_key(|b| b.get("height").and_then(Value::as_u64).unwrap_or(0))
        {
            let h = last.get("height").and_then(Value::as_u64).unwrap_or(0);
            let hash_s = last.get("hash").and_then(Value::as_str).unwrap_or_default();
            if h > 0 && !hash_s.is_empty() {
                return Ok((h + 1, Hash::from_hex_panic(hash_s)));
            }
        }
        if let Some(frontier) = rpc.frontier_account_block(self.address).await? {
            let h = frontier.get("height").and_then(Value::as_u64).unwrap_or(0);
            let hash_s = frontier
                .get("hash")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if h > 0 && !hash_s.is_empty() {
                return Ok((h + 1, Hash::from_hex_panic(hash_s)));
            }
        }
        Ok((1, Hash::ZERO))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn build_block(
        &self,
        rpc: &RpcClient,
        block_type: u64,
        to_address: Address,
        zts: ZenonTokenStandard,
        amount: I512,
        data: Vec<u8>,
        from_block_hash: Hash,
        mutator: Option<BlockMutator<'_>>,
    ) -> Result<AccountBlock> {
        let (height, previous_hash) = self.next_chain_tip(rpc).await?;
        let fm = rpc.frontier_momentum().await?;
        let ack = HashHeight {
            hash: Hash::from_hex_panic(&fm.hash),
            height: fm.height,
        };
        let mut blk = AccountBlock {
            version: 1,
            chain_identifier: self.chain_id,
            block_type,
            address: self.address,
            to_address,
            amount: WireInt::from_i512(amount),
            token_standard: zts,
            from_block_hash,
            height,
            previous_hash,
            momentum_acknowledged: ack,
            data,
            public_key: self.keypair.public.to_vec(),
            ..AccountBlock::default()
        };

        let mut skip_pow = false;
        let mut difficulty_delta = None;
        let mut force_pow = false;
        let mut after_sign = None;

        if let Some(m) = mutator {
            skip_pow = m.skip_pow;
            difficulty_delta = m.difficulty_delta;
            force_pow = m.force_pow;
            after_sign = m.after_sign;
            if let Some(f) = m.before_hash {
                f(&mut blk);
            }
        }

        let req = rpc
            .required_pow(blk.address, blk.block_type, blk.to_address, &blk.data)
            .await;
        if let Ok(r) = req {
            if r.required_difficulty == 0 && !force_pow {
                blk.fused_plasma = if r.required_fused_plasma > 0 {
                    r.required_fused_plasma
                } else {
                    r.base_plasma
                };
            } else {
                blk.fused_plasma = if force_pow { 0 } else { r.available_plasma };
                let mut diff = if force_pow && r.required_difficulty == 0 {
                    r.base_plasma.max(21_000) * 1500
                } else {
                    r.required_difficulty
                };
                if let Some(delta) = difficulty_delta {
                    if delta < 0 {
                        diff = diff.saturating_sub(delta.unsigned_abs());
                    } else {
                        diff = diff.saturating_add(delta as u64);
                    }
                }
                if !skip_pow && diff > 0 {
                    let data_hash = get_account_block_hash(&blk);
                    let nonce = solve_pow_async(data_hash, diff).await?;
                    blk.difficulty = diff;
                    blk.nonce = nonce;
                }
            }
        } else if !skip_pow {
            // Node refused to price an intentionally malformed/adversarial block (e.g., bad ABI
            // or non-existent contract method); supply a sensible base fusedPlasma so the publish
            // path reaches the verifier/embedded rule being tested rather than failing on 0 plasma!
            blk.fused_plasma = 21_000 + (blk.data.len() as u64) * 68;
        }

        blk.hash = blk.compute_hash();
        blk.signature = self.keypair.sign(blk.hash.bytes()).to_vec();

        if let Some(f) = after_sign {
            f(&mut blk);
        }
        Ok(blk)
    }

    pub async fn send(
        &self,
        rpc: &RpcClient,
        to: Address,
        zts: ZenonTokenStandard,
        amount: I512,
        data: Vec<u8>,
    ) -> Result<AccountBlock> {
        let blk = self
            .build_block(
                rpc,
                BLOCK_TYPE_USER_SEND,
                to,
                zts,
                amount,
                data,
                Hash::ZERO,
                None,
            )
            .await?;
        match rpc.publish_block(&blk).await? {
            Ok(()) => Ok(blk),
            Err(e) => bail!("{} send from {} to {to} failed: {e}", rpc.name, self.label),
        }
    }

    pub async fn send_and_confirm(
        &self,
        rpc: &RpcClient,
        to: Address,
        zts: ZenonTokenStandard,
        amount: I512,
        data: Vec<u8>,
        timeout: Duration,
    ) -> Result<(AccountBlock, u64)> {
        let blk = self.send(rpc, to, zts, amount, data).await?;
        let h = rpc.wait_confirmed(blk.hash, timeout).await?;
        Ok((blk, h))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn send_and_confirm_both(
        &self,
        rpc: &RpcClient,
        peer: &RpcClient,
        to: Address,
        zts: ZenonTokenStandard,
        amount: I512,
        data: Vec<u8>,
        timeout: Duration,
    ) -> Result<(AccountBlock, u64)> {
        let (blk, h) = self
            .send_and_confirm(rpc, to, zts, amount, data, timeout)
            .await?;
        peer.wait_confirmed(blk.hash, timeout).await?;
        Ok((blk, h))
    }

    /// Receives all currently pending unreceived blocks on `rpc` and ensures `peer` confirms them too.
    pub async fn receive_all_both(
        &self,
        rpc: &RpcClient,
        peer: &RpcClient,
        timeout: Duration,
    ) -> Result<usize> {
        let unreceived = rpc.unreceived_blocks(self.address).await?;
        let mut received = Vec::new();
        for item in &unreceived {
            let Some(h_str) = item.get("hash").and_then(Value::as_str) else {
                continue;
            };
            let h = Hash::from_hex_panic(h_str);
            let recv = self.receive(rpc, h, None).await?;
            received.push(recv.hash);
        }
        for h in &received {
            rpc.wait_confirmed(*h, timeout).await?;
            peer.wait_confirmed(*h, timeout).await?;
        }
        Ok(received.len())
    }

    pub async fn receive(
        &self,
        rpc: &RpcClient,
        from_hash: Hash,
        mutator: Option<BlockMutator<'_>>,
    ) -> Result<AccountBlock> {
        let blk = self
            .build_block(
                rpc,
                BLOCK_TYPE_USER_RECEIVE,
                Address::ZERO,
                ZenonTokenStandard::ZERO,
                I512::ZERO,
                Vec::new(),
                from_hash,
                mutator,
            )
            .await?;
        match rpc.publish_block(&blk).await? {
            Ok(()) => Ok(blk),
            Err(e) => bail!(
                "{} receive {from_hash} by {} failed: {e}",
                rpc.name,
                self.label
            ),
        }
    }

    /// Receives all currently pending unreceived blocks for this account and waits for confirmation.
    #[allow(dead_code)]
    pub async fn receive_all(&self, rpc: &RpcClient, timeout: Duration) -> Result<usize> {
        let unreceived = rpc.unreceived_blocks(self.address).await?;
        let mut received = Vec::new();
        for item in &unreceived {
            let Some(h_str) = item.get("hash").and_then(Value::as_str) else {
                continue;
            };
            let h = Hash::from_hex_panic(h_str);
            let recv = self.receive(rpc, h, None).await?;
            received.push(recv.hash);
        }
        for h in &received {
            rpc.wait_confirmed(*h, timeout).await?;
        }
        Ok(received.len())
    }
}

pub async fn solve_pow_async(data_hash: Hash, difficulty: u64) -> Result<zenon_nom::Nonce> {
    tokio::task::spawn_blocking(move || get_pow_nonce(difficulty, data_hash))
        .await
        .map_err(|e| anyhow!("PoW task join error: {e}"))
}

/// Result of submitting an identical adversarial block to BOTH a Go node and a Rust node.
#[derive(Debug, Clone)]
pub struct DiffPublishResult {
    pub go_res: Result<(), String>,
    pub rs_res: Result<(), String>,
}

impl DiffPublishResult {
    pub fn both_rejected(&self) -> bool {
        self.go_res.is_err() && self.rs_res.is_err()
    }

    pub fn both_accepted(&self) -> bool {
        self.go_res.is_ok() && self.rs_res.is_ok()
    }

    /// One node takes the block and the other refuses it.
    pub fn diverged(&self) -> bool {
        self.go_res.is_ok() != self.rs_res.is_ok()
    }

    /// Both refuse the block, but not with the same code and text.
    pub fn other_words(&self) -> bool {
        self.both_rejected() && self.go_res != self.rs_res
    }
}

/// Submits the exact same wire JSON `AccountBlock` to both `go_rpc` and `rs_rpc` concurrently
/// (typically used for adversarial / refusal differential testing).
pub async fn publish_differential(
    go_rpc: &RpcClient,
    rs_rpc: &RpcClient,
    block: &AccountBlock,
) -> Result<DiffPublishResult> {
    let wire = serde_json::to_value(block.to_nom_marshal_json())?;
    publish_differential_json(go_rpc, rs_rpc, wire).await
}

/// How often a momentum may come while a block is sent to two nodes.
const PUBLISH_TRIES: usize = 10;

pub async fn publish_differential_json(
    go_rpc: &RpcClient,
    rs_rpc: &RpcClient,
    wire: Value,
) -> Result<DiffPublishResult> {
    // A refusal may name a price or a height, which a momentum between the two answers changes.
    // So nodes that refuse with different texts are asked again if that happened, and only then.
    let rpcs = [go_rpc.clone(), rs_rpc.clone()];
    for _ in 0..PUBLISH_TRIES {
        let before = same_frontier(&rpcs).await;
        let (go_raw, rs_raw) = tokio::join!(
            go_rpc.publish_raw_json(wire.clone()),
            rs_rpc.publish_raw_json(wire.clone())
        );
        let res = DiffPublishResult {
            go_res: go_raw?.map_err(|e| e.to_string()),
            rs_res: rs_raw?.map_err(|e| e.to_string()),
        };
        if !res.other_words() {
            return Ok(res);
        }
        let after = same_frontier(&rpcs).await;
        if before.zip(after).is_some_and(|(b, a)| b.hash == a.hash) {
            return Ok(res);
        }
        quiet_frontier(&rpcs, Duration::from_secs(60)).await?;
    }
    bail!("a momentum came each of {PUBLISH_TRIES} times while a block was sent to two nodes")
}
