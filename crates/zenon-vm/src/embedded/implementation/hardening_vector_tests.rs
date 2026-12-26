//! Replays go-zenon-v1 contract executions around the DynamicPlasmaSpork consensus hardening.
//!
//! `tests/vectors/consensus_hardening.json` holds real go-zenon-v1 output (commit 5bc3368): each
//! case is one contract call over seeded storage, run with the spork off and on. The generator
//! sits next to the vectors. A replay must match the error class and text and, when the call
//! succeeds, every storage write (`Patch::dump` and its hash) and every descendant send.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};

use serde::Deserialize;
use zenon_abi::definition::{RewardDeposit, TimeChallengeInfo};
use zenon_abi::GoString;
use zenon_common::crypto::{bip340_verify_with_challenge, Bip340Challenge};
use zenon_common::encoding::hex::{decode_hex, encode_hex};
use zenon_common::math::{WireInt, I512};
use zenon_common::params::ProtocolParams;
use zenon_common::ticker::Ticker;
use zenon_common::types::{
    Address, Hash, PillarDelegationDetail, BRIDGE_CONTRACT, PILLAR_CONTRACT,
};
use zenon_consensus::{ConsensusError, EpochPillarStats, EpochStats, PillarReader};
use zenon_nom::{AccountBlock, BLOCK_TYPE_USER_SEND};
use zenon_store::{MemEngine, StateBackend, StateSnapshot, StateView, TableId, WriteBatch};

use crate::embedded::get_embedded_method;
use crate::embedded::implementation::common::{add_reward, time_challenge};
use crate::embedded::implementation::group_a::test_support::{
    make_test_env_over, TestPillarReader,
};
use crate::error::{ExecError, ExecResult};
use crate::vm_context::EmbeddedVmCtx;

#[derive(Deserialize)]
struct VecKv {
    key: String,
    value: String,
}

#[derive(Deserialize)]
struct VecSend {
    address: String,
    hash: String,
    zts: String,
    amount: String,
    data: String,
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
struct Descendant {
    to: String,
    zts: String,
    amount: String,
    data: String,
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
struct Outcome {
    class: String,
    #[serde(default)]
    error: String,
    changes: String,
    changes_hash: String,
    descendants: Vec<Descendant>,
}

#[derive(Deserialize)]
struct VecStat {
    name: String,
    produced: u64,
    expected: u64,
    weight: String,
}

#[derive(Deserialize)]
struct VecEpochStats {
    epoch: u64,
    total_weight: String,
    pillars: Option<Vec<VecStat>>,
}

#[derive(Deserialize)]
struct VecBacker {
    address: String,
    amount: String,
}

#[derive(Deserialize)]
struct VecDelegation {
    name: String,
    weight: String,
    backers: Vec<VecBacker>,
}

#[derive(Deserialize)]
struct VecCase {
    name: String,
    contract: String,
    height: u64,
    timestamp: i64,
    seed: Vec<VecKv>,
    send: VecSend,
    epoch_stats: Option<VecEpochStats>,
    delegations: Vec<VecDelegation>,
    provider_fault: String,
    spork_off: Outcome,
    spork_on: Outcome,
}

/// One `AddReward` call on the pillar contract at height 10.
#[derive(Deserialize)]
struct VecReward {
    name: String,
    seed: Vec<VecKv>,
    epoch: u64,
    address: String,
    znn: String,
    qsr: String,
    spork_off: Outcome,
    spork_on: Outcome,
}

/// `TimeChallenge("M", SHA3("tc"), delay)` at `height` with that challenge started at `start`.
#[derive(Deserialize)]
struct VecTimeChallenge {
    start: u64,
    delay: u64,
    height: u64,
    /// Error text, empty when the challenge is accepted.
    spork_off: String,
    spork_on: String,
}

#[derive(Deserialize)]
struct VecBip340 {
    name: String,
    pub_key: String,
    signature: String,
    challenge: String,
    spork_off: bool,
    spork_on: bool,
}

#[derive(Deserialize)]
struct VecFile {
    genesis_unix: i64,
    cases: Vec<VecCase>,
    add_reward: Vec<VecReward>,
    time_challenge: Vec<VecTimeChallenge>,
    bip340_challenge: Vec<VecBip340>,
}

fn vectors() -> &'static VecFile {
    static FILE: OnceLock<VecFile> = OnceLock::new();
    FILE.get_or_init(|| {
        serde_json::from_str(include_str!(
            "../../../tests/vectors/consensus_hardening.json"
        ))
        .expect("consensus_hardening.json parses")
    })
}

fn i512(s: &str) -> I512 {
    I512::from_dec_str(s).expect("decimal integer")
}

fn address(s: &str) -> Address {
    s.parse().expect("address")
}

/// Serves the consensus data recorded in one vector case.
struct VectorPillarReader {
    base: TestPillarReader,
    stats: Option<EpochStats>,
    delegations: HashMap<String, PillarDelegationDetail>,
    fault: String,
}

impl VectorPillarReader {
    fn new(case: &VecCase, base: TestPillarReader) -> Self {
        let stats = case.epoch_stats.as_ref().map(|es| {
            let pillars: HashMap<_, _> = es
                .pillars
                .iter()
                .flatten()
                .map(|p| {
                    let stats = EpochPillarStats {
                        epoch: es.epoch,
                        block_num: p.produced,
                        expected_block_num: p.expected,
                        weight: i512(&p.weight),
                        name: p.name.clone(),
                    };
                    (p.name.clone(), stats)
                })
                .collect();
            EpochStats {
                epoch: es.epoch,
                total_blocks: pillars.values().map(|p| p.block_num).sum(),
                pillars,
                total_weight: i512(&es.total_weight),
            }
        });
        let delegations = case
            .delegations
            .iter()
            .map(|d| {
                let backers = d
                    .backers
                    .iter()
                    .map(|b| (address(&b.address), i512(&b.amount)))
                    .collect();
                let detail = PillarDelegationDetail::new(
                    d.name.clone(),
                    Address::ZERO,
                    i512(&d.weight),
                    backers,
                );
                (d.name.clone(), detail)
            })
            .collect();
        Self {
            base,
            stats,
            delegations,
            fault: case.provider_fault.clone(),
        }
    }

    fn check_fault(&self, call: &str) -> Result<(), ConsensusError> {
        if self.fault == call {
            return Err(ConsensusError::Other("points database read failed".into()));
        }
        Ok(())
    }
}

impl PillarReader for VectorPillarReader {
    fn get_pillar_weights(&self) -> Result<HashMap<String, I512>, ConsensusError> {
        self.base.get_pillar_weights()
    }

    fn epoch_ticker(&self) -> Arc<dyn Ticker> {
        self.base.epoch_ticker()
    }

    fn epoch_stats(&self, epoch: u64) -> Result<Option<EpochStats>, ConsensusError> {
        self.check_fault("epoch_stats")?;
        Ok(self.stats.clone().filter(|_| epoch == 0))
    }

    fn get_pillar_delegations_by_epoch(
        &self,
        epoch: u64,
    ) -> Result<HashMap<String, PillarDelegationDetail>, ConsensusError> {
        self.check_fault("delegations")?;
        assert_eq!(epoch, 0, "vectors only cover epoch 0");
        Ok(self.delegations.clone())
    }
}

fn seeded_base(seed: &[VecKv]) -> Arc<dyn StateSnapshot> {
    let engine = MemEngine::new();
    let mut batch = WriteBatch::new();
    for kv in seed {
        batch.put(
            TableId::NomState,
            decode_hex(&kv.key).expect("seed key"),
            decode_hex(&kv.value).expect("seed value"),
        );
    }
    engine.commit_batch(batch).expect("seed commits");
    engine.snapshot().expect("seed snapshot")
}

fn outcome(ctx: &mut EmbeddedVmCtx<'_>, result: ExecResult<Vec<AccountBlock>>) -> Outcome {
    let (class, error, blocks) = match result {
        Ok(blocks) => ("ok", String::new(), blocks),
        Err(e @ (ExecError::Revert(_) | ExecError::RevertMsg(_))) => {
            ("revert", e.to_string(), Vec::new())
        }
        Err(e) => ("abort", e.to_string(), Vec::new()),
    };
    Outcome {
        class: class.into(),
        error,
        changes: encode_hex(&ctx.changes().dump()),
        changes_hash: ctx.changes_hash().to_string(),
        descendants: blocks
            .iter()
            .map(|b| Descendant {
                to: b.to_address.to_string(),
                zts: b.token_standard.to_string(),
                amount: b.amount.to_string(),
                data: encode_hex(&b.data),
            })
            .collect(),
    }
}

/// Compares `got` with Go. Writes made before an error are rolled back by the VM, and no block
/// carries the text of an abort, so neither has to match.
fn check(name: &str, spork: bool, got: &Outcome, want: &Outcome, failures: &mut Vec<String>) {
    let same = got.class == want.class
        && match want.class.as_str() {
            "ok" => got == want,
            "revert" => got.error == want.error,
            _ => true,
        };
    if !same {
        failures.push(format!(
            "{name} (spork {}):\n   got {got:?}\n  want {want:?}",
            if spork { "on" } else { "off" }
        ));
    }
}

fn replay(case: &VecCase, spork: bool) -> Outcome {
    let genesis_unix = vectors().genesis_unix;
    let params = Arc::new(ProtocolParams::alphanet());
    let base = seeded_base(&case.seed);
    let reader = VectorPillarReader::new(
        case,
        TestPillarReader::new(genesis_unix, params.epoch_duration),
    );
    let contract = address(&case.contract);
    let (mut ctx, _, _) = make_test_env_over(
        StateView::Snapshot(&*base),
        Arc::new(reader),
        contract,
        case.height,
        case.timestamp,
        genesis_unix,
        spork,
        params,
    );
    let send = AccountBlock {
        block_type: BLOCK_TYPE_USER_SEND,
        address: address(&case.send.address),
        to_address: contract,
        hash: Hash::from_hex(&case.send.hash).expect("send hash"),
        token_standard: case.send.zts.parse().expect("send zts"),
        amount: WireInt::from_dec_str(&case.send.amount).expect("send amount"),
        data: decode_hex(&case.send.data).expect("send data"),
        ..Default::default()
    };
    let method = get_embedded_method(&ctx, contract, &send.data).expect("method exists");
    let result = method.receive_block(&mut ctx, &send);
    outcome(&mut ctx, result)
}

fn assert_no_failures(failures: &[String]) {
    assert!(
        failures.is_empty(),
        "{} replays differ from go-zenon-v1:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// Replays every case whose name starts with one of `prefixes`, with the spork off and on.
fn replay_cases(prefixes: &[&str]) {
    let mut failures = Vec::new();
    let mut unused: HashSet<&str> = prefixes.iter().copied().collect();
    for case in &vectors().cases {
        let Some(prefix) = prefixes.iter().find(|p| case.name.starts_with(**p)) else {
            continue;
        };
        unused.remove(prefix);
        for (spork, want) in [(false, &case.spork_off), (true, &case.spork_on)] {
            check(&case.name, spork, &replay(case, spork), want, &mut failures);
        }
    }
    assert!(unused.is_empty(), "no vectors for {unused:?}");
    assert_no_failures(&failures);
}

#[test]
fn remove_token_pair_matches_go() {
    replay_cases(&["151_"]);
}

#[test]
fn redeem_matches_go() {
    replay_cases(&["154_", "155_"]);
}

#[test]
fn bridge_signature_length_matches_go() {
    replay_cases(&["156_"]);
}

#[test]
fn token_burn_matches_go() {
    replay_cases(&["160_burn_"]);
}

#[test]
fn cancel_fuse_matches_go() {
    replay_cases(&["160_cancel_fuse_"]);
}

#[test]
fn deposit_qsr_matches_go() {
    replay_cases(&["160_deposit_qsr_"]);
}

#[test]
fn add_reward_matches_go() {
    let genesis_unix = vectors().genesis_unix;
    let mut failures = Vec::new();
    for case in &vectors().add_reward {
        let reward = RewardDeposit {
            address: address(&case.address),
            znn: i512(&case.znn),
            qsr: i512(&case.qsr),
        };
        for (spork, want) in [(false, &case.spork_off), (true, &case.spork_on)] {
            let params = Arc::new(ProtocolParams::alphanet());
            let base = seeded_base(&case.seed);
            let reader = TestPillarReader::new(genesis_unix, params.epoch_duration);
            let (mut ctx, _, _) = make_test_env_over(
                StateView::Snapshot(&*base),
                Arc::new(reader),
                PILLAR_CONTRACT,
                10,
                genesis_unix + 100,
                genesis_unix,
                spork,
                params,
            );
            let result = add_reward(&mut ctx, case.epoch, &reward).map(|()| Vec::new());
            let got = outcome(&mut ctx, result);
            // Neither record may be written when any of the four sums is refused.
            if got.class == "revert" && got.changes != want.changes {
                failures.push(format!("{}: partial write {}", case.name, got.changes));
            }
            check(&case.name, spork, &got, want, &mut failures);
        }
    }
    assert_no_failures(&failures);
}

#[test]
fn reward_overflow_in_epoch_updates_matches_go() {
    replay_cases(&["160_liquidity_update_", "160_pillar_update_"]);
}

#[test]
fn legacy_register_matches_go() {
    replay_cases(&["161_"]);
}

#[test]
fn pillar_settlement_matches_go() {
    replay_cases(&[
        "165_",
        "v1_epoch_stats_",
        "v1_delegations_",
        "v1_pillar_",
        "v1_backer_",
    ]);
}

/// Sites go-zenon-v1 deliberately leaves wrapping modulo 2^256, spork on or off.
#[test]
fn unhardened_sites_still_wrap() {
    replay_cases(&["wraps_"]);
}

#[test]
fn token_balance_errors_match_go() {
    replay_cases(&["v1_mint_", "v1_issue_", "v1_burn_"]);
}

#[test]
fn time_challenge_matches_go() {
    let genesis_unix = vectors().genesis_unix;
    let params_hash = Hash::new(b"tc");
    let mut failures = Vec::new();
    for case in &vectors().time_challenge {
        for (spork, want) in [(false, &case.spork_off), (true, &case.spork_on)] {
            let params = Arc::new(ProtocolParams::alphanet());
            let base = seeded_base(&[]);
            let reader = TestPillarReader::new(genesis_unix, params.epoch_duration);
            let (mut ctx, _, _) = make_test_env_over(
                StateView::Snapshot(&*base),
                Arc::new(reader),
                BRIDGE_CONTRACT,
                case.height,
                genesis_unix + 100,
                genesis_unix,
                spork,
                params,
            );
            TimeChallengeInfo {
                method_name: GoString::from("M"),
                params_hash,
                challenge_start_height: case.start,
            }
            .save(&mut ctx.storage_mut())
            .expect("challenge seeds");
            let got = match time_challenge(&mut ctx, "M", params_hash.as_bytes(), case.delay) {
                Ok(info) => {
                    assert_eq!(
                        info.params_hash,
                        Hash::ZERO,
                        "accepted challenge is cleared"
                    );
                    String::new()
                }
                Err(e @ ExecError::Revert(_)) => e.to_string(),
                Err(e) => panic!("time challenge aborted: {e}"),
            };
            if got != *want {
                failures.push(format!(
                    "start {} delay {} height {} (spork {spork}): got {got:?}, want {want:?}",
                    case.start, case.delay, case.height
                ));
            }
        }
    }
    assert_no_failures(&failures);
}

#[test]
fn bip340_challenge_rule_matches_go() {
    let mut failures = Vec::new();
    for case in &vectors().bip340_challenge {
        let pub_key = decode_hex(&case.pub_key).expect("public key");
        let signature = decode_hex(&case.signature).expect("signature");
        let challenge = Hash::from_hex(&case.challenge).expect("challenge").0;
        for (mode, want) in [
            (Bip340Challenge::RejectOversized, case.spork_off),
            (Bip340Challenge::ReduceModN, case.spork_on),
        ] {
            let got = bip340_verify_with_challenge(&pub_key, &signature, &challenge, mode);
            if got.is_ok() != want {
                failures.push(format!(
                    "{} ({mode:?}): got {got:?}, want {want}",
                    case.name
                ));
            }
        }
    }
    assert_no_failures(&failures);
}
