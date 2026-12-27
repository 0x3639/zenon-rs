//! What the methods that look at their context answer to a call that has ended
//! (`rpc_v1_ended.json`).
//!
//! A server does not start such a call, so here they are registered once more, with the end of the
//! call already known to them.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use tokio::time::Instant;
use zenon_common::cancel::CancellationToken;
use zenon_common::types::Address;
use zenon_node::rpc::api::LedgerApi;
use zenon_node::rpc::embedded::{
    BridgeApi, LiquidityApi, PillarApi, PlasmaApi, SentinelApi, StakeApi, SwapApi,
};
use zenon_node::rpc::server::{
    decode_arg, decode_params, RpcContext, RpcService, Server, ServiceBuilder,
};
use zenon_node::zenon::Zenon;

use super::{ask, clip_bytes, load, Case, VectorFile, VectorNode};

#[derive(Deserialize)]
struct EndedVectors {
    scenarios: BTreeMap<String, Vec<Case>>,
    expired: Vec<Case>,
    reorg: BTreeMap<String, Case>,
}

struct Methods<F>(F);

impl<F: Fn(&mut ServiceBuilder) + Send + Sync + 'static> RpcService for Methods<F> {
    fn register(&self, builder: &mut ServiceBuilder) {
        self.0(builder);
    }
}

/// Registers `$method` of `$namespace` with `$call` on the API that `$new` makes.
macro_rules! register_ended {
    ($server:ident: $($namespace:literal, $api:ident = $new:expr => {
        $($method:literal($($arg:ident: $ty:ty),*) => $call:expr;)+
    })+) => {$(
        // Its client has only closed its own side of the connection and reads the answer.
        let ended = RpcContext::default().with_reader(CancellationToken::new());
        ended.cancel.cancel();
        let api = Arc::new($new.with_context(ended));
        let service = Methods(move |builder: &mut ServiceBuilder| {$(
            let $api = Arc::clone(&api);
            builder.method($method, move |_ctx, params| {
                let names: &[&str] = &[$(stringify!($arg)),*];
                let _args = decode_params(&params, names.len(), names.len())?;
                let mut _at = 0..names.len();
                $(let $arg: $ty = decode_arg(&_args, _at.next().expect("counted"))?;)*
                $call
            });
        )+});
        $server.register_name($namespace, &service).expect($namespace);
    )+};
}

fn serve_ended(node: &Arc<VectorNode>) -> Arc<Server> {
    let z: Arc<dyn Zenon> = Arc::clone(node) as Arc<dyn Zenon>;
    let server = Server::new();
    register_ended! { server:
        "ledger", api = LedgerApi::new(Arc::clone(&z)) => {
            "getUnconfirmedBlocksByAddress"(address: Address, index: u32, size: u32) =>
                api.get_unconfirmed_blocks_by_address(address, index, size);
            "getUnreceivedBlocksByAddress"(address: Address, index: u32, size: u32) =>
                api.get_unreceived_blocks_by_address(address, index, size);
            "getAccountBlocksByPage"(address: Address, index: u32, size: u32) =>
                api.get_account_blocks_by_page(address, index, size);
            "getAccountBlocksByHeight"(address: Address, height: u64, count: u64) =>
                api.get_account_blocks_by_height(address, height, count);
            "getMomentumsByPage"(index: u32, size: u32) => api.get_momentums_by_page(index, size);
            "getMomentumsByHeight"(height: u64, count: u64) =>
                api.get_momentums_by_height(height, count);
            "getDetailedMomentumsByHeight"(height: u64, count: u64) =>
                api.get_detailed_momentums_by_height(height, count);
        }
        "embedded.pillar", api = PillarApi::new(&z) => {
            "getFrontierRewardByPage"(address: Address, index: u32, size: u32) =>
                api.get_frontier_reward_by_page(address, index, size);
            "getPillarEpochHistory"(name: String, index: u32, size: u32) =>
                api.get_pillar_epoch_history(&name, index, size);
            "getPillarsHistoryByEpoch"(epoch: u64, index: u32, size: u32) =>
                api.get_pillars_history_by_epoch(epoch, index, size);
        }
        "embedded.sentinel", api = SentinelApi::new(&z) => {
            "getFrontierRewardByPage"(address: Address, index: u32, size: u32) =>
                api.get_frontier_reward_by_page(address, index, size);
        }
        "embedded.stake", api = StakeApi::new(&z) => {
            "getFrontierRewardByPage"(address: Address, index: u32, size: u32) =>
                api.get_frontier_reward_by_page(address, index, size);
        }
        "embedded.liquidity", api = LiquidityApi::new(&z) => {
            "getFrontierRewardByPage"(address: Address, index: u32, size: u32) =>
                api.get_frontier_reward_by_page(address, index, size);
        }
        "embedded.plasma", api = PlasmaApi::new(&z) => {
            "getEntriesByAddress"(address: Address, index: u32, size: u32) =>
                api.get_entries_by_address(address, index, size);
        }
        "embedded.swap", api = SwapApi::new(&z) => {
            "getAssets"() => api.get_assets();
        }
        "embedded.bridge", api = BridgeApi::new(&z) => {
            "getAllNetworks"(index: u32, size: u32) => api.get_all_networks(index, size);
            "getAllWrapTokenRequests"(index: u32, size: u32) =>
                api.get_all_wrap_token_requests(index, size);
            "getAllWrapTokenRequestsByToAddress"(to: String, index: u32, size: u32) =>
                api.get_all_wrap_token_requests_by_to_address(&to, index, size);
            "getAllWrapTokenRequestsByToAddressNetworkClassAndChainId"(
                to: String, class: u32, chain: u32, index: u32, size: u32
            ) => api.get_all_wrap_token_requests_by_to_address_network_class_and_chain_id(
                &to, class, chain, index, size
            );
            "getAllUnsignedWrapTokenRequests"(index: u32, size: u32) =>
                api.get_all_unsigned_wrap_token_requests(index, size);
            "getAllUnwrapTokenRequests"(index: u32, size: u32) =>
                api.get_all_unwrap_token_requests(index, size);
            "getAllUnwrapTokenRequestsByToAddress"(to: String, index: u32, size: u32) =>
                api.get_all_unwrap_token_requests_by_to_address(&to, index, size);
        }
    }
    server
}

#[tokio::test]
async fn calls_that_have_ended() {
    let vectors: EndedVectors = load("rpc_v1_ended.json");
    let chains: VectorFile = load("rpc_v1_results.json");
    let mut failures = Vec::new();
    for (name, cases) in &vectors.scenarios {
        let server = serve_ended(&VectorNode::replay(&chains.scenarios[name]));
        for case in cases {
            let request = case.request_bytes();
            if let Some(diff) = case.mismatch(ask(&server, &request).await.as_deref()) {
                failures.push(format!("{}\n  {diff}", clip_bytes(&request)));
            }
        }
    }
    let differing = failures.len();
    assert!(
        failures.is_empty(),
        "{differing} answers differ from go-zenon-v1:\n{}",
        failures.join("\n")
    );
}

/// Nothing is run for a call whose time is up. What is refused without running it still is, for the
/// same reason.
#[tokio::test]
async fn calls_whose_time_is_up_before_they_start() {
    let vectors: EndedVectors = load("rpc_v1_ended.json");
    let chains: VectorFile = load("rpc_v1_results.json");
    let server = VectorNode::replay(&chains.scenarios["ledger"]).serve();
    let mut failures = Vec::new();
    for case in &vectors.expired {
        let mut ctx = RpcContext::default();
        ctx.deadline = Some(Instant::now());
        let request = case.request_bytes();
        let reply = server.serve_single_request_bytes(ctx, &request).await;
        let reply = reply.as_deref().map(|reply| reply.trim_ascii_end());
        if let Some(diff) = case.mismatch(reply) {
            failures.push(format!("{}\n  {diff}", clip_bytes(&request)));
        }
    }
    assert!(
        vectors.expired.len() >= 20 && failures.is_empty(),
        "{failures:#?}"
    );
}

/// A publish that was waiting for a reorg to end says so, next to why it stopped.
#[tokio::test]
async fn publishes_that_end_during_a_reorg() {
    let vectors: EndedVectors = load("rpc_v1_ended.json");
    let chains: VectorFile = load("rpc_v1_results.json");
    let node = VectorNode::replay(&chains.scenarios["ledger"]);
    let server = node.serve();
    let store = node.chain.get_frontier_momentum_store().expect("store");
    let insert = node.chain.acquire_insert("reorg");
    node.chain
        .rollback_to(&insert, store.identifier().expect("frontier"))
        .expect("open a reorg");

    let mut failures = Vec::new();
    for (end, case) in &vectors.reorg {
        let (time, waits) = match end.as_str() {
            "time up before" => (Duration::ZERO, false),
            "time up during" => (Duration::from_secs(1), true),
            "client gone during" => (Duration::from_secs(3600), true),
            _ => panic!("unknown end {end:?}"),
        };
        let cancel = CancellationToken::new();
        // The client has only closed its own side of the connection and reads the answer.
        let mut ctx = RpcContext::new(cancel.clone()).with_reader(CancellationToken::new());
        ctx.deadline = Some(Instant::now() + time);
        let request = case.request_bytes();
        let mut reply = std::pin::pin!(server.serve_single_request_bytes(ctx, &request));
        let waiting = async {
            while node.chain.account_pool().admissions_waiting_on_reorg() == 0 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        };
        let early = tokio::select! {
            biased;
            reply = &mut reply => Some(reply),
            () = waiting => None,
        };
        assert_eq!(early.is_none(), waits, "{end}: waits for the reorg");
        if end == "client gone during" {
            cancel.cancel();
        }
        let reply = match early {
            Some(reply) => reply,
            None => reply.await,
        };
        let reply = reply.as_deref().map(|reply| reply.trim_ascii_end());
        if let Some(diff) = case.mismatch(reply) {
            failures.push(format!("{end}\n  {diff}"));
        }
    }
    assert!(
        vectors.reorg.len() == 3 && failures.is_empty(),
        "{failures:#?}"
    );
}
