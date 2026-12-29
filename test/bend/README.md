# Bend Formal Verification Suite (`zenon-rs`)

Formal protocol models, machine-checked laws, Lean-verified kernel proofs (`--verdict`), witness-backed mutation tests, and the Rust node differential verification runner for `zenon-rs` (porting `go-zenon/dev`).

Read [docs/BEND_LAWS.md](../../docs/BEND_LAWS.md) first for the full specification of all eleven verified rule suites (`307` laws, `250` witnessed mutants), the layer-local live Bend trace parity tests (`zenon-common`/`zenon-abi` `bend_arith_abi`, `zenon-store` `bend_storage_overlay`, `zenon-chain` `bend_pool_recency`, `zenon-consensus` `bend_elections_index`, `zenon-vm` `bend_ledger`/`bend_escrow`/`bend_rewards`/`bend_bridge_swap`, `zenon-protocol` `bend_sync_reorg`, `zenon-pillar`/`zenon-node` `bend_selector_rpc`), the pure-Rust `plasma`-law property suite (`zenon-pow` `bend_plasma_dp`), the Rust `bend_laws` harness contract, and the `48` transient source-overlay node faults of Step 5.

## Quick start

```sh
# Fast formal verification of all 11 suites (steps 1–3: 307 laws, Lean 4.34.0 --verdict, 250 witnessed mutants)
NODE=0 FAULTS=0 DEPTH=0 test/bend/run.sh

# Layer-local live Bend trace parity tests (all 11 suites; also run by step 4)
cargo test --locked -p zenon-common --test bend_arith_abi
cargo test --locked -p zenon-abi --test bend_arith_abi
cargo test --locked -p zenon-store --test bend_storage_overlay
cargo test --locked -p zenon-chain --test bend_pool_recency
cargo test --locked -p zenon-consensus --test bend_elections_index
cargo test --locked -p zenon-vm --test bend_ledger --test bend_escrow --test bend_rewards --test bend_bridge_swap
cargo test --locked -p zenon-protocol --test bend_sync_reorg
cargo test --locked -p zenon-pillar --test bend_selector_rpc
cargo test --locked -p zenon-node --test bend_selector_rpc

# Pure-Rust property suite verifying Suite 3 (plasma) Pow.*/Dp.* laws directly (no Bend binary needed)
cargo test --locked -p zenon-pow --test bend_plasma_dp

# Force Docker execution for Bend 2.0.40 (steps 1–3)
BEND_MODE=docker NODE=0 FAULTS=0 DEPTH=0 test/bend/run.sh

# Full 6-step run: bend_laws + layer-local runners (step 4) and the 48 source-overlay faults (step 5)
test/bend/run.sh
BEND_MODE=native VERDICT=0 DEPTH=0 test/bend/run.sh

# Step 5 alone: validate the fault catalog without building, list it, or run it
python3 test/bend/node_faults.py --check
python3 test/bend/node_faults.py --list
python3 test/bend/node_faults.py --run test/bend/.scratch/out
```

## Directory layout

| Path | What it is |
|---|---|
| `ledger/` | Rule 1 — Ledger double-spend & value conservation (20 laws, 16 witnessed mutants; byte-identical to upstream) |
| `escrow/` | Rule 2 — Contract escrow & lock payouts: HTLC, PTLC, Stake (pre/post `DynamicPlasmaSpork`), Fusion, refunds (33 laws, 17 witnessed mutants; byte-identical to upstream) |
| `plasma/` | Rule 3 — Fusion conservation/min/unit/fixed-expiry/per-account caps, pending-pool `Tick` selection with per-address skip (`content_selector.go:325-335`) vs stateless `Confirm`, `MaxBasePlasmaInMomentum`, PR #346 unsigned PoW target monotonicity + legacy replay, exact Euclidean Dynamic Plasma pricing (`Div` vs `Quo`), `DynamicPlasmaSpork` height gating (54 laws, 37 witnessed mutants, plus shared Euclidean division library `arith.bend`) |
| `rewards/` | Rule 4 — Dynamic delegation weight conservation (`<= total ZNN`), re-delegation replacement, per-epoch delegation snapshots, `<= 100` percentage validation & `EpochRewardTermsSpork`, Pillar `produced/expected` scaling, wired Sentinel strict `> 90%` uptime, multi-epoch settlement loops (no-op when not due + spork cap), per-contract isolated `Deposits` & claim-once `Collect{role, account}` (53 laws, 31 witnessed mutants) |
| `arith_abi/` | Rule 5 — Signed Euclidean `floor_div` (`Div`) vs `trunc_div` (`Quo`) & `Dp.next_price`, modular wraparound (`low_u64`/`abi.U256`) & PR #346 legacy PoW boundary, Bech32 `convert_bits(5, 8, pad=true)` conservation & 20B/10B payload bounds, ABI Issue #269 dynamic-array aliasing guard, PR #339 canonical ABI repack & trailing-bytes precedence (18 laws, 12 witnessed mutants, Lean 4.34.0 `--verdict`, `trace.bend` driven by `crates/zenon-common/tests/bend_arith_abi.rs` & `crates/zenon-abi/tests/bend_arith_abi.rs`) |
| `storage_overlay/` | Rule 6 — `FlatOverlay` `save`/`reset`/`done` & untouched (`None`) vs tombstone (`Deleted`) exactness, lexicographic `ChangesHash`/`Patch` order-independence, Stage-5 `BatchCommitter` read hierarchy & `rb_patch` left-inverse across native deletes, C1 `HotStateCache` `committed_tx_id == T` coherence & all-shard monotonic bumps, `ChainCache` 3-state `[0x01]` empty-value shadow & baseline-preserving prune (24 laws, 16 witnessed mutants, Lean 4.34.0 `--verdict`, `trace.bend` driven by `crates/zenon-store/tests/bend_storage_overlay.rs`) |
| `pool_recency/` | Rule 7 — `AccountPool` same-height `<` hash replacement (`Batch.head` vs `Batch.first`) & spend-once conservation, atomic `ContractReceive` + descendant batch insert/pop/rebase, repeats of a pending block (`Batches.find_match_by_height`: a no-op if forced, else refused unless it corrects a contract receive's plasma), an embedded contract's block with a `ChangesHash` which no price replaces, & `force_add` keep-later semantics, `AcknowledgementRequirement` height-1 rule, embedded exemption, canonical hash check, per-spork cache-active freshness (delayed activation & height-1 cache rule `ack_h > 1`, no `max_age`), per-account prefix-cut filter, and `uncommitted_count == 0` IBD fast-path equivalence & non-allocating `StableAccountView` (21 laws, 30 witnessed mutants, Lean 4.34.0 `--verdict`, `trace.bend` driven by `crates/zenon-chain/tests/bend_pool_recency.rs`) |
| `elections_index/` | Rule 8 — Incremental `DelegationIndex` vs brute-force `ComputePillarDelegations` full-state equivalence (revoked pillar exclusion, redelegation weight conservation, undelegation removal, delegator-scoped non-backer ZNN isolation, same-momentum `patch_znn` order-independence, multi-momentum reverse-order `UndoFrame` reorg unwind), `SortPDByWeight` descending-weight/ascending-name ordering, empty-delegation `ErrNoActivePillars`, `GoRandV1.Perm` inside-out Fisher-Yates `i = 0` tap & bijection, `filter_by_weight` partition, `select_producers` exact slot count, universal sort-invariance across all group sizes & small-group per-round PRNG re-seed periodicity (`election_algorithm.go:105,113`), full-set zero-duplicate uniqueness, `Point.left_append` & `PointsCache.resolve` `EndHash` continuity (B11 `#6`), `PointsImpl::delete_momentum` strict cursor rewind & range invalidation (`RS-26`), 0-loop `(epoch, proof_hash)` canonical-gated `ElectionManager::epoch_proof_cache`, and `FinalityWatermark` monotonic clamping preserving Go's exact `> 30` reorg cap at default `0` (22 laws, 17 witnessed mutants, Lean 4.34.0 `--verdict`, `trace.bend` driven by `crates/zenon-consensus/tests/bend_elections_index.rs`) |
| `bridge_swap/` | Rule 9 — Bridge & Swap embedded contracts: `NominateGuardians` pre/post `DynamicPlasmaSpork` bounds & uniqueness, `ProposeAdministrator` emergency & guardian gates + pre-DP `uint8(len/2)` truncation vs post-DP exact `len/2` strict majority & vote reset, two-step `TimeChallenge` strict `>` delay & reset, `Halt` admin vs TSS `tss_nonce` bump, `Unhalt` strict `>` post-unhalt cooldown, `Emergency` security gate & zeroing, `CanPerformAction` 4-gate readiness, PR #347 `ChangeTssECDSAPubKey` on-curve send vs unconditional receive + post-DP 65B `LeftPad32` vs pre-DP minimal coords + admin soft-delay vs non-admin `allowKeyGen` + dual sigs + nonce bump, post-DP `CheckSignatureStringLength <= 88`, `WrapToken` fee conservation & `Owned` burn vs non-`Owned` lock, `UnwrapToken` unique `(txHash, logIndex)`, permanent `RevokeUnwrapRequest`, `Redeem` claim-once + current-pair `>= RedeemDelay` + non-`Owned` balance conservation, and `Swap` exact `+1` decay schedule (`offset=90, tick=30, step=10%`), address-bound signature & zero-amount rule, in-place `(0,0)` zeroing claim-once, and zero-descendant decay-to-zero claiming (22 laws, 15 witnessed mutants, Lean 4.34.0 `--verdict`, `trace.bend` driven by `crates/zenon-vm/tests/bend_bridge_swap.rs`) |
| `sync_reorg/` | Rule 10 — Phase 6 multi-core sync pipeline, Stage-2 parallel pre-verification vs serial sentinel error precedence (`MomentumStatic` & `AccountBlock` under `PreverifiedFlags`, PR #339 trailing-bytes & PR #350 empty-sig/zero-hash ordering), Stage-4b off-thread `ChangesHash` verification equivalence (`stage4b_changes_hash_matches_serial`, strict `< j` lower-height barrier, within-height wait before post-`changesHash` `PostProducerInvalid`, `>= i` `B_staging` + in-RAM index unwind, C3 split poisoning disposition with explicit alternate-valid-signature anti-poisoning on `Content.len() > 0` vs `Content.is_empty()` `MChangesHashInvalid`), `UncommittedBodyError` anti-poisoning & `VmRunPanic` non-quarantine, TTL expiry (`!now.Before(until)`), strict `>` 30-block reorg cap & strictly longer side-chain admission, mid-batch restore vs longer-prefix retention (`committed > removed_len`), non-blocking `ImportDeferred` prefix commit, and the per-peer lookup token bucket of go-zenon-v1 `budget.go` (`8x` DB-miss cost, waits up to 4 s, bounded debt, refused requests charged), momentums that a peer merely passed on (nobody answers for them, they advertise their parent only, and are sought only if the node was left without them) and momentums ahead of the clock (held against nobody if the elected producer signed them) (24 laws, 49 witnessed mutants, Lean 4.34.0 `--verdict`, `trace.bend` driven by `crates/zenon-protocol/tests/bend_sync_reorg.rs`) |
| `selector_rpc/` | Rule 11 — `ContentSelector` ordering, all 5 consensus budgets, atomic contract-receive + descendant batches, `skippedAddresses` contiguity, `>` vs `<` hash tie-break polarity, and the Go JSON-RPC 2.0 batch caps (`1000` elements, `25_000_000`-byte response budget) (16 laws, 10 witnessed mutants, Lean 4.34.0 `--verdict`, `trace.bend` driven by `crates/zenon-pillar/tests/bend_selector_rpc.rs` & `crates/zenon-node/tests/bend_selector_rpc.rs`) |
| `run.sh` | 6-step verification runner asserting exact `bend 2.0.40` version equality in both native (`BEND_MODE=native`) and Docker (`BEND_MODE=docker`) modes as well as inside Step 2's pinned Lean 4.34.0 `--verdict` environment, compiled `zenon-node` `bend_laws` execution with `--show-output` plus all 13 layer-local runners (step 4), and the source-overlay faults (step 5) |
| `mutants.py` | 250 deliberate faults across all 11 Bend models, judged against both proof failure and witness flip (`True` -> `False`) |
| `node_faults.py` | 48 deliberate Rust faults across all 11 suites as transient source-overlay mutations (no hooks in `crates/**`): written into the hardlinked mirror `.scratch/overlay-ws/` (unlink + fresh file + `+2 s` mtime bump, never through a hardlink; builds in `.scratch/target-faults/`), each armed via `$ZENON_OVERLAY_ARMED_FILE`, verified against the exact pinned `bend-diff:` tuple / assertion text, with a clean-mirror baseline and a working-tree SHA-256 check after every fault |
| `Dockerfile`, `Dockerfile.verdict` | Reproducible Bend 2.0.40 and Lean 4.34.0 `--verdict` containers |
| `plus.py` | Helper to mark all parameters of a Bend file reusable (`+`) |
