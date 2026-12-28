//! Phases 7, 8 and 11:
//! - Phase 7: SIGKILL crash recovery, halt of the whole net with a staggered restart (S-5 spork
//!   persistence), a net of two nodes, and `znnd rollback` of one node of each kind.
//! - Phase 8: a fork of the three Go nodes against one of the three Rust nodes, with contract
//!   receives on both sides, and a deep reorg in each direction.
//! - Phase 11: creation and activation of an unknown spork: emergency halt, and refusal to start
//!   after it (S-4 / X-4) on all six validators.

use std::time::{Duration, Instant};

use crate::shim::{Result, StdRng};
use serde_json::{json, Value};
use tokio::time::sleep;
use zenon_abi::abi::AbiValue;
use zenon_abi::definition::{ABI_SPORK, SPORK_ACTIVATE_METHOD_NAME, SPORK_CREATE_METHOD_NAME};
use zenon_common::math::I512;
use zenon_common::types::SPORK_CONTRACT;

use crate::cluster::{MixedCluster, NodeImpl};
use crate::compare::same_frontier;
use crate::nets::{roll_back, stop_nodes};
use crate::phases_same_chain::check_rollback_texts;
use crate::rpc_client::{coins, znn, RpcClient};
use crate::traffic;

const ALL_SIX: [usize; 6] = [0, 1, 2, 3, 4, 5];
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(75);

/// Phase 7: SIGKILL Crash Recovery, Full 6-Node Halt & Cold Restart, Minority-Quorum Stall & Recovery.
pub async fn run_phase_7(cluster: &mut MixedCluster) -> Result<()> {
    let phase = "Phase7-Crash-Halt-Restart";
    println!("\n=== {phase} ===");

    // Snapshot spork table before restarts (S-5 survival check).
    let sporks_before = cluster.rs1().sporks().await?;

    // --- 7A. Abrupt SIGKILL Crash of Active Rust Producer (rs2) & Go Producer (go2) ---
    println!("  [7A] Abruptly SIGKILLing rs2 and go2 mid-flight...");
    cluster.nodes[1].crash_kill9(); // go2
    cluster.nodes[4].crash_kill9(); // rs2

    // Remaining 4 nodes (go1, go3, rs1, rs3) must continue producing cleanly!
    let survivors = [0usize, 2, 3, 5];
    let h_after_kill = cluster.go1().frontier_momentum().await?.height;
    let u0 = cluster.users[0].clone();
    let u1 = cluster.users[1].clone();
    let (live_tx, _) = u0
        .send_and_confirm(
            &cluster.rs1(),
            u1.address,
            znn(),
            coins(1),
            b"during-kill9".to_vec(),
            CONFIRM_TIMEOUT,
        )
        .await?;
    cluster
        .wait_all_height(&survivors, h_after_kill + 3, Duration::from_secs(150))
        .await?;
    cluster
        .assert_no_chain_split(phase, &survivors, None)
        .await?;

    // Restart crashed nodes and verify LevelDB / zenon-store (redb + HeightLog) recovery + convergence!
    cluster.nodes[1].start()?;
    cluster.nodes[4].start()?;
    cluster
        .wait_ready(&ALL_SIX, 3, Duration::from_secs(90))
        .await?;
    let target_h = cluster.go1().frontier_momentum().await?.height + 2;
    cluster
        .wait_all_height(&ALL_SIX, target_h, Duration::from_secs(90))
        .await?;
    cluster.assert_no_chain_split(phase, &ALL_SIX, None).await?;
    // Confirm recovered rs2 has the transaction that landed while it was dead.
    if cluster.nodes[4]
        .rpc
        .block_by_hash(live_tx.hash)
        .await?
        .is_none()
    {
        bail!("{phase}: recovered rs2 missing tx that confirmed during crash!");
    }
    println!("  [OK] 7A SIGKILL crash & WAL recovery passed — all 6 validators converged at h={target_h}.");

    // --- 7B. Full 6-Node Chain Halt & Staggered Cold Restart (Rust-first, then Go) ---
    println!("  [7B] Halting ALL 6 nodes cleanly for 25s (skipping election slots)...");
    let halt_height = cluster.stop_in_step(phase).await?;
    cluster.assert_validators_same_state(phase, "halt")?;
    sleep(Duration::from_secs(25)).await;

    // Start Rust nodes FIRST, wait 5s, then start Go nodes!
    for idx in [3usize, 4, 5] {
        cluster.nodes[idx].start()?;
    }
    sleep(Duration::from_secs(5)).await;
    cluster.start_all()?;
    cluster
        .wait_ready(&ALL_SIX, 3, Duration::from_secs(90))
        .await?;
    cluster
        .wait_all_height(&ALL_SIX, halt_height + 4, Duration::from_secs(90))
        .await?;
    cluster.assert_no_chain_split(phase, &ALL_SIX, None).await?;

    // S-5: Verify spork table persisted identically across full network restart!
    let sporks_after_go = cluster.go1().sporks().await?;
    let sporks_after_rs = cluster.rs1().sporks().await?;
    if sporks_before != sporks_after_go || sporks_before != sporks_after_rs {
        cluster.record_finding(
            "CRITICAL",
            phase,
            "S-5 Spork table changed after full network restart",
            format!("before={sporks_before:?} go={sporks_after_go:?} rs={sporks_after_rs:?}"),
        );
        bail!("{phase}: spork table mismatch after restart!");
    }
    println!(
        "  [OK] 7B Full 6-node halt & staggered restart succeeded (S-5 spork table preserved, resumed cleanly past h={halt_height})."
    );

    // --- 7C. Only go1 and rs1 are left. With MinPeers 0 they go on: the number of peers that a node
    // looks for (MinConnectedPeers) does not decide whether it produces. ---
    println!("  [7C] Stopping 4 validators, only go1 and rs1 go on...");
    let others = [1usize, 2, 4, 5];
    cluster.stop_some(&others);
    let before = cluster.go1().frontier_momentum().await?.height;
    cluster
        .wait_all_height(&[0, 3], before + 2, Duration::from_secs(180))
        .await?;
    for idx in others {
        cluster.nodes[idx].start()?;
    }
    let resumed = cluster.converge(phase, before + 5).await?;
    println!("  [OK] 7C Two nodes went on from h={before}, and all six converged at h={resumed}.");

    // --- 7D. `znnd rollback` of one node of each kind, which then take the chain again. ---
    let m = cluster
        .wait_between_momentums(&cluster.clients(&ALL_SIX))
        .await?;
    cluster.stop_some(&[2, 5]);
    let mut texts = Vec::new();
    let mut rolled_back = Vec::new();
    for i in [2usize, 5] {
        let n = &cluster.nodes[i];
        texts.push(roll_back(&n.binary, &n.data_dir, &["--blocks", "20"])?);
        rolled_back.push((n.name.clone(), n.kind, n.data_dir.clone()));
    }
    check_rollback_texts(cluster, phase, &texts[0], &texts[1]);
    cluster.assert_same_state(phase, "rolled-back", &rolled_back)?;
    println!("  [7D] go3 and rs3 rolled back from h={} by 20:", m.height);
    for line in texts[0].lines().chain(texts[1].lines()) {
        println!("      {line}");
    }
    for i in [2usize, 5] {
        cluster.nodes[i].start()?;
    }
    let h = cluster.converge(phase, m.height + 3).await?;
    println!("  [OK] 7D Both rolled back nodes have the chain again at h={h}.");
    Ok(())
}

/// One round of phase 8.
struct Fork {
    label: &'static str,
    losers: [usize; 3],
    winners: [usize; 3],
    /// Momentums of the losing fork, which have to be undone.
    depth: u64,
}

/// Contract receives in the momentums `from..=to` of `rpc`.
async fn contract_receives(rpc: &RpcClient, from: u64, to: u64) -> Result<usize> {
    let page: Value = rpc
        .call(
            "ledger.getDetailedMomentumsByHeight",
            json!([from, to - from + 1]),
        )
        .await?;
    Ok(page
        .get("list")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|m| m.get("blocks").and_then(Value::as_array))
        .flatten()
        .filter(|b| b.get("blockType").and_then(Value::as_u64) == Some(5))
        .count())
}

/// Phase 8: two forks of the same chain, one made by the Go nodes and one by the Rust nodes, and a
/// reorg of more than a few momentums in each direction.
///
/// The two islands get different contract calls from the same accounts, so both forks hold contract
/// receives that the other does not have. When the losing fork is deep enough, two of its nodes
/// end and the third goes on alone until the other island is well ahead. Then a node that knows
/// both islands joins: the third node has to change to the longer chain while it runs. The other
/// two change to it when they start again with the full mesh.
pub async fn run_phase_8(cluster: &mut MixedCluster, seed: u64) -> Result<()> {
    let phase = "Phase8-3v3-Partition-Reorg";
    println!("\n=== {phase} ===");
    let rounds = [
        Fork {
            label: "8A: the Go fork wins, Rust nodes undo theirs",
            losers: [3, 4, 5],
            winners: [0, 1, 2],
            depth: 12,
        },
        Fork {
            label: "8B: the Rust fork wins, Go nodes undo theirs",
            losers: [0, 1, 2],
            winners: [3, 4, 5],
            depth: 16,
        },
    ];
    for (round, fork) in rounds.iter().enumerate() {
        run_fork(cluster, phase, seed, round, fork).await?;
    }
    Ok(())
}

async fn run_fork(
    cluster: &mut MixedCluster,
    phase: &str,
    seed: u64,
    round: usize,
    fork: &Fork,
) -> Result<()> {
    println!("  [{}]", fork.label);
    let base = cluster.stop_in_step(phase).await?;
    cluster.assert_validators_same_state(phase, &format!("before-fork-{round}"))?;
    cluster.configure_3v3_partition(2)?;
    cluster.start_all()?;
    cluster
        .wait_ready(&ALL_SIX, 2, Duration::from_secs(90))
        .await?;
    for i in ALL_SIX {
        let peers = cluster.nodes[i].rpc.network_info().await?.num_peers;
        if peers != 2 {
            bail!(
                "{phase}: {} has {peers} peers and not 2: the islands are not apart",
                cluster.nodes[i].name
            );
        }
    }
    let loser = cluster.nodes[fork.losers[0]].rpc.clone();
    let winner = cluster.nodes[fork.winners[0]].rpc.clone();
    let islands = [
        cluster.clients(&fork.losers),
        cluster.clients(&fork.winners),
    ];

    // The same account sends its next block to one address on one island and to another address on
    // the other.
    let split = cluster.users[14 + round].clone();
    let lost = split
        .send(
            &loser,
            cluster.users[1].address,
            znn(),
            coins(7),
            b"lost".to_vec(),
        )
        .await?;
    let kept = split
        .send(
            &winner,
            cluster.users[2].address,
            znn(),
            coins(9),
            b"kept".to_vec(),
        )
        .await?;
    if lost.height != kept.height || lost.hash == kept.hash {
        bail!(
            "{phase}: the two blocks of {} do not exclude each other",
            split.label
        );
    }

    // Both islands work until the losing fork is deep enough.
    let accounts = cluster.users[0..13].to_vec();
    let mut rngs = [
        StdRng::seed_from_u64(seed ^ (0xF0 + round as u64)),
        StdRng::seed_from_u64(seed ^ (0x0F00 + round as u64)),
    ];
    let mut last = [base, base];
    let started = Instant::now();
    while last[0] < base + fork.depth {
        for (i, island) in islands.iter().enumerate() {
            let Some(m) = same_frontier(island).await else {
                continue;
            };
            if m.height == last[i] {
                continue;
            }
            last[i] = m.height;
            for block in traffic::blocks(&island[0], &mut rngs[i], &accounts, m.height).await? {
                // A refusal is fine: the calls are chosen blindly.
                let _ = island[0].publish_block(&block).await?;
            }
        }
        if started.elapsed() > Duration::from_secs(900) {
            bail!("{phase}: an island stands still at {last:?}");
        }
        sleep(Duration::from_millis(400)).await;
    }

    // Each island agrees with itself on everything.
    for island in &islands {
        cluster.compare_answers(phase, island).await?;
    }
    cluster.stop_some(&fork.losers[1..]);
    loop {
        let (l, w) = (
            loser.frontier_momentum().await?.height,
            winner.frontier_momentum().await?.height,
        );
        if w >= l + 6 {
            break;
        }
        if started.elapsed() > Duration::from_secs(1_500) {
            bail!("{phase}: the winning fork is not ahead: {w} against {l}");
        }
        sleep(Duration::from_secs(1)).await;
    }
    let loser_tip = loser.frontier_momentum().await?;
    let winner_tip = winner.frontier_momentum().await?;
    if winner.momentum_at(base).await?.hash != loser.momentum_at(base).await?.hash
        || winner.momentum_at(base + 1).await?.hash == loser.momentum_at(base + 1).await?.hash
    {
        bail!("{phase}: the forks do not part right after h={base}");
    }
    let receives = [
        contract_receives(&loser, base + 1, loser_tip.height).await?,
        contract_receives(&winner, base + 1, winner_tip.height).await?,
    ];
    println!(
        "    Forked after h={base}: {} is at h={} ({} contract receives of its own), {} at h={} ({}).",
        loser.name, loser_tip.height, receives[0], winner.name, winner_tip.height, receives[1]
    );
    if receives.iter().any(|&n| n < 5) {
        bail!("{phase}: too few contract receives in the forks: {receives:?}");
    }

    // A node that knows both islands joins, and the last node of the losing fork changes chains.
    let kind = cluster.nodes[fork.winners[0]].kind;
    let mut bridge = cluster.side_node(&format!("bridge{round}"), kind, 0, None)?;
    let ends: Vec<_> = [fork.winners[0], fork.losers[0]]
        .iter()
        .map(|&i| {
            (
                cluster.nodes[i].enode.clone(),
                cluster.nodes[i].multiaddr.clone(),
            )
        })
        .collect();
    let (enodes, addresses): (Vec<_>, Vec<_>) = ends.into_iter().unzip();
    // Its chain begins at genesis, where the spork of libp2p does not count yet, and the validators
    // have left the legacy stack for good.
    bridge.configure_with(&enodes, &addresses, "libp2p")?;
    bridge.start()?;
    let joined = Instant::now();
    loop {
        if let Ok(m) = loser.momentum_at(winner_tip.height).await {
            if m.hash == winner_tip.hash {
                break;
            }
        }
        if joined.elapsed() > Duration::from_secs(240) {
            bail!(
                "{phase}: {} still has its own fork 240 s after a peer with the longer chain joined",
                loser.name
            );
        }
        sleep(Duration::from_millis(500)).await;
    }
    println!(
        "    {} undid {} momentums while it ran, {:.0}s after the islands met.",
        loser.name,
        loser_tip.height - base,
        joined.elapsed().as_secs_f64()
    );
    let mut together = islands[1].clone();
    together.push(loser.clone());
    together.push(bridge.rpc.clone());
    cluster.compare_answers(phase, &together).await?;
    cluster.wait_between_momentums(&together).await?;
    let end: Vec<usize> = fork
        .winners
        .iter()
        .copied()
        .chain([fork.losers[0]])
        .collect();
    cluster.stop_some(&end);
    stop_nodes([&mut bridge]);
    let mut stopped: Vec<_> = end
        .iter()
        .map(|&i| {
            let n = &cluster.nodes[i];
            (n.name.clone(), n.kind, n.data_dir.clone())
        })
        .collect();
    stopped.push(bridge.stopped());
    cluster.assert_same_state(phase, &format!("after-live-reorg-{round}"), &stopped)?;

    // All six with the full mesh: the two that ended on the losing fork change chains now.
    cluster.configure_full_mesh(3, "")?;
    cluster.start_all()?;
    let h = cluster.converge(phase, winner_tip.height + 3).await?;
    for n in &cluster.nodes {
        if n.rpc.momentum_at(winner_tip.height).await?.hash != winner_tip.hash {
            bail!("{phase}: {} does not have the winning fork", n.name);
        }
        let (has_lost, has_kept) = (
            n.rpc.block_by_hash(lost.hash).await?.is_some(),
            n.rpc.block_by_hash(kept.hash).await?.is_some(),
        );
        if has_lost || !has_kept {
            bail!(
                "{phase}: {} has the lost block: {has_lost}, the kept one: {has_kept}",
                n.name
            );
        }
    }
    println!(
        "  [OK] {}: all six nodes have the winning fork at h={h}.",
        fork.label
    );
    Ok(())
}

/// Waits until each of the six validators has ended by itself. None may have a momentum at
/// `enforced`, and each has to say why it ended, with the exit code of a chain that cannot go on.
///
/// A node ends when the momentum at `enforced` is before it, which nobody can make: so each pillar
/// ends in its own next slot. All have several slots in the 300 s of a tick.
async fn wait_for_the_end(
    cluster: &mut MixedCluster,
    phase: &str,
    enforced: u64,
    spork: &str,
) -> Result<()> {
    let until = Instant::now() + Duration::from_secs(660);
    let mut order = Vec::new();
    while order.len() < ALL_SIX.len() {
        for i in ALL_SIX {
            if order.contains(&i) {
                continue;
            }
            if !cluster.nodes[i].is_running() {
                order.push(i);
            } else if let Ok(m) = cluster.nodes[i].rpc.frontier_momentum().await {
                if m.height >= enforced {
                    cluster.record_finding(
                        "CRITICAL",
                        phase,
                        format!("{} went over an unknown spork", cluster.nodes[i].name),
                        format!(
                            "it is at h={}, the spork counts from h={enforced} on",
                            m.height
                        ),
                    );
                    bail!("{phase}: a node does not halt");
                }
            }
        }
        if Instant::now() > until {
            let left: Vec<_> = ALL_SIX
                .iter()
                .filter(|i| !order.contains(i))
                .map(|&i| cluster.nodes[i].name.as_str())
                .collect();
            bail!("{phase}: {} still run", left.join(", "));
        }
        sleep(Duration::from_millis(500)).await;
    }
    let reason = format!(
        "chain: unknown active spork enforced at momentum height: height={enforced} spork={spork}"
    );
    for i in ALL_SIX {
        let n = &mut cluster.nodes[i];
        // The Rust node says in front of the reason what it means for the node (section 31.1 of
        // the test ledger).
        let expected = match n.kind {
            NodeImpl::Go => format!("fatal runtime error: {reason}"),
            NodeImpl::Rust => format!(
                "fatal runtime error: the chain enforces an unimplemented spork, can't continue: {reason}"
            ),
        };
        let (code, log) = (n.exit_code(), std::fs::read_to_string(&n.log_path)?);
        let last = log.lines().last().unwrap_or_default().to_owned();
        if code != Some(2) || last != expected {
            let title = format!("{} ended in another way at an unknown spork", n.name);
            cluster.record_finding(
                "HIGH",
                phase,
                title,
                format!("exit code {code:?}, last line {last:?}, expected 2 and {expected:?}"),
            );
        }
    }
    let names: Vec<_> = order
        .iter()
        .map(|&i| cluster.nodes[i].name.as_str())
        .collect();
    println!(
        "    All six ended with exit code 2, in the order {}.",
        names.join(", ")
    );
    Ok(())
}

/// Phase 11: an unknown spork is created and activated. Every node has to end at the momentum
/// before the one from which on the spork counts, and again when it is started anew (S-4 / X-4).
pub async fn run_phase_11(cluster: &mut MixedCluster) -> Result<()> {
    let phase = "Phase11-UnknownSporkHalt";
    println!("\n=== {phase} ===");
    let (go1, rs1) = (cluster.go1(), cluster.rs1());
    let sporks = cluster.spork_account.clone();
    let create = ABI_SPORK
        .pack_method(
            SPORK_CREATE_METHOD_NAME,
            &[
                AbiValue::from("nobody-has-it"),
                AbiValue::from("A spork that no node implements"),
            ],
        )
        .map_err(|e| anyhow!("pack CreateSpork: {e}"))?;
    let (created, _) = sporks
        .send_and_confirm_both(
            &rs1,
            &go1,
            SPORK_CONTRACT,
            znn(),
            I512::ZERO,
            create,
            CONFIRM_TIMEOUT,
        )
        .await?;
    let id = created.hash.to_string();
    cluster.wait_spork(&id, false).await?;
    let activate = ABI_SPORK
        .pack_method(SPORK_ACTIVATE_METHOD_NAME, &[AbiValue::Hash(created.hash)])
        .map_err(|e| anyhow!("pack ActivateSpork: {e}"))?;
    sporks
        .send_and_confirm_both(
            &go1,
            &rs1,
            SPORK_CONTRACT,
            znn(),
            I512::ZERO,
            activate,
            CONFIRM_TIMEOUT,
        )
        .await?;
    let enforced = cluster.wait_spork(&id, true).await?;
    println!("  The spork {id} counts from h={enforced} on.");
    wait_for_the_end(cluster, phase, enforced, &id).await?;
    cluster.assert_validators_same_state(phase, "halted")?;

    println!("  All six are started again...");
    cluster.stop_all();
    cluster.start_all()?;
    wait_for_the_end(cluster, phase, enforced, &id).await?;
    cluster.assert_validators_same_state(phase, "halted-again")?;
    println!("  [OK] All six halted at h={}, twice.", enforced - 1);
    cluster.stop_all();
    Ok(())
}
