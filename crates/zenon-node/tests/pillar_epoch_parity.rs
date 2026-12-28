//! What the pillar contract records of an epoch and owes for it when a delegation moves:
//! `pillar_epochs` in `testdata/vectors/vm_scenarios.json`, made by running go-zenon-v1.
//!
//! The scenarios are `TestConsensus_1` and `TestConsensus_2` of go-zenon. The consensus samples the
//! delegations at every election tick of the epoch (12 ticks of 300 s in a 1-hour epoch), merges
//! them and divides by the tick count. A delegation made in the middle of an epoch is therefore
//! counted for only the ticks whose proof momentum (the last momentum before the end of tick
//! `t - 2`) follows it: the second scenario delegates User1 (1,200 ZNN of weight) to
//! `TEST-pillar-cool` at height 541 (tick 18), and epoch 1 has the weights
//! `1.7e12 / 0.6e12 / 0.2e12`, i.e. 4 of 12 ticks.
//!
//! The epoch weight recorded in `PillarEpochHistory` comes from the consensus epoch points, while
//! the split of each pillar's delegation reward among its backers comes from
//! `GetPillarDelegationsByEpoch`; the uncollected pillar rewards of every genesis account bind the
//! latter.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use zenon_abi::abi::AbiValue;
use zenon_abi::definition::{ABI_PILLARS, DELEGATE_METHOD_NAME};
use zenon_common::errors::Expecter;
use zenon_common::math::WireInt;
use zenon_common::params::ProtocolParams;
use zenon_common::types::{PILLAR_CONTRACT, ZNN_TOKEN_STANDARD};
use zenon_genesis::mock as g;
use zenon_node::mock::{new_mock_zenon_with_params, MockZenon, MockZenonImpl};
use zenon_node::rpc::api::embedded::PillarApi;
use zenon_node::zenon::Zenon;
use zenon_nom::AccountBlock;

#[derive(Deserialize)]
struct Vectors {
    pillar_epochs: Vec<Scenario>,
}

#[derive(Deserialize)]
struct Scenario {
    name: String,
    delegate_at: u64,
    until: u64,
    history: Vec<EpochRecord>,
    uncollected: Vec<Uncollected>,
}

#[derive(Deserialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
struct EpochRecord {
    epoch: u64,
    name: String,
    produced_block_num: i32,
    expected_block_num: i32,
    weight: String,
}

#[derive(Deserialize, Debug, PartialEq)]
struct Uncollected {
    address: String,
    znn: String,
    qsr: String,
}

/// The parameters of the scenarios in go-zenon-v1, which derives the momentums of an epoch from its
/// length.
fn params() -> ProtocolParams {
    ProtocolParams::alphanet()
        .with_epoch_duration(Duration::from_secs(3600))
        .with_momentums_per_epoch(360)
        .with_reward_time_limit(1)
        .with_update_min_num_momentums(360)
}

/// Sends `Delegate(TEST-pillar-cool)` from User1; like Go's deferred `CallContract(..).Error(t, nil)`
/// the returned [`Expecter`] is checked after later momentums resolved the contract receive.
fn delegate_user1_to_pillar2(z: &Arc<MockZenonImpl>) -> Expecter {
    z.call_contract(AccountBlock {
        address: g::USER1.address,
        to_address: PILLAR_CONTRACT,
        token_standard: ZNN_TOKEN_STANDARD,
        amount: WireInt::zero(),
        data: ABI_PILLARS
            .pack_method(
                DELEGATE_METHOD_NAME,
                &[AbiValue::String(g::PILLAR2_NAME.to_string())],
            )
            .expect("pack Delegate"),
        ..AccountBlock::default()
    })
}

fn check(scenario: &str) {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/vectors/vm_scenarios.json");
    let vectors: Vectors = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(vectors.pillar_epochs.len(), 2);
    let mut scenarios = vectors.pillar_epochs.into_iter();
    let want = scenarios.find(|s| s.name == scenario).expect(scenario);

    let z = new_mock_zenon_with_params(params());
    z.insert_momentums_to(want.delegate_at);
    let delegated = delegate_user1_to_pillar2(&z);
    z.insert_momentums_to(want.until);
    delegated.expect_error(None);

    let api = PillarApi::new(&(Arc::clone(&z) as Arc<dyn Zenon>));
    let mut history = Vec::new();
    for name in [g::PILLAR1_NAME, g::PILLAR2_NAME, g::PILLAR3_NAME] {
        let list = api.get_pillar_epoch_history(name, 0, 10).unwrap().list;
        history.extend(list.into_iter().map(|h| EpochRecord {
            epoch: h.epoch,
            name: h.name.to_string(),
            produced_block_num: h.produced_block_num,
            expected_block_num: h.expected_block_num,
            weight: h.weight.to_string(),
        }));
    }
    assert_eq!(history, want.history);

    let accounts = [
        &g::PILLAR1,
        &g::PILLAR2,
        &g::PILLAR3,
        &g::USER1,
        &g::USER2,
        &g::USER3,
        &g::USER4,
        &g::USER5,
    ];
    let uncollected = accounts.map(|account| {
        let reward = api.get_uncollected_reward(account.address).unwrap();
        Uncollected {
            address: account.address.to_string(),
            znn: reward.znn.to_string(),
            qsr: reward.qsr.to_string(),
        }
    });
    assert_eq!(uncollected.as_slice(), want.uncollected);
    z.stop_panic();
}

/// User1 delegates at height 301 (tick 10, after the last proof momentum of epoch 0), so epoch 0
/// keeps the genesis weights and epoch 1 has moved the whole 1.2e12.
#[test]
fn consensus_1_delegation_before_the_epoch_moves_the_whole_weight() {
    check("delegation_before_the_epoch");
}

/// User1 delegates at height 541 (tick 18 of epoch 1), so only the 4 ticks whose proof momentum
/// follows the delegation (ticks 20..=23) count it: epoch 1 records the tick average
/// `1.7e12 / 0.6e12`, not the end-of-epoch state `0.9e12 / 1.4e12`.
#[test]
fn consensus_2_mid_epoch_delegation_is_averaged_over_election_ticks() {
    check("delegation_in_the_epoch");
}
