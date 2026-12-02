---
id: bend-formal-verification
title: Bend 2.0.40 + Lean Verification
sidebar_position: 2
---

# Formal Verification with Bend 2.0.40 & Lean 4.34.0

`test/bend/` contains formal **Bend 2.0.40** models, machine-checked laws (`LAWS.bend`), proofs (`PROOF.bend`), mutant witnesses (`witness.bend`), trace printers (`trace.bend`), and the 6-step differential verification pipeline (`test/bend/run.sh`).

## Four Verified Protocol Suites

`zenon-rs` verifies both upstream `go-zenon` suites (`ledger`, `escrow`, byte-identical to upstream) plus two additional suites (`plasma`, `rewards`):

| Rule Suite | Directory | Laws | Witnessed Mutants | Lean Kernel (`--verdict`) | Core Invariants |
|---|---|---:|---:|---|---|
| **1. Ledger** | `test/bend/ledger/` | `20` | `16` | `ALL PROOFS CHECK` | Value conservation, overspend refusal, receive-once, addressee & confirmation rules, monotonic heights |
| **2. Escrow** | `test/bend/escrow/` | `33` | `17` | `ALL PROOFS CHECK` | HTLC/PTLC/Stake/Fusion payout-once, pre/post-DP stake cancel, expiry windows, exact failed-call refunds |
| **3. Plasma** | `test/bend/plasma/` | `54` | `37` | `ALL PROOFS CHECK` | Fusion conservation & fixed expiry, zero-plasma refusal, `content_selector` per-address skip, PR `#346` PoW monotonicity, Euclidean `nextResourcePrice`, `DynamicPlasmaSpork` height gates |
| **4. Rewards** | `test/bend/rewards/` | `53` | `31` | `ALL PROOFS CHECK` | Delegation weight conservation, epoch snapshots, `EpochRewardTermsSpork` protection, Sentinel strict `> 90%` uptime, multi-epoch settlement caps, claim-once `Collect` |
| **Total** | **4 suites** | **160** | **101** | **4 / 4 verified** | Zero `@unsafe`, zero `?TODO`, 100% mutant catch rate |

## Six-Step Verification Pipeline (`test/bend/run.sh`)

| Step | Stage | Pass Condition |
|---:|---|---|
| **0** | Version pin | Exact `bend 2.0.40` match (native or Docker) |
| **1** | Proofs | `bend <rule>/PROOF.bend --check-only` prints `ALL PROOFS CHECK` |
| **2** | Lean Kernel | `bend <rule>/PROOF.bend --verdict` inside pinned Lean 4.34.0 container prints `ALL PROOFS CHECK` |
| **3** | Mutants | All `101 / 101` mutants fail proofs AND their witness evaluates `True` on the model and `False` on the mutant |
| **4** | Node Differential | `cargo test -p zenon-node --test bend_laws` matches Bend model trace-for-trace |
| **5** | Fault Injection | Default build ignores all `ZENON_BEND_FAULT` env vars; `--features bend-faults` arms and detects all **21 fault hooks** |
| **6** | Exhaustive Traces | Sharded exhaustive short-sequence equivalence across every action alphabet |

:::info Zero Production Footprint
Nothing in `test/bend/` or behind `--features bend-faults` is compiled into default or release `znnd` binaries. Step 5 explicitly verifies default-build isolation across all 21 fault names.
:::

## Running Locally

```bash
# Steps 1–3 only (proofs, Lean 4.34.0 verdict, 101 witnessed mutants):
NODE=0 FAULTS=0 DEPTH=0 test/bend/run.sh

# Full 6-step verification (including Rust node differential, 21 fault hooks, and exhaustive depth 2):
test/bend/run.sh

# Deeper sharded exhaustive run (depth 4 across 6 parallel shards):
DEPTH=4 SHARDS=6 test/bend/run.sh
```
