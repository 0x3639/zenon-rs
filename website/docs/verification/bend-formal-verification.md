---
id: bend-formal-verification
title: Bend 2.0.40 + Lean Verification
sidebar_position: 2
---

# Formal Verification with Bend 2.0.40 & Lean 4.34.0

`test/bend/` contains formal **Bend 2.0.40** models, machine-checked laws (`LAWS.bend`), proofs (`PROOF.bend`), mutant witnesses (`witness.bend`), trace printers, and the 6-step differential verification pipeline (`test/bend/run.sh`). The per-law documentation is in `docs/BEND_LAWS.md`.

## Eleven Verified Protocol Suites

The two upstream `go-zenon` suites (`ledger`, `escrow`, byte-identical to upstream) and the two `go-zenon/dev` suites (`plasma`, `rewards`) are joined by seven suites added during the v2 re-architecture, each covering the subsystem rebuilt in that phase:

| Rule Suite | Directory | Laws | Witnessed Mutants | Overlay Faults | Core Invariants |
|---|---|---:|---:|---:|---|
| **1. Ledger** | `test/bend/ledger/` | `20` | `16` | `3` | Value conservation, overspend refusal, receive-once, addressee & confirmation rules, monotonic heights |
| **2. Escrow** | `test/bend/escrow/` | `33` | `17` | `10` | HTLC/PTLC/Stake/Fusion payout-once, pre/post-DP stake cancel, expiry windows, exact failed-call refunds |
| **3. Plasma** | `test/bend/plasma/` | `54` | `37` | `4` | Fusion conservation & fixed expiry, zero-plasma refusal, `content_selector` per-address skip, PR `#346` PoW monotonicity, Euclidean `nextResourcePrice`, `DynamicPlasmaSpork` height gates |
| **4. Rewards** | `test/bend/rewards/` | `53` | `31` | `6` | Delegation weight conservation, epoch snapshots, `EpochRewardTermsSpork` protection, Sentinel strict `> 90%` uptime, multi-epoch settlement caps, claim-once `Collect` |
| **5. Arith & ABI** | `test/bend/arith_abi/` | `18` | `12` | `4` | `floor_div` (`Div`) vs `trunc_div` (`Quo`), modular wraparound, Bech32 `convert_bits`, dynamic-array aliasing guard, PR `#339` canonical repack |
| **6. Storage & Overlay** | `test/bend/storage_overlay/` | `24` | `16` | `5` | `FlatOverlay` exactness, order-independent `ChangesHash` patches, Stage-5 flusher and rollback inverse, `HotStateCache` `commit_tx_id` coherence, `ChainCache` empty-value shadowing |
| **7. Pool & Recency** | `test/bend/pool_recency/` | `21` | `30` | `3` | `AccountPool` same-height replacement & spend-once, atomic contract-receive batches, acknowledgement recency, IBD fast-path equivalence |
| **8. Elections & Index** | `test/bend/elections_index/` | `22` | `17` | `4` | `DelegationIndex` equals a full scan, deterministic election algorithm, `Points` `EndHash` continuity, finality watermark clamping |
| **9. Bridge & Swap** | `test/bend/bridge_swap/` | `22` | `15` | `2` | Guardian and administrator majorities, halt/unhalt/emergency, PR `#347` TSS key gating, wrap/unwrap/redeem conservation, Swap decay & single claim |
| **10. Sync & Reorg** | `test/bend/sync_reorg/` | `24` | `49` | `4` | Pre-verifier error precedence, Stage-4b `ChangesHash` barriers and rewind, non-poisoning failures, reorg depth cap, request budget (pacing, debt limit, refusal), relayed momentums, momentums ahead of the clock |
| **11. Selector & RPC** | `test/bend/selector_rpc/` | `16` | `10` | `3` | `ContentSelector` ordering, tie-breaks and all 5 consensus budgets, JSON-RPC `1000`-element batch cap and `25,000,000`-byte response budget |
| **Total** | **11 suites** | **307** | **250** | **48** | Zero `@unsafe`, zero `?TODO`, 100% witnessed mutant catch rate; every suite prints `ALL PROOFS CHECK` under `--verdict` |

## Six-Step Verification Pipeline (`test/bend/run.sh`)

| Step | Stage | Pass Condition |
|---:|---|---|
| **0** | Version pin | Exact `bend 2.0.40` match (native or Docker) |
| **1** | Proofs | `bend <rule>/PROOF.bend --check-only` prints `ALL PROOFS CHECK` |
| **2** | Lean Kernel | `bend <rule>/PROOF.bend --verdict` (Bend's Lean 4.34.0 kernel, in the pinned container) prints `ALL PROOFS CHECK` |
| **3** | Mutants | All `250 / 250` mutants fail the proofs AND their witness evaluates `True` on the model and `False` on the mutant |
| **4** | Node Differential | `cargo test -p zenon-node --test bend_laws` (10 model-vs-node scenarios) matches the Bend models, and all 13 layer-local Bend trace runners pass (`bend_arith_abi` in `zenon-common` and `zenon-abi`, `bend_storage_overlay`, `bend_plasma_dp`, `bend_pool_recency`, `bend_elections_index`, `bend_ledger`, `bend_escrow`, `bend_rewards`, `bend_bridge_swap`, `bend_sync_reorg`, and `bend_selector_rpc` in `zenon-pillar` and `zenon-node`) |
| **5** | Overlay Faults | Each of the **48** deliberate faults is written into a throw-away hardlinked mirror of the workspace and must make its Bend comparison test fail with the pinned evidence |
| **6** | Exhaustive Traces | Sharded exhaustive short-sequence equivalence across every action alphabet |

### How Step 5 Injects Faults

There is no fault-injection code in the crates: the `bend-faults` Cargo feature, `crates/zenon-vm/src/bend_faults.rs` and the `ZENON_BEND_FAULT` variable were removed in Phase 8. Instead `test/bend/node_faults.py`:

1. Records the SHA-256 of every file in the working tree and materializes a hardlinked mirror at `test/bend/.scratch/overlay-ws/`, building into `CARGO_TARGET_DIR=test/bend/.scratch/target-faults/`.
2. For each fault, deletes the mirror's copy of the target file first and writes the mutated text as a brand-new file (never through a hardlink), with its mtime bumped `2 s` ahead so Cargo rebuilds it.
3. Runs the single target test. The mutated code appends `bend-fault-armed: <name>` to `$ZENON_OVERLAY_ARMED_FILE` when the faulty path runs; a fault counts as caught only when that marker fired, exactly one test ran, and it failed with the pinned evidence.
4. Restores the mirror file the same hardlink-safe way and checks that the working-tree SHA-256 snapshot is unchanged after every fault.

`python3 test/bend/node_faults.py --list` prints the catalog, and `--check` validates it against the working tree without building.

:::info Zero Production Footprint
Nothing in `test/bend/` is compiled into `znnd` or `libznn`, and `crates/**` contain no fault hooks. Faults only ever exist in the transient mirror under `test/bend/.scratch/`.
:::

## Running Locally

```bash
# Steps 1–3 only (proofs, Lean 4.34.0 verdict, 250 witnessed mutants):
NODE=0 FAULTS=0 DEPTH=0 test/bend/run.sh

# Full 6-step verification (node differential, 48 overlay faults, exhaustive depth 2):
test/bend/run.sh

# Deeper sharded exhaustive run (depth 4 across 6 parallel shards; note that
# exhaustive_rewards hits a known model-side snapshot gap at depth >= 3 — see docs/BEND_LAWS.md)
DEPTH=4 SHARDS=6 test/bend/run.sh
```
