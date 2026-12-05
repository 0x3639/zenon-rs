//! Golden parity with go-zenon `vm/embedded/tests/pillar_test.go` `TestConsensus_1` and
//! `TestConsensus_2`: the per-epoch pillar weights `Pillar.Update` records in
//! `PillarEpochHistory`.
//!
//! go-zenon (`consensus/api.go` `GetPillarDelegationsByEpoch`) samples the delegations at every
//! election tick of the epoch (12 ticks of 300 s in a 1-hour epoch), merges them and divides by
//! the tick count. A delegation made in the middle of an epoch is therefore counted for only the
//! ticks whose proof momentum (the last momentum before the end of tick `t - 2`) follows it:
//! `TestConsensus_2` delegates User1 (1,200 ZNN of weight) to `TEST-pillar-cool` at height 541
//! (tick 18) and go-zenon records epoch 1 as `1.7e12 / 0.6e12 / 0.2e12`, i.e. 4 of 12 ticks.
//! The expected tuples below are copied verbatim from the `computer pillar-reward` lines those
//! two Go tests assert.
//!
//! The epoch weight recorded in `PillarEpochHistory` comes from the consensus epoch points, while
//! the split of each pillar's delegation reward among its backers comes from
//! `GetPillarDelegationsByEpoch`; the uncollected pillar rewards of every genesis account bind the
//! latter. They were produced by running the same two scenarios on go-zenon `175f3056` (the
//! package `init()` constants included) and reading `embedded.pillar.getUncollectedReward`.

use std::sync::Arc;
use std::time::Duration;

use zenon_abi::abi::AbiValue;
use zenon_abi::definition::{ABI_PILLARS, DELEGATE_METHOD_NAME};
use zenon_common::errors::Expecter;
use zenon_common::math::{WireInt, I512};
use zenon_common::params::ProtocolParams;
use zenon_common::types::{PILLAR_CONTRACT, ZNN_TOKEN_STANDARD};
use zenon_genesis::mock as g;
use zenon_node::mock::{new_mock_zenon_with_params, MockZenon, MockZenonImpl};
use zenon_node::rpc::api::embedded::PillarApi;
use zenon_node::zenon::Zenon;
use zenon_nom::AccountBlock;

/// `momentumsInHour` in go-zenon `vm/embedded/tests/pillar_test.go`.
const MOMENTUMS_IN_HOUR: u64 = 360;

/// The go-zenon mock with a 1-hour epoch (`NewMockZenonWithCustomEpochDuration(t, time.Hour)`)
/// under the constants the `vm/embedded/tests` package `init()` sets: `RewardTimeLimit = 0`
/// and `UpdateMinNumMomentums = 360` (Go then settles epoch `n` at height `361 * (n + 1)`).
fn go_embedded_tests_mock() -> Arc<MockZenonImpl> {
    new_mock_zenon_with_params(
        ProtocolParams::alphanet()
            .with_epoch_duration(Duration::from_secs(3600))
            .with_reward_time_limit(0)
            .with_update_min_num_momentums(360),
    )
}

/// `(epoch, pillar name, produced, expected, weight)` as go-zenon logs them.
type EpochRow = (u64, &'static str, i32, i32, u64);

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

fn assert_epoch_history(z: &Arc<MockZenonImpl>, want: &[EpochRow]) {
    let z_dyn: Arc<dyn Zenon> = Arc::clone(z) as Arc<dyn Zenon>;
    let api = PillarApi::new(&z_dyn, true);
    for &(epoch, name, produced, expected, weight) in want {
        let list = api
            .get_pillar_epoch_history(name, 0, 10)
            .expect("getPillarEpochHistory")
            .list;
        let got = list.iter().find(|h| h.epoch == epoch).unwrap_or_else(|| {
            let have: Vec<u64> = list.iter().map(|h| h.epoch).collect();
            panic!("{name}: no PillarEpochHistory for epoch {epoch} (have {have:?})")
        });
        assert_eq!(
            (got.produced_block_num, got.expected_block_num, got.weight),
            (produced, expected, I512::from_u64(weight)),
            "{name} epoch {epoch}: (produced, expected, weight) differs from go-zenon"
        );
    }
}

/// Asserts go-zenon's `embedded.pillar.getUncollectedReward` ZNN amounts for the genesis
/// pillars and users (`(pillar1, pillar2, pillar3, user1, user2, user3, user4, user5)`).
fn assert_uncollected_pillar_rewards(z: &Arc<MockZenonImpl>, want: [u64; 8]) {
    let z_dyn: Arc<dyn Zenon> = Arc::clone(z) as Arc<dyn Zenon>;
    let api = PillarApi::new(&z_dyn, true);
    let accounts = [
        ("Pillar1", g::PILLAR1.address),
        ("Pillar2", g::PILLAR2.address),
        ("Pillar3", g::PILLAR3.address),
        ("User1", g::USER1.address),
        ("User2", g::USER2.address),
        ("User3", g::USER3.address),
        ("User4", g::USER4.address),
        ("User5", g::USER5.address),
    ];
    for ((label, address), znn) in accounts.into_iter().zip(want) {
        let got = api
            .get_uncollected_reward(address)
            .expect("getUncollectedReward");
        assert_eq!(
            (got.znn, got.qsr),
            (I512::from_u64(znn), I512::ZERO),
            "{label} {address}: uncollected pillar reward differs from go-zenon"
        );
    }
}

/// `TestConsensus_1`: User1 delegates at height 301 (tick 10, after the last proof momentum of
/// epoch 0), so epoch 0 keeps the genesis weights and epoch 1 has moved the whole 1.2e12.
#[test]
fn consensus_1_delegation_before_the_epoch_moves_the_whole_weight() {
    let z = go_embedded_tests_mock();
    z.insert_momentums_to(10 * 30);
    let delegated = delegate_user1_to_pillar2(&z);
    z.insert_momentums_to(MOMENTUMS_IN_HOUR * 4);
    z.insert_new_momentum();
    delegated.expect_error(None);
    assert_epoch_history(
        &z,
        &[
            (0, g::PILLAR1_NAME, 119, 120, 2_100_000_000_000),
            (0, g::PILLAR2_NAME, 120, 120, 200_000_000_000),
            (0, g::PILLAR3_NAME, 120, 120, 200_000_000_000),
            (1, g::PILLAR1_NAME, 120, 120, 900_000_000_000),
            (1, g::PILLAR2_NAME, 120, 120, 1_400_000_000_000),
            (1, g::PILLAR3_NAME, 120, 120, 200_000_000_000),
            (2, g::PILLAR1_NAME, 120, 120, 900_000_000_000),
            (2, g::PILLAR2_NAME, 120, 120, 1_400_000_000_000),
            (2, g::PILLAR3_NAME, 120, 120, 200_000_000_000),
        ],
    );
    assert_uncollected_pillar_rewards(
        &z,
        [
            31_639_866_547,
            31_727_999_880,
            31_727_999_880,
            20_678_400_000,
            13_785_600_000,
            1_728_000_000,
            864_000_000,
            864_000_000,
        ],
    );
    z.stop_panic();
}

/// `TestConsensus_2`: User1 delegates at height 541 (tick 18 of epoch 1), so only the 4 ticks
/// whose proof momentum follows the delegation (ticks 20..=23) count it: epoch 1 records the
/// tick average `1.7e12 / 0.6e12`, not the end-of-epoch state `0.9e12 / 1.4e12`.
#[test]
fn consensus_2_mid_epoch_delegation_is_averaged_over_election_ticks() {
    let z = go_embedded_tests_mock();
    z.insert_momentums_to(MOMENTUMS_IN_HOUR * 3 / 2);
    let delegated = delegate_user1_to_pillar2(&z);
    z.insert_momentums_to(MOMENTUMS_IN_HOUR * 5);
    delegated.expect_error(None);
    assert_epoch_history(
        &z,
        &[
            (0, g::PILLAR1_NAME, 119, 120, 2_100_000_000_000),
            (0, g::PILLAR2_NAME, 120, 120, 200_000_000_000),
            (0, g::PILLAR3_NAME, 120, 120, 200_000_000_000),
            (1, g::PILLAR1_NAME, 120, 120, 1_700_000_000_000),
            (1, g::PILLAR2_NAME, 120, 120, 600_000_000_000),
            (1, g::PILLAR3_NAME, 120, 120, 200_000_000_000),
            (2, g::PILLAR1_NAME, 120, 120, 900_000_000_000),
            (2, g::PILLAR2_NAME, 120, 120, 1_400_000_000_000),
            (2, g::PILLAR3_NAME, 120, 120, 200_000_000_000),
            (3, g::PILLAR1_NAME, 120, 120, 900_000_000_000),
            (3, g::PILLAR2_NAME, 120, 120, 1_400_000_000_000),
            (3, g::PILLAR3_NAME, 120, 120, 200_000_000_000),
        ],
    );
    assert_uncollected_pillar_rewards(
        &z,
        [
            42_215_866_507,
            42_303_999_840,
            42_303_999_840,
            27_590_400_000,
            18_393_600_000,
            2_304_000_000,
            1_152_000_000,
            1_152_000_000,
        ],
    );
    z.stop_panic();
}
