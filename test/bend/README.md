# Bend Formal Verification Suite (`zenon-rs`)

Formal protocol models, machine-checked laws, Lean-verified kernel proofs (`--verdict`), witness-backed mutation tests, and the Rust node differential verification runner for `zenon-rs` (porting `go-zenon/dev`).

Read [docs/BEND_LAWS.md](../../docs/BEND_LAWS.md) first for the full specification of all four rule suites and the Rust `bend_laws` harness contract.

## Quick start

```sh
# Fast formal verification of all 4 suites (steps 1–3: proofs, Lean 4.34.0 --verdict, 101 witnessed mutants)
NODE=0 FAULTS=0 DEPTH=0 test/bend/run.sh

# Force Docker execution for Bend 2.0.40 (steps 1–3)
BEND_MODE=docker NODE=0 FAULTS=0 DEPTH=0 test/bend/run.sh

# Full 6-step run once crates/zenon-node/tests/bend_laws.rs is implemented
test/bend/run.sh
```

## Directory layout

| Path | What it is |
|---|---|
| `ledger/` | Rule 1 — Ledger double-spend & value conservation (20 laws, 16 witnessed mutants; byte-identical to upstream) |
| `escrow/` | Rule 2 — Contract escrow & lock payouts: HTLC, PTLC, Stake (pre/post `DynamicPlasmaSpork`), Fusion, refunds (33 laws, 17 witnessed mutants; byte-identical to upstream) |
| `plasma/` | Rule 3 — Fusion conservation/min/unit/fixed-expiry/per-account caps, pending-pool `Tick` selection with per-address skip (`content_selector.go:325-335`) vs stateless `Confirm`, `MaxBasePlasmaInMomentum`, PR #346 unsigned PoW target monotonicity + legacy replay, exact Euclidean Dynamic Plasma pricing (`Div` vs `Quo`), `DynamicPlasmaSpork` height gating (54 laws, 37 witnessed mutants, plus shared Euclidean division library `arith.bend`) |
| `rewards/` | Rule 4 — Dynamic delegation weight conservation (`<= total ZNN`), re-delegation replacement, per-epoch delegation snapshots, `<= 100` percentage validation & `EpochRewardTermsSpork`, Pillar `produced/expected` scaling, wired Sentinel strict `> 90%` uptime, multi-epoch settlement loops (no-op when not due + spork cap), per-contract isolated `Deposits` & claim-once `Collect{role, account}` (53 laws, 31 witnessed mutants) |
| `run.sh` | 6-step verification runner asserting exact `bend 2.0.40` version equality in both native (`BEND_MODE=native`) and Docker (`BEND_MODE=docker`) modes as well as inside Step 2's pinned Lean 4.34.0 `--verdict` environment, and compiled `zenon-node` `bend_laws` execution with `--show-output` |
| `mutants.py` | 101 deliberate faults across all 4 Bend models, judged against both proof failure and witness flip (`True` -> `False`) |
| `node_faults.py` | 21 deliberate fault hooks in `zenon-vm` (compiled only under `--features bend-faults`, armed via `ZENON_BEND_FAULT=<name>`), with exact `(scenario, node, model, check_re)` verification and default-build feature isolation pre-check across all 21 faults |
| `Dockerfile`, `Dockerfile.verdict` | Reproducible Bend 2.0.40 and Lean 4.34.0 `--verdict` containers |
| `plus.py` | Helper to mark all parameters of a Bend file reusable (`+`) |
