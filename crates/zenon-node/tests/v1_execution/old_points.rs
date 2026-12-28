//! A rollback that is killed after the chain went back and before the consensus points are deleted
//! leaves points of periods that are no longer over. A node that is started then deletes them, and
//! answers as one that never had them, on whatever branch its chain grows.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, to_value, Value};
use tokio::runtime::Runtime;
use zenon_abi::abi::AbiValue;
use zenon_abi::definition::{ABI_PILLARS, DELEGATE_METHOD_NAME};
use zenon_common::cancel::CancellationToken;
use zenon_common::params::ProtocolParams;
use zenon_common::time::{unix_secs_to_system_time, MockClock};
use zenon_common::types::{HashHeight, PILLAR_CONTRACT, ZNN_TOKEN_STANDARD};
use zenon_consensus::{Consensus, ConsensusError, ConsensusVerifier};
use zenon_genesis::mock as g;
use zenon_node::mock::{new_mock_zenon_with_params, MockZenon, SKIP_VM_CHANGES};
use zenon_node::node::config::Config;
use zenon_node::node::rollback::{rollback, RollbackOptions, RollbackTarget};
use zenon_node::rpc::api::embedded::PillarApi;
use zenon_node::zenon::{Zenon, ZenonConfig, ZenonImpl};
use zenon_nom::{AccountBlock, DetailedMomentum, Momentum};
use zenon_protocol::{
    new_chain_bridge_with_clock, tokio_now, ChainBridgeImpl, ChainManager, ProtocolError,
};
use zenon_vm::verifier::{new_verifier_with_params, CanonicalBasePlasmaFunc};
use zenon_vm::{canonical_base_plasma_with_params, VmExecError};

use super::rollback::{data_dir, files, Files, State};

/// Slots of 10 s in a period.
const PERIOD: u64 = 30;
/// Periods in an epoch.
const EPOCH: u64 = 3;

fn params() -> ProtocolParams {
    let slots = PERIOD * EPOCH;
    ProtocolParams::alphanet()
        .with_spork_address(g::EMBEDDED_GENESIS.spork_address)
        .with_epoch_duration(Duration::from_secs(10 * slots))
        .with_reward_time_limit(0)
        .with_update_min_num_momentums(slots)
}

/// How a chain goes on after the momentum that the rollback goes back to.
struct Plan {
    missed_slots: u32,
    delegate_to: &'static str,
    momentums: u64,
}

struct Branch {
    momentums: Vec<Arc<DetailedMomentum>>,
    /// What the node that made the branch has said at some heights.
    answers: BTreeMap<u64, Value>,
}

/// A chain that goes on after height `base` as in `plan`.
fn branch(base: u64, plan: &Plan, asked_at: &[u64]) -> Branch {
    let mock = new_mock_zenon_with_params(params());
    let node = Arc::clone(&mock) as Arc<dyn Zenon>;
    mock.insert_momentums_to(base);
    let delegate = ABI_PILLARS.pack_method(
        DELEGATE_METHOD_NAME,
        &[AbiValue::String(plan.delegate_to.into())],
    );
    let block = AccountBlock {
        address: g::USER1.address,
        to_address: PILLAR_CONTRACT,
        token_standard: ZNN_TOKEN_STANDARD,
        data: delegate.expect("a call"),
        ..AccountBlock::default()
    };
    mock.insert_send_block(block, None, SKIP_VM_CHANGES);
    mock.insert_momentum_after(plan.missed_slots);
    let mut answers = BTreeMap::new();
    for height in base + 1..=base + plan.momentums {
        mock.insert_momentums_to(height);
        if height == base + 1 || asked_at.contains(&height) {
            answers.insert(height, ask(&node));
        }
    }
    let store = mock.chain().get_frontier_momentum_store().expect("a store");
    let momentums = (2..=base + plan.momentums).map(|height| {
        let momentum = store.get_momentum_by_height(height).expect("a read");
        let detailed = store.prefetch_momentum(&momentum.expect("a momentum"));
        Arc::new(detailed.expect("a momentum with its blocks"))
    });
    let momentums = momentums.collect();
    mock.stop_panic();
    Branch { momentums, answers }
}

fn frontier(node: &Arc<dyn Zenon>) -> Momentum {
    let store = node.chain().get_frontier_momentum_store().expect("a store");
    store.get_frontier_momentum().expect("a read").expect("one")
}

/// All that a node says because of the consensus: who may make the momentums, the weights, the
/// statistics and delegations of every epoch, the rewards, and what the RPC of the pillars shows.
fn ask(node: &Arc<dyn Zenon>) -> Value {
    let frontier = frontier(node);
    let consensus = node.consensus();
    let reader = consensus.frontier_pillar_reader();
    let api = PillarApi::new(node);
    let weights: BTreeMap<_, _> = reader
        .get_pillar_weights()
        .expect("weights")
        .into_iter()
        .collect();
    let epochs = 0..=reader.epoch_ticker().to_tick(frontier.timestamp_time());
    let epochs = epochs.map(|epoch| {
        let delegations = reader.get_pillar_delegations_by_epoch(epoch);
        let delegations: BTreeMap<_, _> = delegations
            .expect("delegations")
            .into_iter()
            .map(|(name, detail)| {
                let backers: BTreeMap<_, _> = detail.backers.into_iter().collect();
                (name, format!("{:?} {backers:?}", detail.delegation))
            })
            .collect();
        json!({
            "stats": to_value(reader.epoch_stats(epoch).expect("statistics")).expect("JSON"),
            "delegations": delegations,
            "history": to_value(api.get_pillars_history_by_epoch(epoch, 0, 50).expect("a page")).expect("JSON"),
        })
    });
    let epochs: Vec<_> = epochs.collect();
    let slots = (frontier.timestamp_unix as i64 - g::GENESIS_TIMESTAMP) / 10 + 2 * PERIOD as i64;
    let producers = (0..slots).map(|slot| {
        let time = unix_secs_to_system_time(g::GENESIS_TIMESTAMP + 10 * slot);
        consensus
            .get_momentum_producer(time)
            .expect("a producer")
            .to_string()
    });
    let rewards = g::ALL_KEY_PAIRS.iter().map(|key| {
        to_value(api.get_uncollected_reward(key.address).expect("a reward")).expect("JSON")
    });
    json!({
        "frontier": format!("{:?}", frontier.identifier()),
        "weights": format!("{weights:?}"),
        "epochs": epochs,
        "producers": producers.collect::<Vec<_>>(),
        "rewards": rewards.collect::<Vec<_>>(),
        "pillars": to_value(api.get_all(0, 50).expect("a page")).expect("JSON"),
    })
}

/// Runs the node of `znnd`, without its producer and P2P, on the data in `dir`.
fn run(dir: &Path, with: impl FnOnce(&Arc<dyn Zenon>, &dyn Fn(&[Arc<DetailedMomentum>]))) {
    let runtime = Runtime::new().expect("a runtime");
    let _entered = runtime.enter();
    let clock = Arc::new(MockClock::from_unix(g::GENESIS_TIMESTAMP));
    let params = Arc::new(params().with_clock(Arc::clone(&clock) as _));
    let node = ZenonImpl::new(ZenonConfig {
        data_dir: dir.into(),
        genesis_config: Some(Arc::new(g::EMBEDDED_GENESIS.clone())),
        params: Some(Arc::clone(&params)),
        ..ZenonConfig::default()
    });
    let node = node.expect("a node") as Arc<dyn Zenon>;
    clock.set_unix(frontier(&node).timestamp_unix as i64);
    node.init().expect("the node starts");
    node.start().expect("the node starts");
    let bridge = bridge(&node, params);
    let import = |momentums: &[Arc<DetailedMomentum>]| {
        for momentum in momentums {
            clock.set_unix(momentum.momentum.timestamp_unix as i64);
            let (_, refused) = bridge.insert_chain(&[Arc::clone(momentum)]);
            assert!(refused.is_none(), "{refused:?}");
        }
    };
    with(&node, &import);
    assert_eq!(node.fatal_error(), None);
    runtime.block_on(node.stop()).expect("the node stops");
}

fn bridge(node: &Arc<dyn Zenon>, params: Arc<ProtocolParams>) -> ChainBridgeImpl {
    let base_plasma_params = Arc::clone(&params);
    let base_plasma: CanonicalBasePlasmaFunc = Arc::new(move |context, block| {
        let context = context.expect("the chain");
        canonical_base_plasma_with_params(context, block, Arc::clone(&base_plasma_params))
            .map_err(VmExecError::into_verifier_error)
    });
    new_chain_bridge_with_clock(
        node.chain(),
        Arc::new(Producers(node.consensus())),
        Arc::new(new_verifier_with_params(
            node.chain(),
            Some(node.consensus()),
            base_plasma,
            params,
        )),
        node.supervisor(),
        Arc::new(|what: &str, err: &ProtocolError| panic!("{what}: {err}")),
        tokio_now(),
    )
}

struct Producers(Arc<dyn Consensus>);

impl ConsensusVerifier for Producers {
    fn verify_momentum_producer(&self, momentum: &Momentum) -> Result<bool, ConsensusError> {
        self.0.verify_momentum_producer(momentum)
    }

    fn verify_momentum_producer_at(
        &self,
        frontier: HashHeight,
        momentum: &Momentum,
    ) -> Result<bool, ConsensusError> {
        self.0.verify_momentum_producer_at(frontier, momentum)
    }
}

/// The files that a rollback to `target` leaves if it is killed before it deletes the points, and
/// those that it leaves in the end.
fn roll_back(dir: &Path, target: u64) -> [Files; 2] {
    let killed = Arc::new(Mutex::new(None));
    let options = RollbackOptions {
        params: Arc::new(params()),
        on_progress: Some(Box::new({
            let (killed, dir) = (Arc::clone(&killed), dir.to_path_buf());
            move |_| *killed.lock().unwrap() = Some(files(&dir))
        })),
        ..RollbackOptions::new(RollbackTarget::Height(target))
    };
    let config = Config {
        data_path: dir.to_str().expect("a path").into(),
        ..Config::default()
    };
    let done = rollback(&CancellationToken::new(), &config, options).expect("a rollback");
    assert!(done.consensus_pruned);
    let killed = killed.lock().unwrap().take();
    [killed.expect("the files"), files(dir)]
}

/// The chain goes back to `base`, and `new` replaces `old`.
fn check(base: u64, old: &Plan, new: &Plan) {
    let end = base + new.momentums;
    // The second branch is asked when it starts, before and after the node starts again in the
    // middle of a later epoch, and in the end.
    let restart = base + 2 * PERIOD * EPOCH + 7;
    let old = branch(base, old, &[]);
    let new = branch(base, new, &[restart, end]);
    let common = usize::try_from(base - 1).expect("a height");
    assert_eq!(old.momentums[..common], new.momentums[..common]);
    assert_ne!(old.momentums[common], new.momentums[common]);

    let dir = data_dir(&Files::new());
    run(dir.path(), |_, import| import(&old.momentums));
    let points = |files: &Files| State::read(data_dir(files).path()).points;
    let [killed, done] = roll_back(dir.path(), base);
    let (left, rest) = (points(&killed), points(&done));
    assert!(left.len() > rest.len() && rest.iter().all(|point| left.contains(point)));

    let [done, killed] = [("done", done), ("killed", killed)].map(|(how, files)| {
        let started = data_dir(&files);
        run(started.path(), |_, _| ());
        assert!(State::read(started.path()).points == rest, "{how}, started");

        // With and without somebody who asks on the way. The branch grows in the node that has
        // deleted the points itself.
        [true, false].map(|asks| {
            let what = format!("{how}, asks: {asks}");
            let check = |node: &Arc<dyn Zenon>, height| {
                if asks || height == end {
                    assert_eq!(ask(node), new.answers[&height], "{what}, at {height}");
                }
            };
            let dir = data_dir(&files);
            let dir = dir.path();
            let next = usize::try_from(restart - 1).expect("a height");
            run(dir, |node, import| {
                if asks {
                    ask(node);
                }
                import(&new.momentums[common..=common]);
                check(node, base + 1);
                import(&new.momentums[common + 1..next]);
                check(node, restart);
            });
            run(dir, |node, import| {
                check(node, restart);
                import(&new.momentums[next..]);
                check(node, end);
            });
            State::read(dir)
        })
    });
    assert!(done == killed);
}

#[test]
fn a_node_that_starts_after_half_a_rollback_goes_on_like_after_a_whole_one() {
    // In the middle of a period, with other weights on the new branch.
    let old = Plan {
        missed_slots: 0,
        delegate_to: g::PILLAR2_NAME,
        momentums: 290,
    };
    let new = Plan {
        missed_slots: 0,
        delegate_to: g::PILLAR3_NAME,
        momentums: 380,
    };
    check(4 * PERIOD + 11, &old, &new);
}

/// The points of a period without a momentum end with the last momentum before it. So one of the
/// old branch can be right for the new one too.
#[test]
fn the_points_of_missed_periods_are_those_of_the_new_branch() {
    let old = Plan {
        missed_slots: 3 * PERIOD as u32,
        delegate_to: g::PILLAR2_NAME,
        momentums: 200,
    };
    let new = Plan {
        missed_slots: 2 * PERIOD as u32,
        delegate_to: g::PILLAR3_NAME,
        momentums: 380,
    };
    check(4 * PERIOD, &old, &new);
}
