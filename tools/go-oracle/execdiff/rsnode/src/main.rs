//! The zenon-rs side of the go-zenon-v1 / zenon-rs execution differential: one JSON request per
//! line on stdin, one JSON answer per line on file descriptor 3. There is no protocol logic here:
//! the node is the one of `crates/zenon-node/tests/v1_execution`, plus the real pillar workers.

use std::io::{BufRead, Write};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use zenon_chain::{Chain, ChainError, Genesis, PriceGrace};
use zenon_common::cancel::CancellationToken;
use zenon_common::encoding::hex::{decode_hex, encode_hex};
use zenon_common::fs_lock::ScratchDir;
use zenon_common::time::unix_secs_to_system_time;
use zenon_common::types::{Address, Hash, HashHeight};
use zenon_consensus::{Consensus, ProducerEvent};
use zenon_node::node::config::Config;
use zenon_node::node::rollback::{rollback, RollbackOptions, RollbackTarget};
use zenon_nom::{
    decode_detailed_momentum, encode_detailed_momentum, AccountBlock, AccountBlockTransaction,
    DetailedMomentum, BLOCK_TYPE_CONTRACT_RECEIVE, BLOCK_TYPE_CONTRACT_SEND,
};
use zenon_pillar::{new_pillar_with_supervisor, ExecutionReceipt, Manager, ReceiptListener};
use zenon_protocol::attribution::BatchAttribution;
use zenon_protocol::pipeline::{
    preverify_momentum_cached, VerifyingKeyCache, DEFAULT_VK_CACHE_CAP,
};
use zenon_protocol::{Broadcaster, ChainManager, ProtocolError, SyncInfo, SyncState};
use zenon_store::{StoreConfig, VersionedStore};
use zenon_vm::VmExecError;
use zenon_wallet::KeyPair;

#[path = "../../../../../crates/zenon-node/tests/v1_execution/mod.rs"]
mod v1_execution;
use v1_execution::Failure::{self, Broken, Refused};

/// Stands in for the network: stores what the pillar workers broadcast in the local chain.
struct LocalBroadcaster {
    chain: Arc<Chain>,
    produced: Mutex<Option<DetailedMomentum>>,
    errors: Mutex<Vec<String>>,
}

impl LocalBroadcaster {
    fn error(&self, what: &str, e: &dyn std::fmt::Display) {
        self.errors.lock().unwrap().push(format!("{what}: {e}"));
    }
}

impl Broadcaster for LocalBroadcaster {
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

    fn create_momentum(&self, build: &zenon_protocol::BuildMomentum<'_>) {
        let insert = self.chain.acquire_insert("execdiff create-momentum");
        let Some((transaction, detailed)) = build(&insert) else {
            return;
        };
        let changes = transaction.changes.clone();
        let momentum = transaction.momentum.clone();
        if let Err(e) = self.chain.add_momentum_transaction(&insert, transaction) {
            self.error("momentum", &e);
            return;
        }
        if let Err(e) = self
            .chain
            .update_cache(&insert, &detailed, changes.as_ref())
        {
            // As in production: a momentum whose cache update failed is not sent to anybody.
            self.error("cache", &e);
            return;
        }
        insert.unlock();
        let store = self
            .chain
            .get_frontier_momentum_store()
            .expect("frontier store");
        match store.prefetch_momentum(&momentum) {
            Ok(stored) => {
                // What goes on the wire is the momentum as it was built.
                if encode_detailed_momentum(&stored) != encode_detailed_momentum(&detailed) {
                    self.error("built and stored momentum differ", &"");
                }
                *self.produced.lock().unwrap() = Some(detailed);
            }
            Err(e) => self.error("prefetch", &e),
        }
    }

    fn create_account_block(
        &self,
        transaction: AccountBlockTransaction,
        insert: &zenon_protocol::InsertAccountBlock<'_>,
    ) -> Result<(), ChainError> {
        let header = format!("{:?}", transaction.block.header());
        let added = insert(transaction);
        if let Err(e) = &added {
            self.error(&header, e);
        }
        added
    }
}

struct Node {
    pillars: Vec<Arc<dyn Manager>>,
    runtime: tokio::runtime::Runtime,
    broadcaster: Arc<LocalBroadcaster>,
    /// Hash of the send and the reason its contract receive reverted, for the current momentum.
    reasons: Arc<Mutex<Vec<(Hash, String)>>>,
    /// After the pillars, because they work on this chain.
    core: v1_execution::Node,
}

impl Drop for Node {
    fn drop(&mut self) {
        for pillar in &self.pillars {
            let stopped = self.runtime.block_on(pillar.stop());
            if !std::thread::panicking() {
                stopped.expect("stop a pillar");
            }
        }
    }
}

fn broken(reason: impl std::fmt::Display) -> Failure {
    Broken(reason.to_string())
}

fn hex_bytes(v: &Value) -> Result<Vec<u8>, Failure> {
    decode_hex(v.as_str().ok_or_else(|| broken("not a string"))?).map_err(broken)
}

impl Node {
    fn start(request: &Value) -> Result<Self, Failure> {
        let genesis = request["genesis"]
            .as_str()
            .ok_or_else(|| broken("genesis missing"))?;
        let params = &request["params"];
        let core = if request["disk"] == true {
            let dir = ScratchDir::new("rsnode").map_err(broken)?;
            std::fs::create_dir(dir.path().join("nom")).map_err(broken)?;
            Self::start_on_disk(Arc::new(dir), params, genesis)?
        } else {
            v1_execution::Node::start(params, genesis)?
        };
        Self::with_pillars(core, request)
    }

    /// Starts from the data directory `dir`, whether or not it has a chain.
    fn start_on_disk(
        dir: Arc<ScratchDir>,
        params: &Value,
        genesis: &str,
    ) -> Result<v1_execution::Node, Failure> {
        let store = VersionedStore::open_redb(&dir.path().join("nom"), StoreConfig::default());
        v1_execution::Node::start_with(store.map_err(broken)?, dir, params, genesis)
    }

    /// Stops the node, takes the chain in its data directory back as `znnd rollback` does, and starts
    /// it again. `init` is the request it was started with.
    fn rolled_back(self, height: u64, init: &Value) -> Result<(Self, Value), Failure> {
        let dir = Arc::clone(&self.core.dir);
        let params = Arc::clone(&self.core.params);
        drop(self);
        let config = Config {
            data_path: dir.path().to_string_lossy().into_owned(),
            ..Config::default()
        };
        let options = RollbackOptions {
            params,
            ..RollbackOptions::new(RollbackTarget::Height(height))
        };
        let done = rollback(&CancellationToken::new(), &config, options);
        let done = done.map_err(|failed| Refused(failed.error.to_string()))?;
        let at = |id: HashHeight| format!("{} {}", id.height, encode_hex(id.hash.as_bytes()));
        // As `Rollback` of the driver says it.
        let summary = format!(
            "from {} to {} in {} chunks, cache {} {} -> {}",
            at(done.from),
            at(done.current),
            done.chunks_completed,
            done.cache_action,
            done.cache_from,
            done.cache_to,
        );
        let genesis = init["genesis"].as_str().unwrap_or_default();
        let core = Self::start_on_disk(dir, &init["params"], genesis)?;
        let node = Self::with_pillars(core, init)?;
        Ok((node, json!({"ok": true, "rollback": summary})))
    }

    fn with_pillars(core: v1_execution::Node, request: &Value) -> Result<Self, Failure> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .max_blocking_threads(2)
            .enable_time()
            .build()
            .map_err(broken)?;
        let broadcaster = Arc::new(LocalBroadcaster {
            chain: Arc::clone(&core.chain),
            produced: Mutex::default(),
            errors: Mutex::default(),
        });
        let reasons = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&reasons);
        let listener: ReceiptListener = Arc::new(
            move |receipt: &ExecutionReceipt, error: Option<&VmExecError>| {
                if let Some(e) = error {
                    sink.lock()
                        .unwrap()
                        .push((receipt.send_hash, e.to_string()));
                }
            },
        );
        let _guard = runtime.enter();
        let mut pillars: Vec<Arc<dyn Manager>> = Vec::new();
        let keys = request["keys"].as_array();
        for key in keys.ok_or_else(|| broken("keys missing"))? {
            let seed: [u8; 32] = hex_bytes(key)?
                .try_into()
                .map_err(|_| broken("seed length"))?;
            let pillar = new_pillar_with_supervisor(
                Arc::clone(&core.chain),
                Arc::clone(&core.consensus) as Arc<dyn Consensus>,
                Arc::clone(&broadcaster) as Arc<dyn Broadcaster>,
                Arc::clone(&core.supervisor),
                Arc::clone(&core.params),
            );
            pillar.set_receipt_listener(Some(Arc::clone(&listener)));
            pillar.set_coin_base(Some(Arc::new(KeyPair::from_seed(seed))));
            // Not started: the driver says which slots there are.
            pillar.init().map_err(broken)?;
            pillars.push(pillar);
        }
        drop(_guard);
        Ok(Self {
            pillars,
            runtime,
            broadcaster,
            reasons,
            core,
        })
    }

    fn genesis_hash(&self) -> String {
        encode_hex(
            Genesis::get_genesis_momentum(&*self.core.chain)
                .hash
                .as_bytes(),
        )
    }

    /// Lets the pillar worker elected for time `t` make its momentum. A node that makes none has
    /// refused to, so that the driver reports a difference and not a broken harness; a panic is no
    /// verdict and breaks the node.
    fn produce(&self, t: i64) -> Result<Value, Failure> {
        let start_time = unix_secs_to_system_time(t);
        self.core.clock.set_unix(t);
        self.broadcaster.produced.lock().unwrap().take();
        self.broadcaster.errors.lock().unwrap().clear();
        self.reasons.lock().unwrap().clear();

        let producer = self
            .core
            .consensus
            .get_momentum_producer(start_time)
            .map_err(|e| self.core.refusal(e))?;
        let pillar = self
            .pillars
            .iter()
            .find(|p| p.get_coin_base() == Some(producer));
        let pillar = pillar.ok_or_else(|| Refused(format!("no key for producer {producer}")))?;
        let pillar = Arc::clone(pillar);
        let event = ProducerEvent {
            start_time,
            end_time: start_time + Duration::from_secs(10),
            producer,
            name: String::new(),
        };
        let (done, finished) = mpsc::sync_channel(1);
        self.runtime.spawn(async move {
            if let Some(task) = pillar.process(event).await {
                task.wait().await;
            }
            let _ = done.send(());
        });
        finished
            .recv()
            .map_err(|_| Broken("the producer task panicked".into()))?;

        let errors = std::mem::take(&mut *self.broadcaster.errors.lock().unwrap());
        // An error means that its own momentum or one of its own blocks did not get into its chain or
        // pool.
        if !errors.is_empty() {
            let reason = format!("errors while producing: {errors:?}");
            return Err(self.core.refusal(reason));
        }
        let produced = self.broadcaster.produced.lock().unwrap().take();
        let detailed = produced.ok_or_else(|| {
            self.core
                .refusal("the producer made no momentum and reported no error")
        })?;
        let wire = encode_detailed_momentum(&detailed).map_err(|e| Refused(e.to_string()))?;
        let reasons: Vec<Value> = std::mem::take(&mut *self.reasons.lock().unwrap())
            .into_iter()
            .map(|(send, reason)| json!([encode_hex(send.as_bytes()), reason]))
            .collect();
        Ok(json!({"ok": true, "m": encode_hex(&wire), "reasons": reasons}))
    }

    /// Imports momentums as `ProtocolManager::import_from_download` does with the batch of a sync
    /// session, and returns the verdict as a `batchVerdict` of the driver, and the frontier.
    fn import_batch(&self, wires: &Value, now: i64) -> Result<Value, Failure> {
        let wires = wires.as_array().ok_or_else(|| broken("batch missing"))?;
        let mut keys = VerifyingKeyCache::new(DEFAULT_VK_CACHE_CAP);
        let mut batch = Vec::new();
        let mut deliverers = Vec::new();
        for (i, wire) in wires.iter().enumerate() {
            batch.push(Arc::new(
                decode_detailed_momentum(&hex_bytes(wire)?).map_err(broken)?,
            ));
            deliverers.push(Arc::from((i + 1).to_string()));
        }
        let bridge: &dyn ChainManager = &*self.core.bridge;
        self.core.clock.set_unix(now);
        for detailed in &batch {
            bridge.prefetch_hint(detailed);
        }
        let preverified: Vec<_> = batch
            .iter()
            .map(|detailed| preverify_momentum_cached((**detailed).clone(), &mut keys))
            .collect();
        let (index, moved, error) = bridge.insert_preverified_chain(&preverified);
        let fatal = self.core.fatal.lock().unwrap().take();
        // The node also reports an unknown spork as fatal, which it is; the driver compares it.
        let unknown_spork = error.as_ref().is_some_and(|e| e.is_unimplemented_spork());
        if let Some(reason) = fatal.filter(|_| !unknown_spork) {
            return Err(broken(format!("{reason}: {error:?}")));
        }
        let from = BatchAttribution {
            session: Arc::from("0"),
            deliverers,
        };
        let mut verdict = json!({});
        verdict["kind"] = json!(match &error {
            None if moved => "taken",
            None => "already canonical",
            Some(_) if unknown_spork => "unknown spork",
            Some(e) if e.is_batch_misplaced() => "misplaced",
            Some(e) if e.is_batch_inconclusive() => "not longer",
            Some(e) => {
                let culprit = from.culprit(&batch, index, e);
                if culprit.is_some() || e.is_import_deferred() {
                    let detailed = batch.get(index).ok_or_else(|| broken(e))?;
                    let momentum = detailed.momentum.identifier();
                    verdict["height"] = json!(momentum.height);
                    verdict["hash"] = json!(encode_hex(momentum.hash.as_bytes()));
                }
                if let Some(peer) = culprit {
                    verdict["peer"] = json!(peer.parse::<usize>().map_err(broken)?);
                }
                match culprit {
                    Some(_) if e.quarantines_peer() => "rejected",
                    // The sync leaves this peer, and may come back to it at once.
                    Some(_) => "dropped",
                    None if e.is_import_deferred() => "deferred",
                    None => match self.core.refusal(e) {
                        Refused(_) => "refused",
                        failure => return Err(failure),
                    },
                }
            }
        });
        verdict["text"] = json!(match &error {
            Some(ProtocolError::ImportDeferred { cause, .. }) => {
                cause.as_ref().map(ToString::to_string).unwrap_or_default()
            }
            Some(e) => e.to_string(),
            None => String::new(),
        });
        let store = self.core.chain.get_frontier_momentum_store();
        let store = store.ok_or_else(|| broken("no frontier store"))?;
        let at = store.identifier().map_err(broken)?;
        let frontier = json!({"height": at.height, "hash": encode_hex(at.hash.as_bytes())});
        Ok(json!({"ok": true, "batch": verdict, "frontier": frontier}))
    }

    /// What this node generates for the send that contract receive `block` answers.
    fn generated(&self, block: &AccountBlock) -> Result<Value, String> {
        let store = self
            .core
            .chain
            .get_frontier_momentum_store()
            .ok_or("no frontier store")?;
        let send = store
            .get_account_block_by_hash(block.from_block_hash)
            .map_err(|e| e.to_string())?;
        let execution = self
            .core
            .supervisor
            .generate_auto_receive(&send.ok_or("send not found")?)
            .map_err(|e| e.to_string())?;
        let made = &execution.transaction.block;
        let descendants: Vec<Value> = made
            .descendant_blocks
            .iter()
            .map(|d| {
                json!({
                    "to": d.to_address.to_string(), "zts": d.token_standard.to_string(),
                    "amount": d.amount.to_string(), "data": encode_hex(&d.data),
                })
            })
            .collect();
        let changes = execution.transaction.changes.iter().flat_map(|c| c.iter());
        let patch: Vec<Value> = changes
            .map(|(k, v)| json!([encode_hex(k), v.map(encode_hex)]))
            .collect();
        Ok(json!({
            "same": made.hash == block.hash && made.changes_hash == block.changes_hash,
            "cause": execution.returned_error.as_ref().map(ToString::to_string),
            "gen": {
                "hash": encode_hex(made.hash.as_bytes()),
                "changes_hash": encode_hex(made.changes_hash.as_bytes()),
                "data": encode_hex(&made.data),
                "descendants": descendants,
            },
            "patch": patch,
        }))
    }

    /// Applies the blocks of a refused momentum one by one to the pool, under the rules for blocks
    /// inside a momentum, and reports, for every contract receive, what this node generates for the
    /// same send.
    fn explain(&self, wire: &[u8]) -> Result<Value, Failure> {
        let detailed =
            decode_detailed_momentum(wire).map_err(|e| Refused(format!("decode: {e}")))?;
        let mut rows = Vec::new();
        for block in &detailed.account_blocks {
            if block.block_type == BLOCK_TYPE_CONTRACT_SEND {
                continue; // applied with the receive it belongs to
            }
            let mut row = json!({});
            if block.block_type == BLOCK_TYPE_CONTRACT_RECEIVE {
                row = self
                    .generated(block)
                    .unwrap_or_else(|e| json!({ "gen_err": e }));
            }
            row["block"] = json!(encode_hex(block.hash.as_bytes()));
            row["addr"] = json!(block.address.to_string());
            row["type"] = json!(block.block_type);
            let applied = self
                .core
                .supervisor
                .apply_block_in_momentum(&mut block.clone(), detailed.momentum.height);
            match applied {
                Ok(transaction) => {
                    let insert = self.core.chain.acquire_insert("execdiff explain");
                    if let Err(e) = self.core.chain.add_account_block_transaction_with_grace(
                        &insert,
                        transaction,
                        PriceGrace::Strict,
                    ) {
                        row["pool_err"] = json!(e.to_string());
                    }
                    rows.push(row);
                }
                Err(e) => {
                    row["apply_err"] = json!(e.to_string());
                    rows.push(row);
                    break;
                }
            }
        }
        Ok(json!(rows))
    }

    /// The last block of an account, blocks that wait in the pool included, and how many those are.
    fn last_block(&self, address: &Value) -> Result<Value, Failure> {
        let address = Address::from_bytes(&hex_bytes(address)?).map_err(broken)?;
        let store = self.core.chain.get_frontier_account_store(address);
        let last = store.identifier().map_err(broken)?;
        let hash = encode_hex(last.hash.as_bytes());
        // Not the list of the waiting blocks: that leaves out those which a momentum has.
        let waiting = self.core.chain.account_pool().batch_count(address);
        Ok(json!({"height": last.height, "hash": hash, "waiting": waiting}))
    }

    fn dump(&self, path: &str) -> Result<u64, Failure> {
        let file = std::fs::File::create(path).map_err(broken)?;
        let mut out = std::io::BufWriter::new(file);
        let mut written = Ok(());
        let entries = self.core.dump(|line| {
            if written.is_ok() {
                written = out.write_all(line.as_bytes());
            }
        })?;
        written.and_then(|()| out.flush()).map_err(broken)?;
        Ok(entries)
    }

    fn answer(&self, request: &Value) -> Result<Value, Failure> {
        let time = || request["t"].as_i64().ok_or_else(|| broken("t missing"));
        match request["op"].as_str().unwrap_or_default() {
            "submit" => {
                let grace = match request["peer"].as_bool() {
                    Some(true) => PriceGrace::ParentMomentum,
                    Some(false) => PriceGrace::Strict,
                    None => return Err(broken("peer missing")),
                };
                self.core.submit(&hex_bytes(&request["block"])?, grace)?;
                Ok(json!({"ok": true}))
            }
            "last_blocks" => {
                let addresses = request["addresses"].as_array();
                let addresses = addresses.ok_or_else(|| broken("addresses missing"))?;
                let last: Result<Vec<_>, _> =
                    addresses.iter().map(|a| self.last_block(a)).collect();
                Ok(json!({"ok": true, "last": last?}))
            }
            "produce" => self.produce(time()?),
            "import" => self
                .core
                .import(&hex_bytes(&request["m"])?, time()?)
                .map(|()| json!({"ok": true})),
            "import_batch" => self.import_batch(&request["batch"], time()?),
            "dump" => self
                .dump(
                    request["path"]
                        .as_str()
                        .ok_or_else(|| broken("path missing"))?,
                )
                .map(|entries| json!({"ok": true, "n": entries})),
            "explain" => self
                .explain(&hex_bytes(&request["m"])?)
                .map(|rows| json!({"ok": true, "blocks": rows})),
            op => Err(Broken(format!("unknown op {op}"))),
        }
    }
}

fn main() {
    zenon_common::logs::init_logging("crit");
    // Not stdout: the node prints notices there.
    let mut answers = std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/fd/3")
        .expect("fd 3");
    let mut node: Option<Node> = None;
    let mut init = Value::Null;
    for line in std::io::stdin().lock().lines() {
        let request: Value = serde_json::from_str(&line.expect("stdin")).expect("JSON request");
        let answer = match request["op"].as_str() {
            Some("quit") => break,
            Some("init") => Node::start(&request).map(|started| {
                let genesis = started.genesis_hash();
                node = Some(started);
                init = request.clone();
                json!({"ok": true, "genesis": genesis})
            }),
            Some("rollback") => node
                .take()
                .ok_or_else(|| broken("init comes first"))
                .and_then(|n| n.rolled_back(request["height"].as_u64().unwrap_or_default(), &init))
                .map(|(started, answer)| {
                    node = Some(started);
                    answer
                }),
            _ => node
                .as_ref()
                .ok_or_else(|| broken("init comes first"))
                .and_then(|n| n.answer(&request)),
        };
        let answer = answer.unwrap_or_else(
            |e| json!({"ok": false, "refused": matches!(e, Refused(_)), "err": e.to_string()}),
        );
        writeln!(answers, "{answer}")
            .and_then(|()| answers.flush())
            .expect("answer");
    }
}
