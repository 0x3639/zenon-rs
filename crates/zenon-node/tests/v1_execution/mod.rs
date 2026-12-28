//! A zenon-rs node (chain, consensus, verifier, supervisor, chain bridge) that is driven one
//! momentum at a time. `tests/v1_execution_chains.rs` imports recorded go-zenon-v1 chains with it;
//! the lockstep node in `tools/go-oracle/execdiff/rsnode` includes this file and adds pillars.
//! The wiring is the one of `Zenon::assemble`, over a store in memory, or any other, and a mock
//! clock.

use std::fmt::{self, Display};
use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use zenon_chain::{Chain, PriceGrace};
use zenon_common::encoding::hex::{decode_hex, encode_hex};
use zenon_common::fs_lock::ScratchDir;
use zenon_common::params::ProtocolParams;
use zenon_common::storage::{KvError, KvRead};
use zenon_common::time::{Clock, MockClock};
use zenon_common::types::Address;
use zenon_consensus::{Consensus, ConsensusImpl, ConsensusVerifier};
use zenon_genesis::{check_genesis, decode_genesis_config_json, new_genesis_with_params};
use zenon_nom::{decode_account_block, decode_detailed_momentum, encode_detailed_momentum};
use zenon_protocol::{
    new_chain_bridge_with_clock, tokio_now, ChainManager, FatalHandler, ProtocolError,
};
use zenon_store::{StoreConfig, StoreError, VersionedStore};
use zenon_vm::verifier::{
    new_verifier_with_params, CanonicalBasePlasmaFunc, Verifier, VerifierError,
};
use zenon_vm::{
    canonical_base_plasma_with_params, new_supervisor_with_params, Supervisor, VmExecError,
};

/// Why the node did not do what it was asked to do.
#[derive(Debug)]
pub enum Failure {
    /// The verdict of the node: it refuses this genesis, block or momentum.
    Refused(String),
    /// Anything else that went wrong. It says nothing about the input.
    Broken(String),
}

impl Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(reason) | Self::Broken(reason) => f.write_str(reason),
        }
    }
}

fn refused(reason: impl Display) -> Failure {
    Failure::Refused(reason.to_string())
}

fn broken(reason: impl Display) -> Failure {
    Failure::Broken(reason.to_string())
}

/// Whether `reason` contains an error of a store that is closed, corrupt or cannot be read, or an
/// internal error of the verifier. It looks for the text, because the verifier and the VM pass on
/// only that.
fn names_local_failure(reason: &str) -> bool {
    let failures = [
        StoreError::Io(io::Error::other("")).to_string(),
        StoreError::Corrupt(String::new()).to_string(),
        StoreError::Closed.to_string(),
        KvError::Io(String::new()).to_string(),
        KvError::Corrupt(String::new()).to_string(),
        KvError::Closed.to_string(),
        VerifierError::InternalSentinel.to_string(),
    ];
    failures.iter().any(|failure| reason.contains(failure))
}

// The import test uses only a part of what the lockstep node needs.
#[allow(dead_code)]
pub struct Node {
    pub params: Arc<ProtocolParams>,
    pub clock: Arc<MockClock>,
    pub chain: Arc<Chain>,
    pub consensus: Arc<ConsensusImpl>,
    pub supervisor: Arc<Supervisor>,
    pub bridge: Box<dyn ChainManager>,
    /// Set when the node reports that it cannot go on; a real node stops then.
    pub fatal: Arc<Mutex<Option<String>>>,
    /// The last field, because the store writes here until everything above is gone.
    pub dir: Arc<ScratchDir>,
}

/// The pools of a chain refer to each other until the chain is stopped, so without this the store
/// and its thread would live as long as the process.
impl Drop for Node {
    fn drop(&mut self) {
        let consensus = self.consensus.stop();
        let chain = self.chain.stop();
        if !std::thread::panicking() {
            consensus.expect("stop the consensus");
            chain.expect("stop the chain");
        }
    }
}

/// Protocol parameters as `rustParams` in `tools/go-oracle/execdiff/driver/setup.go` writes them.
fn protocol_params(p: &Value, clock: Arc<MockClock>) -> ProtocolParams {
    let int = |k: &str| {
        p[k].as_i64()
            .unwrap_or_else(|| panic!("integer parameter {k} missing"))
    };
    let uint = |k: &str| {
        p[k].as_u64()
            .unwrap_or_else(|| panic!("integer parameter {k} missing"))
    };
    let size = |k: &str| usize::try_from(uint(k)).expect("size parameter");
    let address = |k: &str| {
        let hex = p[k]
            .as_str()
            .unwrap_or_else(|| panic!("address parameter {k} missing"));
        Address::from_bytes(&decode_hex(hex).expect("hex address")).expect("20-byte address")
    };

    let mut x = ProtocolParams::alphanet();
    x.clock = clock as Arc<dyn Clock>;
    x.spork_address = Some(address("spork_address"));
    x.community_spork_address = address("community_spork_address");
    x.community_spork_address_start_height = uint("comm_start");
    x.community_spork_address_end_height = uint("comm_end");
    x.community_spork_address_renewal_start_height = uint("comm_renewal_start");
    x.community_spork_address_renewal_end_height = uint("comm_renewal_end");
    x.spork_min_height_delay = uint("spork_delay");
    x.momentums_per_epoch = int("momentums_per_epoch");
    x.update_min_num_momentums = uint("update_min");
    x.reward_time_limit = int("reward_time_limit");
    x.max_reward_epochs_per_call = size("max_reward_epochs_per_call");
    x.accelerator_duration = int("accelerator_duration");
    x.accelerator_project_voting_period = int("accelerator_voting");
    x.max_blocks_per_update = size("max_blocks_per_update");
    x.pillar_epoch_lock_time = int("pillar_lock");
    x.pillar_epoch_revoke_time = int("pillar_revoke");
    x.sentinel_lock_time_window = int("sentinel_lock");
    x.sentinel_revoke_time_window = int("sentinel_revoke");
    x.stake_time_unit_sec = int("stake_unit");
    x.stake_time_min_sec = int("stake_min");
    x.stake_time_max_sec = int("stake_max");
    x.fuse_expiration = uint("fuse_expiration");
    x.initial_bridge_administrator = address("bridge_admin");
    x.min_guardians = size("min_guardians");
    x.max_guardians = size("max_guardians");
    x.min_administrator_delay = uint("admin_delay");
    x.min_soft_delay = uint("soft_delay");
    x.min_unhalt_duration_in_momentums = uint("unhalt");
    x.epoch_duration = Duration::from_secs(uint("epoch_duration"));
    x.receiver_mismatch_enforcement_height = uint("receiver_mismatch");
    x.contract_receive_rules_enforcement_height = uint("contract_receive_rules");
    // Only a run with small pools has these.
    if p["pool_per_account"].is_u64() {
        x.max_uncommitted_blocks_per_account = uint("pool_per_account");
        x.max_uncommitted_accounts = size("pool_accounts");
        x.max_uncommitted_blocks_total = size("pool_total");
        x.uncommitted_user_block_ttl = uint("pool_ttl");
    }
    x
}

impl Node {
    /// Starts a node at the given genesis (go-zenon-v1 genesis JSON).
    pub fn start(params: &Value, genesis_json: &str) -> Result<Self, Failure> {
        let dir = ScratchDir::new("v1-execution").map_err(broken)?;
        let store = VersionedStore::open_mem(dir.path(), StoreConfig::default()).map_err(broken)?;
        Self::start_with(store, Arc::new(dir), params, genesis_json)
    }

    /// The same with `store`, which is in `dir`.
    pub fn start_with(
        store: VersionedStore,
        dir: Arc<ScratchDir>,
        params: &Value,
        genesis_json: &str,
    ) -> Result<Self, Failure> {
        let genesis_time = params["genesis_time"]
            .as_i64()
            .ok_or_else(|| broken("genesis_time missing"))?;
        let clock = Arc::new(MockClock::from_unix(genesis_time));
        let params = Arc::new(protocol_params(params, Arc::clone(&clock)));
        let config = decode_genesis_config_json(genesis_json.as_bytes())
            .map_err(|e| refused(format!("genesis decode: {e}")))?;
        check_genesis(Some(&config)).map_err(|e| refused(format!("genesis check: {e}")))?;
        let genesis = new_genesis_with_params(&config, Arc::clone(&params));

        let chain = Chain::with_params(
            store,
            "v1-execution",
            true,
            Some(genesis),
            Arc::clone(&params),
        );
        let consensus =
            ConsensusImpl::from_chain_with_params(Arc::clone(&chain), Arc::clone(&params), true);
        let plasma_params = Arc::clone(&params);
        let base_plasma: CanonicalBasePlasmaFunc = Arc::new(move |context, block| {
            let context = context.ok_or_else(|| VerifierError::Other("chain missing".into()))?;
            canonical_base_plasma_with_params(context, block, Arc::clone(&plasma_params))
                .map_err(VmExecError::into_verifier_error)
        });
        let verifier: Arc<dyn Verifier> = Arc::new(new_verifier_with_params(
            Arc::clone(&chain),
            Some(Arc::clone(&consensus) as Arc<dyn Consensus>),
            base_plasma,
            Arc::clone(&params),
        ));
        let supervisor = Arc::new(new_supervisor_with_params(
            Some(Arc::clone(&chain)),
            Some(Arc::clone(&consensus) as Arc<dyn Consensus>),
            Arc::clone(&params),
        ));
        let fatal = Arc::new(Mutex::new(None));
        let stopped = Arc::clone(&fatal);
        let stop: FatalHandler = Arc::new(move |what: &str, e: &ProtocolError| {
            *stopped.lock().unwrap() = Some(format!("{what}: {e}"));
        });
        let halted = Arc::clone(&stop);
        chain.on_halt(move |what, e| halted(what, &ProtocolError::from(e)));
        let bridge = Box::new(new_chain_bridge_with_clock(
            Arc::clone(&chain),
            Arc::clone(&consensus) as Arc<dyn ConsensusVerifier>,
            verifier,
            Arc::clone(&supervisor),
            stop,
            tokio_now(),
        ));
        let node = Self {
            params,
            clock,
            chain,
            consensus,
            supervisor,
            bridge,
            fatal,
            dir,
        };
        node.chain.init().map_err(broken)?;
        node.consensus.init().map_err(broken)?;
        node.chain.start().map_err(broken)?;
        node.consensus.start().map_err(broken)?;
        Ok(node)
    }

    /// The refusal for `reason`, if the node works. A failed read is in the reason. After a failed
    /// write or the end of the store, or once its chain has halted, the node takes nothing any more,
    /// whatever it is given; writing nothing reports the state of the store.
    pub fn refusal(&self, reason: impl Display) -> Failure {
        let reason = reason.to_string();
        if names_local_failure(&reason) {
            return Failure::Broken(reason);
        }
        let store = self.chain.momentum_pool().put_consensus_batch(&[]);
        match store.and_then(|()| self.chain.check_not_halted()) {
            Ok(()) => Failure::Refused(reason),
            Err(e) => broken(format!("{reason} ({e})")),
        }
    }

    /// Imports one momentum from its wire bytes at the Unix time `now`, as the sync path does: every
    /// signature, plasma amount, contract receive and `ChangesHash` in it is recomputed and
    /// compared.
    pub fn import(&self, wire: &[u8], now: i64) -> Result<(), Failure> {
        let detailed =
            decode_detailed_momentum(wire).map_err(|e| refused(format!("decode: {e}")))?;
        if encode_detailed_momentum(&detailed).map_err(refused)? != wire {
            return Err(refused("encoding the decoded momentum gives other bytes"));
        }
        let expected = detailed.momentum.identifier();
        self.clock.set_unix(now);
        let (_, error) = self.bridge.insert_chain(&[Arc::new(detailed)]);
        if let Some(reason) = self.fatal.lock().unwrap().take() {
            return Err(broken(reason));
        }
        if let Some(e) = error {
            return Err(self.refusal(e));
        }
        let store = self
            .chain
            .get_frontier_momentum_store()
            .ok_or_else(|| broken("no frontier store"))?;
        let frontier = store.identifier().map_err(broken)?;
        if frontier != expected {
            return Err(refused(format!(
                "imported {expected:?}, but the frontier is {frontier:?}"
            )));
        }
        Ok(())
    }

    /// Validates a user block and adds it to the account pool. `grace` is `Strict` for a block from
    /// RPC and `ParentMomentum` for one from a peer, which has to get past the pool's screen first.
    pub fn submit(&self, wire: &[u8], grace: PriceGrace) -> Result<(), Failure> {
        let mut block = decode_account_block(wire).map_err(|e| refused(format!("decode: {e}")))?;
        if grace == PriceGrace::ParentMomentum {
            let store = self
                .chain
                .get_frontier_momentum_store()
                .ok_or_else(|| broken("no frontier store"))?;
            let screened = self.chain.account_pool().screen_gossiped(&store, &block);
            screened.map_err(|e| self.refusal(format!("screen: {e}")))?;
        }
        let applied = self.supervisor.apply_block(&mut block);
        let transaction = applied.map_err(|e| self.refusal(e))?;
        let insert = self.chain.acquire_insert("v1-execution submit");
        let added =
            self.chain
                .add_account_block_transaction_with_grace(&insert, transaction, grace);
        insert.unlock();
        added.map_err(|e| self.refusal(format!("pool: {e}")))
    }

    /// Passes every entry of the frontier state to `line` as "hexkey hexvalue\n", in key order,
    /// and returns their number.
    pub fn dump(&self, mut line: impl FnMut(&str)) -> Result<u64, Failure> {
        let store = self
            .chain
            .get_frontier_momentum_store()
            .ok_or_else(|| broken("no frontier store"))?;
        let mut entries = 0;
        for entry in store.kv().iter_prefix(&[]).map_err(broken)? {
            let (key, value) = entry.map_err(broken)?;
            line(&format!(
                "{} {}\n",
                encode_hex(key.as_ref()),
                encode_hex(value.as_ref())
            ));
            entries += 1;
        }
        Ok(entries)
    }
}
