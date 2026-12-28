//! Go and Rust nodes in one network: 3 `go-zenon-v1` + 3 `zenon-rs` pillars, and an adversary.
//!
//! After every phase all six nodes have to give the same answers, byte for byte: every momentum,
//! every account chain, everything that the read-only RPC methods say (`compare.rs`). Whenever the
//! nodes are down, their whole state is compared entry by entry (`state.rs`). The phases:
//!   1. Bootstrap over legacy devp2p, production by both kinds, rules before the sporks
//!   2. Live activation of the five upgrade sporks; nodes that restart during the switch to libp2p
//!   3. All 12 embedded contracts, WebSocket subscriptions text by text
//!   4. Regressions, ABI mutation fuzzer, malformed JSON-RPC, batches and paging
//!   5. Chaos: double-spend races between Go and Rust nodes, congestion
//!   6. A rogue P2P peer with malformed momentums, side chains and junk
//!   7. SIGKILL, halt of the whole net, a net of two nodes, `znnd rollback`
//!   8. Go fork against Rust fork with contract receives on both sides, deep reorgs both ways
//!   9. The same chain made by 6 Go, 6 Rust and 3 + 3 pillars with the same keys
//!  10. Sync from only the other kind: from genesis over both P2P stacks, and after a rollback
//!  11. Emergency halt at an unknown spork, and refusal to start after it
//!
//! `tools/go-v1-mixed-testnet/build.sh` builds the Go side. Run:
//!   cargo run --release -p zenon-node --example mixed_testnet_fuzzer -- \
//!     --go-znnd <dir>/bin/znnd --go-statedump <dir>/bin/statedump \
//!     --rs-znnd ./target/release/znnd \
//!     --work-dir /tmp/zenon-mixed-fuzz \
//!     --seed 1337

/// `anyhow!`-style formatted [`shim::Error`].
macro_rules! anyhow {
    ($($arg:tt)*) => {
        $crate::shim::msg(format!($($arg)*))
    };
}

/// `bail!`-style early return with a formatted [`shim::Error`].
macro_rules! bail {
    ($($arg:tt)*) => {
        return Err(anyhow!($($arg)*))
    };
}

mod shim;

mod answers;
mod attacks;
mod cluster;
mod compare;
mod events;
mod nets;
mod phases_contracts;
mod phases_faults;
mod phases_fuzz;
mod phases_same_chain;
mod phases_sync;
mod phases_wire;
mod rpc_client;
mod slots;
mod state;
mod stats;
mod traffic;

use std::fs;
use std::path::PathBuf;
use std::time::Instant;

use crate::shim::Result;
use serde_json::json;

use crate::cluster::{Finding, MixedCluster};

/// The last phase.
const PHASES: u8 = 11;

struct CliArgs {
    go_znnd: PathBuf,
    go_statedump: PathBuf,
    rs_znnd: PathBuf,
    work_dir: PathBuf,
    seed: u64,
    abi_fuzz_rounds: usize,
    base_port: u16,
    start_phase: u8,
    max_phase: u8,
    compare_only: bool,
    compare_state_only: bool,
    hostile_peer_only: Option<String>,
}

fn parse_args() -> Result<CliArgs> {
    let mut go_znnd = PathBuf::from("/tmp/zenon-live-sync/go-znnd");
    let mut go_statedump = PathBuf::from("/tmp/zenon-live-sync/statedump");
    let mut rs_znnd = PathBuf::from("./target/release/znnd");
    let mut work_dir = PathBuf::from("/tmp/zenon-mixed-fuzz");
    let mut seed = 1337u64;
    let mut abi_fuzz_rounds = 240usize;
    let mut base_port = 39100u16;
    let mut start_phase = 1u8;
    let mut max_phase = PHASES;
    let mut compare_only = false;
    let mut compare_state_only = false;
    let mut hostile_peer_only = None;

    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--go-znnd" => {
                go_znnd = PathBuf::from(it.next().ok_or_else(|| anyhow!("missing --go-znnd"))?);
            }
            "--go-statedump" => {
                go_statedump =
                    PathBuf::from(it.next().ok_or_else(|| anyhow!("missing --go-statedump"))?);
            }
            "--rs-znnd" => {
                rs_znnd = PathBuf::from(it.next().ok_or_else(|| anyhow!("missing --rs-znnd"))?);
            }
            "--work-dir" => {
                work_dir = PathBuf::from(it.next().ok_or_else(|| anyhow!("missing --work-dir"))?);
            }
            "--seed" => {
                seed = it
                    .next()
                    .ok_or_else(|| anyhow!("missing --seed"))?
                    .parse()?;
            }
            "--abi-fuzz-rounds" => {
                abi_fuzz_rounds = it
                    .next()
                    .ok_or_else(|| anyhow!("missing --abi-fuzz-rounds"))?
                    .parse()?;
            }
            "--base-port" => {
                base_port = it
                    .next()
                    .ok_or_else(|| anyhow!("missing --base-port"))?
                    .parse()?;
            }
            "--start-phase" => {
                start_phase = it
                    .next()
                    .ok_or_else(|| anyhow!("missing --start-phase"))?
                    .parse()?;
            }
            "--max-phase" => {
                max_phase = it
                    .next()
                    .ok_or_else(|| anyhow!("missing --max-phase"))?
                    .parse()?;
            }
            "--compare-only" => compare_only = true,
            "--compare-state-only" => compare_state_only = true,
            "--hostile-peer-only" => {
                hostile_peer_only = Some(
                    it.next()
                        .ok_or_else(|| anyhow!("missing --hostile-peer-only"))?,
                );
            }
            "--help" | "-h" => {
                println!(
                    "Usage: mixed_testnet_fuzzer [OPTIONS]\n\
                     Options:\n\
                       --go-znnd <PATH>         Path to the znnd of go-zenon-v1\n\
                       --go-statedump <PATH>    Path to statedump (tools/go-v1-mixed-testnet)\n\
                       --rs-znnd <PATH>         Path to zenon-rs znnd binary\n\
                       --work-dir <DIR>         Isolated working directory (default: /tmp/zenon-mixed-fuzz)\n\
                       --seed <U64>             Deterministic PRNG seed (default: 1337)\n\
                       --abi-fuzz-rounds <N>    ABI mutation fuzz count (default: 240)\n\
                       --base-port <U16>        Base localhost TCP/UDP port (default: 39100)\n\
                       --start-phase <1..11>    Start at phase N (reuses --work-dir if > 1, default: 1)\n\
                       --max-phase <1..11>      Stop after phase N (default: 11)\n\
                       --compare-only           Start nothing: compare the answers of the six nodes that\n\
                                                already run on --base-port with --work-dir\n\
                       --compare-state-only     Start nothing: compare the state of the six nodes in\n\
                                                --work-dir, which must not run\n\
                       --hostile-peer-only <T>  Start nothing: the attacks of phase 6 with T in their name,\n\
                                                \"\" for all, against such nodes"
                );
                std::process::exit(0);
            }
            other => bail!("unknown argument: {other}"),
        }
    }

    if start_phase < 1 || start_phase > max_phase || max_phase > PHASES {
        bail!(
            "invalid phase range: require 1 <= --start-phase ({start_phase}) <= --max-phase ({max_phase}) <= {PHASES}"
        );
    }
    if !go_statedump.exists() {
        bail!("statedump binary not found at {go_statedump:?}");
    }
    if !go_znnd.exists() {
        bail!("go-znnd binary not found at {:?}", go_znnd);
    }
    if !rs_znnd.exists() {
        bail!("zenon-rs znnd binary not found at {:?}", rs_znnd);
    }
    Ok(CliArgs {
        go_znnd: fs::canonicalize(go_znnd)?,
        go_statedump: fs::canonicalize(go_statedump)?,
        rs_znnd: fs::canonicalize(rs_znnd)?,
        work_dir,
        seed,
        abi_fuzz_rounds,
        base_port,
        start_phase,
        max_phase,
        compare_only,
        compare_state_only,
        hostile_peer_only,
    })
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = parse_args()?;
    let started = Instant::now();

    println!("=========================================================================");
    println!("  ZENON 6-NODE MIXED-VALIDATOR SUITE (3 go-zenon-v1 + 3 zenon-rs)");
    println!("=========================================================================");
    println!("  go-zenon-v1 znnd: {:?}", args.go_znnd);
    println!("  zenon-rs znnd   : {:?}", args.rs_znnd);
    println!("  work-dir        : {:?}", args.work_dir);
    println!("  seed            : {}", args.seed);
    println!("  abi-fuzz-rounds : {}", args.abi_fuzz_rounds);
    println!("  base-port       : {}", args.base_port);

    let mut cluster = if args.start_phase > 1
        || args.compare_only
        || args.compare_state_only
        || args.hostile_peer_only.is_some()
    {
        MixedCluster::open_existing(
            args.work_dir.clone(),
            args.go_znnd,
            args.rs_znnd,
            args.go_statedump,
            args.base_port,
        )?
    } else {
        MixedCluster::create(
            args.work_dir.clone(),
            args.go_znnd,
            args.rs_znnd,
            args.go_statedump,
            args.base_port,
        )?
    };
    println!("  genesis hash    : {}", cluster.genesis_hash);
    for n in &cluster.nodes {
        println!(
            "  validator {:4} ({:8}): p2p={} http={} ws={} producer={} peer_id={}",
            n.name, n.kind, n.p2p_port, n.http_port, n.ws_port, n.producer_addr, n.peer_id
        );
    }

    if args.compare_state_only {
        cluster.assert_validators_same_state("CompareState", "now")?;
        return verdict(&cluster.findings);
    }
    if args.compare_only {
        let all = [0, 1, 2, 3, 4, 5];
        cluster
            .assert_no_chain_split("CompareOnly", &all, Some(1))
            .await?;
        cluster.assert_differences_are_found().await?;
        cluster.assert_same_answers("CompareOnly", &all).await?;
        cluster.compare_stats("CompareOnly", &all).await?;
        return verdict(&cluster.findings);
    }

    if let Some(only) = &args.hostile_peer_only {
        phases_wire::run_phase_6(&mut cluster, only).await?;
        return verdict(&cluster.findings);
    }

    let mut completed_phases = Vec::new();
    let run_res: Result<()> = async {
        if args.start_phase > 1 {
            cluster.configure_full_mesh(3, "")?;
            cluster.start_all()?;
            cluster.wait_whole().await?;
            // Like go-zenon-v1's harness: let every node pass the highest frontier seen at restart
            // before comparing chains, so forks left by an interrupted partition (Phase 8) can
            // reorg onto the heavier chain first.
            let mut max_h = 0;
            for node in &cluster.nodes {
                max_h = max_h.max(node.rpc.frontier_momentum().await?.height);
            }
            cluster
                .wait_all_height(
                    &[0, 1, 2, 3, 4, 5],
                    max_h + 2,
                    std::time::Duration::from_secs(180),
                )
                .await?;
            let h = cluster
                .assert_no_chain_split("ResumeCheck", &[0, 1, 2, 3, 4, 5], Some(1))
                .await?;
            println!("  [RESUME] Re-started existing 6-node cluster cleanly at verified h={h}.");
        }
        if args.start_phase <= 1 && args.max_phase >= 1 {
            phases_contracts::run_phase_1(&mut cluster).await?;
            completed_phases.push("Phase 1: Bootstrap & Pre-Spork");
        }
        if args.start_phase <= 2 && args.max_phase >= 2 {
            phases_contracts::run_phase_2(&mut cluster).await?;
            completed_phases.push("Phase 2: Live Spork Activation Ladder (8 Sporks)");
        }
        if args.start_phase <= 3 && args.max_phase >= 3 {
            phases_contracts::run_phase_3(&mut cluster).await?;
            completed_phases.push("Phase 3: All 12 Embedded Contracts & WebSocket Parity");
        }
        if args.start_phase <= 4 && args.max_phase >= 4 {
            phases_fuzz::run_phase_4(&mut cluster, args.seed, args.abi_fuzz_rounds).await?;
            completed_phases.push("Phase 4: PR Regressions, ABI Fuzzing & accountPool Probe");
        }
        if args.start_phase <= 5 && args.max_phase >= 5 {
            phases_fuzz::run_phase_5(&mut cluster, args.seed).await?;
            completed_phases.push("Phase 5: Double-Spend Races & Congestion Burst");
        }
        if args.start_phase <= 6 && args.max_phase >= 6 {
            phases_wire::run_phase_6(&mut cluster, "").await?;
            completed_phases.push("Phase 6: Rogue Adversarial P2P Wire Fuzzer");
        }
        if args.start_phase <= 7 && args.max_phase >= 7 {
            phases_faults::run_phase_7(&mut cluster).await?;
            completed_phases.push("Phase 7: SIGKILL Crash, Full Halt/Restart & Quorum Recovery");
        }
        if args.start_phase <= 8 && args.max_phase >= 8 {
            phases_faults::run_phase_8(&mut cluster, args.seed).await?;
            completed_phases.push("Phase 8: 3-Go vs 3-Rust Network Partition & Competing Reorg");
        }
        if args.start_phase <= 9 && args.max_phase >= 9 {
            phases_same_chain::run_phase_9(&mut cluster, args.seed).await?;
            completed_phases.push("Phase 9: The Same Chain by Go, Rust and Mixed Pillars");
        }
        if args.start_phase <= 10 && args.max_phase >= 10 {
            phases_sync::run_phase_10(&mut cluster).await?;
            completed_phases.push("Phase 10: Sync From Only the Other Kind");
        }
        if args.start_phase <= 11 && args.max_phase >= 11 {
            phases_faults::run_phase_11(&mut cluster).await?;
            completed_phases.push("Phase 11: Unknown Spork Emergency Halt & Restart Refusal");
        }
        Ok(())
    }
    .await;

    cluster.stop_all();
    cluster.search_side_logs()?;
    let whole_run = args.start_phase == 1 && run_res.is_ok();
    if let Err(e) = cluster.report_slots(whole_run) {
        cluster.record_finding(
            "HIGH",
            "Slots",
            "The slots could not be counted",
            e.to_string(),
        );
    }

    let elapsed = started.elapsed().as_secs_f64();
    let prod = cluster.production_summary();
    let report = json!({
        "elapsed_sec": elapsed,
        "seed": args.seed,
        "genesis_hash": cluster.genesis_hash.to_string(),
        "last_verified_height": cluster.last_verified_height,
        "production": prod,
        "completed_phases": completed_phases,
        "findings": cluster.findings,
        "outcome": match &run_res {
            Ok(()) => "COMPLETED",
            Err(e) => e.to_string().leak(),
        }
    });
    let report_path = args.work_dir.join("report.json");
    let _ = fs::write(&report_path, serde_json::to_string_pretty(&report)?);

    println!("\n=========================================================================");
    println!("  FINAL ADVERSARIAL TESTBED SUMMARY ({elapsed:.1}s)");
    println!("=========================================================================");
    println!(
        "  Completed phases     : {}/{}",
        completed_phases.len(),
        args.max_phase
    );
    println!("  Verified height      : {}", cluster.last_verified_height);
    println!(
        "  Pillar production    : Go={} momentums, Rust={} momentums",
        prod["go_momentums"], prod["rs_momentums"]
    );
    println!("  Total findings       : {}", cluster.findings.len());
    for (idx, f) in cluster.findings.iter().enumerate() {
        println!(
            "    {}. [{}][{}] {} — {}",
            idx + 1,
            f.severity,
            f.phase,
            f.title,
            f.details
        );
    }
    println!("  Report JSON          : {:?}", report_path);
    println!("=========================================================================");

    run_res?;
    verdict(&cluster.findings)
}

/// How a run ends: with an error, if anything was found that is more than a note.
fn verdict(findings: &[Finding]) -> Result<()> {
    let wrong = findings.iter().filter(|f| f.severity != "INFO").count();
    println!("  {} findings", findings.len());
    if wrong > 0 {
        bail!("{wrong} findings");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_with_a_finding_ends_with_an_error() {
        let finding = |severity: &str| Finding {
            severity: severity.to_owned(),
            phase: "CompareOnly".to_owned(),
            title: String::new(),
            details: String::new(),
        };
        assert!(verdict(&[]).is_ok());
        assert!(verdict(&[finding("INFO")]).is_ok());
        for severity in ["CRITICAL", "HIGH", "MEDIUM"] {
            assert!(verdict(&[finding("INFO"), finding(severity)]).is_err());
        }
    }
}
