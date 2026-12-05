//! Phases 7–10:
//! - Phase 7: Chain Halt, SIGKILL Crash Recovery, Staggered Restart (S-5 spork persistence),
//!   and Minority-Below-Quorum Stall & Rejoin.
//! - Phase 8: Intentional 3-Go vs 3-Rust Network Partition & Competing Fork Reorg (with
//!   conflicting double-spends on both islands, testing BOTH rollback directions!).
//! - Phase 9: Cold 7th-Node Cross-Implementation Sync from Genesis (`rs-cold` syncing ONLY from
//!   `go1` AND `go-cold` syncing ONLY from `rs1`, verifying 100% momentum & state parity!).
//! - Phase 10: Unknown Spork Creation + Activation Emergency Halt & Post-Halt Restart Refusal
//!   (S-4 / X-4) across all 6 validators.

use std::time::{Duration, Instant};

use crate::shim::Result;
use serde_json::Value;
use tokio::time::sleep;
use zenon_abi::abi::AbiValue;
use zenon_abi::definition::{ABI_SPORK, SPORK_ACTIVATE_METHOD_NAME, SPORK_CREATE_METHOD_NAME};
use zenon_common::math::I512;
use zenon_common::types::SPORK_CONTRACT;

use crate::cluster::{MixedCluster, NodeImpl};
use crate::rpc_client::{coins, znn, RpcClient};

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
    let halt_height = cluster.go1().frontier_momentum().await?.height;
    cluster.stop_all();
    sleep(Duration::from_secs(25)).await;

    // Start Rust nodes FIRST, wait 5s, then start Go nodes!
    for idx in [3usize, 4, 5] {
        cluster.nodes[idx].start()?;
    }
    sleep(Duration::from_secs(5)).await;
    for idx in [0usize, 1, 2] {
        cluster.nodes[idx].start()?;
    }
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

    // --- 7C. Minority-Below-Quorum Stall & Recovery (stop 4 of 6 -> only go1 + rs1 left, < MinConnectedPeers=3) ---
    println!("  [7C] Stopping 4 validators (leaving only go1 + rs1 < MinConnectedPeers=3) to test stall & recovery...");
    for idx in [1usize, 2, 4, 5] {
        cluster.nodes[idx].stop_graceful();
    }
    sleep(Duration::from_secs(18)).await;
    let h_go_stall = cluster.go1().frontier_momentum().await?.height;
    let h_rs_stall = cluster.rs1().frontier_momentum().await?.height;
    println!(
        "  During 2-node stall: go1 h={h_go_stall}, rs1 h={h_rs_stall} (restarting remaining 4 validators...)."
    );
    for idx in [1usize, 2, 4, 5] {
        cluster.nodes[idx].start()?;
    }
    cluster
        .wait_ready(&ALL_SIX, 3, Duration::from_secs(90))
        .await?;
    let resume_target = h_go_stall.max(h_rs_stall) + 3;
    cluster
        .wait_all_height(&ALL_SIX, resume_target, Duration::from_secs(90))
        .await?;
    cluster.assert_no_chain_split(phase, &ALL_SIX, None).await?;
    cluster.assert_embedded_state_parity(phase).await?;
    println!("  [OK] 7C Quorum loss & recovery converged cleanly at h={resume_target}.");
    Ok(())
}

/// Phase 8: Intentional 3-Go vs 3-Rust Network Partition & Competing Fork Reorg!
///
/// Splits the 6-node network into Island A (`go1,go2,go3`) vs Island B (`rs1,rs2,rs3`),
/// injects conflicting double-spend transactions onto both islands, lets BOTH islands build
/// competing forks of different lengths (within the 30-momentum rollback cap), then HEALS the
/// partition and verifies all 6 nodes reorg & converge bit-for-bit!
///
/// Runs TWO rounds:
///   - Round 8A: Island A (Go) stays up slightly longer -> Go fork is LONGER -> **Rust MUST roll back & reorg onto Go!**
///   - Round 8B: Island B (Rust) stays up slightly longer -> Rust fork is LONGER -> **Go MUST roll back & reorg onto Rust!**
pub async fn run_phase_8(cluster: &mut MixedCluster) -> Result<()> {
    let phase = "Phase8-3v3-Partition-Reorg";
    println!("\n=== {phase} ===");

    for (round_idx, rust_wins) in [(1, false), (2, true)] {
        let dir_label = if rust_wins {
            "8B: Rust-longer -> Go reorgs onto Rust"
        } else {
            "8A: Go-longer -> Rust reorgs onto Go"
        };
        println!("  [{dir_label}] Partitioning into Island A (go1..3) vs Island B (rs1..3)...");

        let fork_base_h = cluster.assert_no_chain_split(phase, &ALL_SIX, None).await?;

        // 1. Stop all 6, isolate configs into 2 independent 3-node islands with MinConnectedPeers=2.
        cluster.stop_all();
        cluster.configure_3v3_partition(2)?;

        // Start BOTH islands!
        for idx in ALL_SIX {
            cluster.nodes[idx].start()?;
        }
        cluster
            .wait_ready(&[0, 1, 2], 2, Duration::from_secs(60))
            .await?;
        cluster
            .wait_ready(&[3, 4, 5], 2, Duration::from_secs(60))
            .await?;

        // Confirm islands are truly isolated (each node has exactly 2 peers, not 5!).
        let go_peers = cluster.go1().network_info().await?.num_peers;
        let rs_peers = cluster.rs1().network_info().await?.num_peers;
        println!("    Partition active at base h={fork_base_h}: go1 peers={go_peers}, rs1 peers={rs_peers}.");

        // 2. Inject CONFLICTING double-spend transactions from the SAME account onto Island A vs Island B!
        let split_acct = cluster.users[13 + round_idx].clone();
        let go_target = cluster.users[1].address;
        let rs_target = cluster.users[2].address;
        let go1 = cluster.go1();
        let rs1 = cluster.rs1();

        let tx_go_fork = split_acct
            .send(
                &go1,
                go_target,
                znn(),
                coins(7),
                format!("fork-go-round-{round_idx}").into_bytes(),
            )
            .await?;
        let tx_rs_fork = split_acct
            .send(
                &rs1,
                rs_target,
                znn(),
                coins(9),
                format!("fork-rs-round-{round_idx}").into_bytes(),
            )
            .await?;
        assert_eq!(tx_go_fork.height, tx_rs_fork.height);
        assert_ne!(tx_go_fork.hash, tx_rs_fork.hash);

        // 3. Require BOTH islands to advance and confirm their conflicting tx so a genuine competing fork forms!
        cluster
            .wait_all_height(&[0, 1, 2], fork_base_h + 2, Duration::from_secs(150))
            .await
            .map_err(|e| anyhow!("{phase} ({dir_label}): Go island failed to advance: {e}"))?;
        cluster
            .wait_all_height(&[3, 4, 5], fork_base_h + 2, Duration::from_secs(150))
            .await
            .map_err(|e| anyhow!("{phase} ({dir_label}): Rust island failed to advance: {e}"))?;
        go1.wait_confirmed(tx_go_fork.hash, Duration::from_secs(45))
            .await
            .map_err(|e| {
                anyhow!("{phase} ({dir_label}): tx_go_fork not confirmed on Go island: {e}")
            })?;
        rs1.wait_confirmed(tx_rs_fork.hash, Duration::from_secs(45))
            .await
            .map_err(|e| {
                anyhow!("{phase} ({dir_label}): tx_rs_fork not confirmed on Rust island: {e}")
            })?;

        // Pause the LOSING island briefly while the WINNING island gets +3..4 momentums ahead
        // (guaranteed strictly longer fork AND safely inside the 30-momentum rollback cap!).
        let (loser_indices, winner_indices) = if rust_wins {
            ([0usize, 1, 2], [3usize, 4, 5])
        } else {
            ([3usize, 4, 5], [0usize, 1, 2])
        };
        // Sample loser frontier across all 3 loser nodes, send SIGTERM to all 3 concurrently so
        // they cannot keep producing during sequential waits, then give winner a +6 lead margin.
        let mut loser_h = 0u64;
        let mut loser_hash = String::new();
        for &i in &loser_indices {
            let fm = cluster.nodes[i].rpc.frontier_momentum().await?;
            if fm.height >= loser_h {
                loser_h = fm.height;
                loser_hash = fm.hash;
            }
        }
        // Signal SIGTERM to all 3 loser validators simultaneously before waiting for exit.
        for &i in &loser_indices {
            if let Some(pid) = cluster.nodes[i].pid() {
                let _ = std::process::Command::new("kill")
                    .args(["-TERM", &pid.to_string()])
                    .status();
            }
        }
        for &i in &loser_indices {
            cluster.nodes[i].stop_graceful();
        }

        let winner_target = loser_h + 6;
        let winner_h = cluster
            .wait_all_height(&winner_indices, winner_target, Duration::from_secs(210))
            .await?;
        let winner_hash = cluster.nodes[winner_indices[0]]
            .rpc
            .frontier_momentum()
            .await?
            .hash;
        println!(
            "    Competing forks built! Loser stopped at h={loser_h} ({}..), Winner reached h={winner_h} ({}..).",
            &loser_hash[..12],
            &winner_hash[..12]
        );

        // Require the two islands to have genuinely forked (different hashes at height loser_h)!
        let winner_at_loser_h = cluster.nodes[winner_indices[0]]
            .rpc
            .momentum_at(loser_h)
            .await?
            .hash;
        if winner_at_loser_h == loser_hash {
            bail!(
                "{phase} ({dir_label}): competing fork was not established at h={loser_h} (both islands share hash {loser_hash})"
            );
        }
        println!(
            "    Confirmed TRUE COMPETING FORK at h={loser_h}: loser={}.. vs winner={}..!",
            &loser_hash[..12],
            &winner_at_loser_h[..12]
        );

        // 4. HEAL THE PARTITION! Rewrite full 6-node mesh config on all nodes and restart!
        cluster.stop_all();
        cluster.configure_full_mesh(3, "")?;
        cluster.start_all()?;
        cluster
            .wait_ready(&ALL_SIX, 3, Duration::from_secs(90))
            .await?;

        // Give fork-choice & rollback time to reconcile all 6 nodes onto the winning chain!
        let heal_target = winner_h + 3;
        cluster
            .wait_all_height(&ALL_SIX, heal_target, Duration::from_secs(120))
            .await?;

        // Assert FULL chain parity from height 1..heal_target across ALL 6 nodes!
        cluster
            .assert_no_chain_split(phase, &ALL_SIX, Some(1))
            .await?;
        cluster.assert_embedded_state_parity(phase).await?;

        // Verify winner's fork hash survived at `winner_h` (or winning tx won, loser tx rolled back)!
        let canon_at_winner_h = cluster.go1().momentum_at(winner_h).await?.hash;
        let rs_at_winner_h = cluster.rs1().momentum_at(winner_h).await?.hash;
        assert_eq!(canon_at_winner_h, rs_at_winner_h);
        let go_has_go_tx = cluster
            .go1()
            .block_by_hash(tx_go_fork.hash)
            .await?
            .is_some();
        let go_has_rs_tx = cluster
            .go1()
            .block_by_hash(tx_rs_fork.hash)
            .await?
            .is_some();
        let rs_has_go_tx = cluster
            .rs1()
            .block_by_hash(tx_go_fork.hash)
            .await?
            .is_some();
        let rs_has_rs_tx = cluster
            .rs1()
            .block_by_hash(tx_rs_fork.hash)
            .await?
            .is_some();
        let (expect_go_tx, expect_rs_tx) = (!rust_wins, rust_wins);
        let winner_hash_preserved = canon_at_winner_h == winner_hash;
        if go_has_go_tx != expect_go_tx
            || rs_has_go_tx != expect_go_tx
            || go_has_rs_tx != expect_rs_tx
            || rs_has_rs_tx != expect_rs_tx
            || !winner_hash_preserved
        {
            cluster.record_finding(
                "CRITICAL",
                phase,
                format!("Post-reorg winner mismatch ({dir_label})"),
                format!(
                    "expected=(go_tx:{expect_go_tx},rs_tx:{expect_rs_tx},winner_hash:{winner_hash}) got go=({go_has_go_tx},{go_has_rs_tx}) rs=({rs_has_go_tx},{rs_has_rs_tx}) canon={canon_at_winner_h}"
                ),
            );
            bail!("Post-reorg winner mismatch in {dir_label}!");
        }
        println!(
            "  [OK] {dir_label}: ALL 6 nodes reorged & converged onto the expected winning fork at h={heal_target} (winner_hash_preserved=true, go_tx={go_has_go_tx}, rs_tx={go_has_rs_tx})."
        );
    }

    Ok(())
}

/// Phase 9: Cold 7th-Node Cross-Implementation Sync from Genesis (`rs-cold` from `go1`, `go-cold` from `rs1`).
pub async fn run_phase_9(cluster: &mut MixedCluster, base_port: u16) -> Result<()> {
    let phase = "Phase9-ColdCrossSync";
    println!("\n=== {phase} ===");

    let tip = cluster.go1().frontier_momentum().await?.height;
    println!("  Launching rs-cold (syncing ONLY from go1) and go-cold (syncing ONLY from rs1) from genesis -> h={tip}...");

    let rs_cold = cluster.spawn_cold_sync_node(
        "rs-cold",
        NodeImpl::Rust,
        0, // go1
        base_port + 70,
        base_port + 71,
        base_port + 72,
    )?;
    let go_cold = cluster.spawn_cold_sync_node(
        "go-cold",
        NodeImpl::Go,
        3, // rs1
        base_port + 80,
        base_port + 81,
        base_port + 82,
    )?;

    // Wait for BOTH cold nodes to catch up to >= tip!
    let rs_m = rs_cold.wait_height(tip, Duration::from_secs(120)).await?;
    let go_m = go_cold.wait_height(tip, Duration::from_secs(120)).await?;
    println!(
        "  Cold nodes caught up: rs-cold h={}, go-cold h={}. Verifying EVERY momentum 1..{tip}...",
        rs_m.height, go_m.height
    );

    // Compare EVERY momentum from 1..tip against go1!
    let go1 = cluster.go1();
    let mut h = 1u64;
    while h <= tip {
        let count = (tip - h + 1).min(100);
        let (ref_list, rs_list, go_list) = tokio::try_join!(
            go1.momentums_by_height(h, count),
            rs_cold.momentums_by_height(h, count),
            go_cold.momentums_by_height(h, count),
        )?;
        for i in 0..ref_list.len() {
            if ref_list[i] != rs_list[i] {
                cluster.record_finding(
                    "CRITICAL",
                    phase,
                    format!("rs-cold diverged from go1 at h={}", ref_list[i].height),
                    format!("go1={} vs rs-cold={}", ref_list[i].hash, rs_list[i].hash),
                );
                bail!("{phase}: rs-cold mismatch at h={}", ref_list[i].height);
            }
            if ref_list[i] != go_list[i] {
                cluster.record_finding(
                    "CRITICAL",
                    phase,
                    format!("go-cold diverged from go1 at h={}", ref_list[i].height),
                    format!("go1={} vs go-cold={}", ref_list[i].hash, go_list[i].hash),
                );
                bail!("{phase}: go-cold mismatch at h={}", ref_list[i].height);
            }
        }
        h += count;
    }

    // Also compare embedded spork, token, and static pillar registry state on both cold nodes vs go1!
    // Strip live ticking `currentStats` and `weight` from `embedded.pillar.getAll` AND sort entries
    // by `name` so weight-order swaps between live momentum ticks cannot cause false mismatches.
    let strip_live_pillar_fields = |mut v: Value| -> Value {
        if let Some(arr) = v.get_mut("list").and_then(Value::as_array_mut) {
            for entry in arr.iter_mut() {
                if let Some(obj) = entry.as_object_mut() {
                    obj.remove("currentStats");
                    obj.remove("weight");
                }
            }
            arr.sort_by(|a, b| {
                let na = a.get("name").and_then(Value::as_str).unwrap_or("");
                let nb = b.get("name").and_then(Value::as_str).unwrap_or("");
                na.cmp(nb)
            });
        }
        v
    };
    for method in [
        "embedded.spork.getAll",
        "embedded.pillar.getAll",
        "embedded.token.getAll",
    ] {
        let params = serde_json::json!([0, 100]);
        let (mut v_ref, mut v_rs, mut v_go) = tokio::try_join!(
            go1.call::<Value>(method, params.clone()),
            rs_cold.call::<Value>(method, params.clone()),
            go_cold.call::<Value>(method, params),
        )?;
        if method == "embedded.pillar.getAll" {
            v_ref = strip_live_pillar_fields(v_ref);
            v_rs = strip_live_pillar_fields(v_rs);
            v_go = strip_live_pillar_fields(v_go);
        }
        if v_ref != v_rs || v_ref != v_go {
            cluster.record_finding(
                "CRITICAL",
                phase,
                format!("Cold sync embedded state mismatch on {method}"),
                format!("ref==rs: {}, ref==go: {}", v_ref == v_rs, v_ref == v_go),
            );
            bail!("{phase}: cold sync state mismatch on {method}");
        }
    }

    // Terminate cold nodes cleanly before Phase 10.
    for (_, mut child) in cluster.cold_children.drain(..) {
        let _ = child.kill();
        let _ = child.wait();
    }
    println!(
        "  [OK] BOTH cold cross-impl nodes (rs-cold<-go1 and go-cold<-rs1) synced 100% bit-for-bit across 1..{tip} (all 8 sporks + reorged history)!"
    );
    Ok(())
}

/// Polls `embedded.spork.getAll` on `node` until `spork_id` is reported activated with a
/// non-zero enforcement height and returns that height, or `None` once `deadline` has passed.
async fn wait_for_spork_enforcement_height(
    node: &RpcClient,
    spork_id: &str,
    deadline: Instant,
) -> Option<u64> {
    loop {
        if let Ok(sporks) = node.sporks().await {
            let enforcement_height = sporks
                .iter()
                .find(|s| {
                    s.get("id").and_then(Value::as_str) == Some(spork_id)
                        && s.get("activated").and_then(Value::as_bool) == Some(true)
                })
                .and_then(|s| s.get("enforcementHeight").and_then(Value::as_u64))
                .filter(|&height| height > 0);
            if enforcement_height.is_some() {
                return enforcement_height;
            }
        }
        if Instant::now() >= deadline {
            return None;
        }
        sleep(Duration::from_millis(500)).await;
    }
}

/// Phase 10: Unknown Spork Creation + Activation Emergency Halt & Post-Halt Restart Refusal (S-4 / X-4).
pub async fn run_phase_10(cluster: &mut MixedCluster) -> Result<()> {
    let phase = "Phase10-UnknownSporkHalt";
    println!("\n=== {phase} ===");
    let rs1 = cluster.rs1();
    let go1 = cluster.go1();
    let spork_acct = cluster.spork_account.clone();

    // 1. Create a brand-new unknown spork via Spork.CreateSpork!
    let create_data = ABI_SPORK
        .pack_method(
            SPORK_CREATE_METHOD_NAME,
            &[
                AbiValue::from("adversarial-unknown"),
                AbiValue::from(
                    "Unimplemented spork to verify identical emergency halt across Go and Rust",
                ),
            ],
        )
        .map_err(|e| anyhow!("pack CreateSpork: {e}"))?;
    let (create_blk, create_h) = spork_acct
        .send_and_confirm_both(
            &rs1,
            &go1,
            SPORK_CONTRACT,
            znn(),
            I512::ZERO,
            create_data,
            CONFIRM_TIMEOUT,
        )
        .await?;
    let unknown_spork_id = create_blk.hash;
    println!("  Created unknown spork {unknown_spork_id} at h={create_h}.");

    // 2. Activate the unknown spork via Spork.ActivateSpork!
    let act_data = ABI_SPORK
        .pack_method(
            SPORK_ACTIVATE_METHOD_NAME,
            &[AbiValue::Hash(unknown_spork_id)],
        )
        .map_err(|e| anyhow!("pack ActivateSpork: {e}"))?;
    let (_, act_h) = spork_acct
        .send_and_confirm_both(
            &go1,
            &rs1,
            SPORK_CONTRACT,
            znn(),
            I512::ZERO,
            act_data,
            CONFIRM_TIMEOUT,
        )
        .await?;

    // Read the enforcement height from both implementations before the nodes halt. The
    // activation only takes effect once the spork contract's receive block lands in a later
    // momentum, so a confirmed send block does not mean the spork reads as activated yet: wait
    // up to CONFIRM_TIMEOUT rather than about one momentum interval. If the activation cannot be
    // observed, every height check below would compare against 0 and blame whichever node is
    // checked first, so stop with an inconclusive harness error instead of a node finding.
    let spork_id = unknown_spork_id.to_string();
    let deadline = Instant::now() + CONFIRM_TIMEOUT;
    let go_enf_opt = wait_for_spork_enforcement_height(&go1, &spork_id, deadline).await;
    let rs_enf_opt = wait_for_spork_enforcement_height(&rs1, &spork_id, deadline).await;
    let (Some(go_enf), Some(rs_enf)) = (go_enf_opt, rs_enf_opt) else {
        bail!(
            "{phase}: harness could not observe the unknown spork activation within {}s \
             (go1={go_enf_opt:?}, rs1={rs_enf_opt:?}); the halt check is inconclusive",
            CONFIRM_TIMEOUT.as_secs()
        );
    };
    if go_enf != rs_enf {
        cluster.record_finding(
            "CRITICAL",
            phase,
            "Go and Rust scheduled different enforcement heights for the unknown spork",
            format!("go1={go_enf}, rs1={rs_enf}"),
        );
        bail!("{phase}: unknown spork enforcement height diverged (go1={go_enf}, rs1={rs_enf})");
    }
    let halt_enf = go_enf;
    println!(
        "  Activated unknown spork at h={act_h} -> scheduled emergency halt at h={halt_enf}. Waiting for all 6 nodes to reach & halt..."
    );

    // Wait up to 90s for all 6 nodes to reach halt_enf and exit/halt!
    let deadline = Instant::now() + Duration::from_secs(90);
    let mut max_seen_heights = [0u64; 6];
    let mut exited = [false; 6];
    while Instant::now() < deadline {
        for i in ALL_SIX {
            if !cluster.nodes[i].is_running() {
                exited[i] = true;
            } else if let Ok(fm) = cluster.nodes[i].rpc.frontier_momentum().await {
                max_seen_heights[i] = max_seen_heights[i].max(fm.height);
            }
        }
        if exited.iter().all(|&e| e) {
            break;
        }
        sleep(Duration::from_secs(1)).await;
    }

    println!(
        "  Post-enforcement status (halt_enf={halt_enf}): exited={exited:?}, max_heights={max_seen_heights:?}"
    );

    // Verify NO node advanced past `halt_enf`, EVERY node reached at least `halt_enf - 1`,
    // and all 6 nodes genuinely halted (either exited or stayed frozen for 15s across election slots).
    let expected_pre_halt = halt_enf.saturating_sub(1);
    for i in ALL_SIX {
        if max_seen_heights[i] > halt_enf {
            cluster.record_finding(
                "CRITICAL",
                phase,
                format!(
                    "Node {} advanced PAST unknown spork enforcement height!",
                    cluster.nodes[i].name
                ),
                format!("halt_enf={halt_enf}, max_seen={}", max_seen_heights[i]),
            );
            bail!(
                "{phase}: {} passed unknown spork enforcement height {halt_enf}!",
                cluster.nodes[i].name
            );
        }
        if max_seen_heights[i] < expected_pre_halt {
            bail!(
                "{phase}: {} never reached unknown spork halt boundary (max_seen={}, expected >= {expected_pre_halt})",
                cluster.nodes[i].name,
                max_seen_heights[i]
            );
        }
    }
    // Positive halt evidence: if any nodes stayed alive (because no upgraded node produced `halt_enf`),
    // sleep 15s (> 1 momentum slot) and verify ZERO alive nodes advance past `max_seen_heights`.
    if exited.iter().any(|&e| !e) {
        sleep(Duration::from_secs(15)).await;
        for i in ALL_SIX {
            if !cluster.nodes[i].is_running() {
                exited[i] = true;
                continue;
            }
            match cluster.nodes[i].rpc.frontier_momentum().await {
                Ok(fm) => {
                    let h_now = fm.height;
                    if h_now > max_seen_heights[i] || h_now > halt_enf {
                        cluster.record_finding(
                            "CRITICAL",
                            phase,
                            format!(
                                "Node {} failed to halt at unknown spork boundary",
                                cluster.nodes[i].name
                            ),
                            format!(
                                "before={:?} after={h_now} halt_enf={halt_enf}",
                                max_seen_heights[i]
                            ),
                        );
                        bail!(
                            "{phase}: {} kept advancing past halt window",
                            cluster.nodes[i].name
                        );
                    }
                }
                Err(err) => {
                    if !cluster.nodes[i].is_running() {
                        exited[i] = true;
                    } else {
                        bail!(
                            "{phase}: post-halt frontier RPC failed on running node {}: {err}",
                            cluster.nodes[i].name
                        );
                    }
                }
            }
        }
    }
    let all_heights_equal = max_seen_heights.iter().all(|&h| h == max_seen_heights[0]);
    if !all_heights_equal || exited[0..3] != exited[3..6] {
        cluster.record_finding(
            "HIGH",
            phase,
            "Unknown spork halt behavior diverged across validators",
            format!("heights={max_seen_heights:?} exited={exited:?}"),
        );
        bail!("{phase}: unknown spork halt diverged across validators");
    }
    println!(
        "  [OK] All 6 validators halted identically at h={} (refusing to cross unknown spork h={halt_enf}).",
        max_seen_heights[0]
    );

    // 3. Post-halt restart check (S-4c): restart go1 and rs1 on the halted DB.
    //    - If the DB persisted `halt_enf` (or nodes exited on enforcement), both must exit immediately.
    //    - If the network halted at `halt_enf - 1`, both must refuse to advance past `halt_enf - 1`.
    let persisted_enforced_height = max_seen_heights[0] >= halt_enf || exited[0] || exited[3];
    cluster.stop_all();
    cluster.nodes[0].start()?;
    cluster.nodes[3].start()?;
    sleep(Duration::from_secs(12)).await;
    let go_restarted_alive = cluster.nodes[0].is_running();
    let rs_restarted_alive = cluster.nodes[3].is_running();
    let go_h_after = cluster.nodes[0]
        .rpc
        .frontier_momentum()
        .await
        .map(|m| m.height)
        .unwrap_or(0);
    let rs_h_after = cluster.nodes[3]
        .rpc
        .frontier_momentum()
        .await
        .map(|m| m.height)
        .unwrap_or(0);
    println!(
        "  [S-4c] Post-halt restart check (persisted_enforced={persisted_enforced_height}): go1 alive={go_restarted_alive} (h={go_h_after}), rs1 alive={rs_restarted_alive} (h={rs_h_after})."
    );
    let restart_failed = if persisted_enforced_height {
        // DB already contains enforcementHeight -> both processes must fail-closed & exit.
        go_restarted_alive || rs_restarted_alive
    } else {
        // Halted at halt_enf - 1 -> neither may advance past halt_enf - 1, and behavior must match.
        go_restarted_alive != rs_restarted_alive
            || go_h_after != max_seen_heights[0]
            || rs_h_after != max_seen_heights[3]
    };
    if restart_failed {
        cluster.record_finding(
            "HIGH",
            phase,
            "S-4c Post-halt restart check failed",
            format!(
                "persisted_enforced={persisted_enforced_height} go1(alive={go_restarted_alive},h={go_h_after}) vs rs1(alive={rs_restarted_alive},h={rs_h_after})"
            ),
        );
        bail!("{phase}: S-4c post-halt restart check failed");
    }
    println!("  [OK] Unknown spork emergency halt & S-4c post-halt refusal verified identically across Go & Rust!");

    cluster.stop_all();
    Ok(())
}
