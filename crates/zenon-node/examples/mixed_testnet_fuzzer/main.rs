//! Reproducible 6-Node Mixed-Validator (3 `go-zenon` + 3 `zenon-rs`) Adversarial Testbed & Fuzzer.
//!
//! Actively attempts to split, crash, or diverge `zenon-rs` against `go-zenon` across 10 phases:
//!   1. Legacy DevP2P 6-node bootstrap (3 Go + 3 Rust Pillars), cross-impl production & pre-spork tests
//!   2. Live Spork Activation Ladder (Libp2pSpork live transport cutover, DynamicPlasmaSpork v1->v2
//!      + S-7/S-7b + PR #174/#179/#223/#339/#346, PTLCSpork, EmbeddedRefundSpork, EpochRewardTermsSpork)
//!   3. Full Exercise of all 12 Embedded Contracts + Ledger + PoW + WebSocket Subscriptions
//!   4. Historical `go-zenon` PR Regressions + Deterministic ABI Mutation Fuzzer + RPC/accountPool Probe
//!   5. Concurrent Chaos, Simultaneous Go-vs-Rust Double-Spend Races & Dynamic Plasma Congestion Bursts
//!   6. Rogue Adversarial P2P Wire Fuzzer (PR #350 bad pubkey len, tampered ChangesHash, side-chains, junk)
//!   7. SIGKILL Crash & WAL Recovery, Full 6-Node Halt & Staggered Restart (S-5), Quorum Loss & Rejoin
//!   8. Intentional 3-Go vs 3-Rust Network Partition & Competing Fork Reorg (BOTH directions!)
//!   9. Cold 7th-Node Cross-Implementation Sync from Genesis (`rs-cold`<-`go1`, `go-cold`<-`rs1`)
//!  10. Unknown Spork Activation Emergency Halt & Post-Halt Restart Refusal (S-4 / X-4)
//!
//! Run:
//!   cargo run --release -p zenon-node --example mixed_testnet_fuzzer -- \
//!     --go-znnd /tmp/zenon-live-sync/go-znnd \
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

mod cluster;
mod phases_contracts;
mod phases_faults;
mod phases_fuzz;
mod rpc_client;

use std::fs;
use std::path::PathBuf;
use std::time::Instant;

use crate::shim::Result;
use serde_json::json;

use crate::cluster::MixedCluster;

struct CliArgs {
    go_znnd: PathBuf,
    rs_znnd: PathBuf,
    work_dir: PathBuf,
    seed: u64,
    abi_fuzz_rounds: usize,
    base_port: u16,
    start_phase: u8,
    max_phase: u8,
}

fn parse_args() -> Result<CliArgs> {
    let mut go_znnd = PathBuf::from("/tmp/zenon-live-sync/go-znnd");
    let mut rs_znnd = PathBuf::from("./target/release/znnd");
    let mut work_dir = PathBuf::from("/tmp/zenon-mixed-fuzz");
    let mut seed = 1337u64;
    let mut abi_fuzz_rounds = 240usize;
    let mut base_port = 39100u16;
    let mut start_phase = 1u8;
    let mut max_phase = 10u8;

    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--go-znnd" => {
                go_znnd = PathBuf::from(it.next().ok_or_else(|| anyhow!("missing --go-znnd"))?);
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
            "--help" | "-h" => {
                println!(
                    "Usage: mixed_testnet_fuzzer [OPTIONS]\n\
                     Options:\n\
                       --go-znnd <PATH>         Path to go-zenon znnd binary\n\
                       --rs-znnd <PATH>         Path to zenon-rs znnd binary\n\
                       --work-dir <DIR>         Isolated working directory (default: /tmp/zenon-mixed-fuzz)\n\
                       --seed <U64>             Deterministic PRNG seed (default: 1337)\n\
                       --abi-fuzz-rounds <N>    ABI mutation fuzz count (default: 240)\n\
                       --base-port <U16>        Base localhost TCP/UDP port (default: 39100)\n\
                       --start-phase <1..10>    Start at phase N (reuses --work-dir if > 1, default: 1)\n\
                       --max-phase <1..10>      Stop after phase N (default: 10)"
                );
                std::process::exit(0);
            }
            other => bail!("unknown argument: {other}"),
        }
    }

    if !(1..=10).contains(&start_phase) || !(1..=10).contains(&max_phase) || start_phase > max_phase
    {
        bail!(
            "invalid phase range: require 1 <= --start-phase ({start_phase}) <= --max-phase ({max_phase}) <= 10"
        );
    }
    if !go_znnd.exists() {
        bail!("go-znnd binary not found at {:?}", go_znnd);
    }
    if !rs_znnd.exists() {
        bail!("zenon-rs znnd binary not found at {:?}", rs_znnd);
    }
    Ok(CliArgs {
        go_znnd: fs::canonicalize(go_znnd)?,
        rs_znnd: fs::canonicalize(rs_znnd)?,
        work_dir,
        seed,
        abi_fuzz_rounds,
        base_port,
        start_phase,
        max_phase,
    })
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = parse_args()?;
    let started = Instant::now();

    println!("=========================================================================");
    println!("  ZENON 6-NODE MIXED-VALIDATOR ADVERSARIAL FUZZ SUITE (3 Go + 3 Rust)");
    println!("=========================================================================");
    println!("  go-znnd         : {:?}", args.go_znnd);
    println!("  zenon-rs znnd   : {:?}", args.rs_znnd);
    println!("  work-dir        : {:?}", args.work_dir);
    println!("  seed            : {}", args.seed);
    println!("  abi-fuzz-rounds : {}", args.abi_fuzz_rounds);
    println!("  base-port       : {}", args.base_port);

    let mut cluster = if args.start_phase > 1 {
        MixedCluster::open_existing(
            args.work_dir.clone(),
            args.go_znnd,
            args.rs_znnd,
            args.base_port,
        )?
    } else {
        MixedCluster::create(
            args.work_dir.clone(),
            args.go_znnd,
            args.rs_znnd,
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

    let mut completed_phases = Vec::new();
    let run_res: Result<()> = async {
        if args.start_phase > 1 {
            cluster.configure_full_mesh(3, "")?;
            cluster.start_all()?;
            cluster
                .wait_ready(&[0, 1, 2, 3, 4, 5], 3, std::time::Duration::from_secs(90))
                .await?;
            // Like go-zenon-v1's harness: let every node pass the highest frontier seen at restart
            // before comparing chains, so forks left by an interrupted partition (Phase 8) can
            // reorg onto the heavier chain first.
            let mut max_h = 0;
            for node in &cluster.nodes {
                if let Ok(fm) = node.rpc.frontier_momentum().await {
                    max_h = max_h.max(fm.height);
                }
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
            phases_fuzz::run_phase_6(&mut cluster).await?;
            completed_phases.push("Phase 6: Rogue Adversarial P2P Wire Fuzzer");
        }
        if args.start_phase <= 7 && args.max_phase >= 7 {
            phases_faults::run_phase_7(&mut cluster).await?;
            completed_phases.push("Phase 7: SIGKILL Crash, Full Halt/Restart & Quorum Recovery");
        }
        if args.start_phase <= 8 && args.max_phase >= 8 {
            phases_faults::run_phase_8(&mut cluster).await?;
            completed_phases.push("Phase 8: 3-Go vs 3-Rust Network Partition & Competing Reorg");
        }
        if args.start_phase <= 9 && args.max_phase >= 9 {
            phases_faults::run_phase_9(&mut cluster, args.base_port).await?;
            completed_phases.push("Phase 9: Cold Cross-Impl Genesis Sync");
        }
        if args.start_phase <= 10 && args.max_phase >= 10 {
            phases_faults::run_phase_10(&mut cluster).await?;
            completed_phases.push("Phase 10: Unknown Spork Emergency Halt & Restart Refusal");
        }
        Ok(())
    }
    .await;

    cluster.stop_all();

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

    run_res
}
