# Bend Laws: Formal Verification for `zenon-rs`

`test/bend/` contains formal Bend 2.0.40 models, machine-checked laws (`LAWS.bend`), proofs (`PROOF.bend`), mutant witnesses (`witness.bend`), trace printers (`trace.bend`), and the differential verification runner (`run.sh`) for `zenon-rs`. The first models follow `go-zenon/dev` commit `175f30560fa7347880f0c98cabb1ad27ba849f06`, whose files they name; the reference is now `go-zenon-v1`. Where it behaves differently, the laws were changed to what it does: 3 and 10(b) of `pool_recency`, 16 of `selector_rpc`, 11 and 18 of `sync_reorg`, whose laws 20 to 24 are new.

All eleven protocol rule suites of the v2 plan are verified (11 suites / 307 laws / 250 mutants; see [`docs/ARCHITECTURE_UPGRADE_PLAN.md`](ARCHITECTURE_UPGRADE_PLAN.md) §8.2) — the two original `go-zenon` suites (`ledger`, `escrow`, byte-identical to upstream), two `go-zenon/dev` suites (`plasma`, `rewards`), v2 Phase-0 suite `arith_abi`, v2 Phase-1 suite `storage_overlay`, v2 Phase-2 suite `pool_recency`, v2 Phase-3 suite `elections_index`, v2 Phase-5 suite `bridge_swap`, v2 Phase-6 suite `sync_reorg`, and v2 Phase-7 suite `selector_rpc`:

| Rule | Directory | Laws | Witnessed Mutants | Kernel (`--verdict`) | Core Protocol Invariants |
|---|---|---|---|---|---|
| 1. Ledger | `test/bend/ledger/` | 20 | 16 | `ALL PROOFS CHECK` | No value created, overspend refused, receive-once, addressee & confirmation checks, monotonic account heights |
| 2. Escrow | `test/bend/escrow/` | 33 | 17 | `ALL PROOFS CHECK` | HTLC/PTLC/Stake/Fusion payout-once, pre/post-`DynamicPlasmaSpork` stake cancel, expiry windows, exact failed-call refunds |
| 3. Plasma | `test/bend/plasma/` | 54 | 37 | `ALL PROOFS CHECK` | Fusion conservation & fixed expiry (`height + fuse_expiry`), min/unit/per-account fusion caps, zero-plasma & zero-base refusal on both `Submit` & stateless `Confirm`, pending-pool `Tick` selection with per-address skip (`content_selector.go:325-335`) releasing `used` ONLY for confirmed blocks, `MaxBasePlasmaInMomentum`, PR #346 unsigned PoW target monotonicity + pre-spork legacy replay, exact Euclidean `nextResourcePrice` (`Div` vs `Quo` floor step-down, congestion monotonicity), `DynamicPlasmaSpork` height gating (height-1 guard, delay, irreversibility) |
| 4. Rewards | `test/bend/rewards/` | 53 | 31 | `ALL PROOFS CHECK` | Dynamic delegation weight conservation (`<= total ZNN`, no ZNN lock), re-delegation replacement, per-epoch delegation snapshots (`AdvanceEpoch` -> `SettlePillar`), `<= 100` percentage validation & `EpochRewardTermsSpork` split protection, Pillar `produced/expected` delegation scaling, post-revocation/pre-revoked/ineligible zero reward & wired Sentinel strict `> 90%` uptime, exact two-pool Pillar split, multi-epoch settlement loops (no-op when `due == 0`, `DynamicPlasmaSpork`-gated `max_ep_per_call` cap), per-contract isolated `Deposits` & claim-once `Collect{role, account}` |
| 5. Arith & ABI | `test/bend/arith_abi/` | 18 | 12 | `ALL PROOFS CHECK` | Signed Euclidean `floor_div` (`Div`) vs `trunc_div` (`Quo`) & `Dp.next_price` step-down boundary, modular wraparound (`low_u64` / `abi.U256`) & PR #346 legacy PoW signed-int64 wrap boundary, Bech32 `convert_bits(5, 8, pad=true)` bit conservation & exact 20B/10B payload lengths, Issue #269 cumulative dynamic-array aliasing DoS guard, PR #339 canonical ABI repack & trailing-bytes error precedence |
| 6. Storage & Overlay | `test/bend/storage_overlay/` | 24 | 16 | `ALL PROOFS CHECK` | `FlatOverlay` `save`/`reset`/`done` & untouched (`None`) vs tombstone (`Some(Deleted)`) exactness, lexicographic `ChangesHash`/`Patch` order-independence, Stage-5 `BatchCommitter` (`FlatOverlay -> B_staging -> B_frozen -> base`) & `rb_patch` left-inverse across native physical deletes, C1 `HotStateCache` `committed_tx_id == T` prefetcher/reader coherence & monotonic all-shard bumps, `ChainCache` 3-state `[0x01]` empty-value shadow & baseline-preserving prune |
| 7. Pool & Recency | `test/bend/pool_recency/` | 21 | 30 | `ALL PROOFS CHECK` | `AccountPool` same-height `<` hash replacement (`Batch.head`) & spend-once balance conservation, `force_add` keep-later pending preservation (`account_pool.go:347-470`) & Go-exact whole-record duplicate no-op of `force_add` (`frontier.ByHeight` + `AccountBlock.EqualBytes()`), a repeat refused without force except for the contract receive that corrects forged plasma, an embedded contract's block with a `ChangesHash` which no price replaces, explicit `batch_id` atomic `ContractReceive` + descendant batch insert/pop/rebase with documented intentional non-consensus atomic-batch boundary hardening (`docs/BUG_CATALOG.md` `RS-25`), `AcknowledgementRequirement` canonical-hash & per-spork cache-active freshness (incl. delayed activation, `ack_h >= 2` height-1 cache rule, NO fixed age bound) + prefix-cut filter, `uncommitted_count == 0` IBD fast-path observational equivalence & zero-alloc `StableAccountView` reads |
| 8. Elections & Index | `test/bend/elections_index/` | 22 | 17 | `ALL PROOFS CHECK` | Master equivalence theorem `delegation_index_matches_full_scan` (register/revoke, delegate/re-delegate/undelegate, delegating vs non-delegating ZNN changes, same-momentum multi-ops & bounded reorg unwind), `ElectionAlgorithm` deterministic weight sort & tie-breaking + top-30/reserve split + small-group `group_a` sort & per-round re-seed (`election_algorithm.go:105,113`) + `GoRandV1` `Perm(n)` `i=0` tap & producer uniqueness, `Points` strict B11 `#6` `EndHash` continuity + `RS-26` `PointsImpl::delete_momentum` invalidation + 0-loop `ElectionManager::epoch_proof_cache` canonical-branch gating, `FinalityWatermark` clamping (`finalized_height == 0` preserves exact Go `30`-deep cap, nonzero clamps strictly & advances monotonically) |
| 9. Bridge & Swap | `test/bend/bridge_swap/` | 22 | 15 | `ALL PROOFS CHECK` | Guardian nomination (`5..=30` & uniqueness post-DP), `ProposeAdministrator` strict majority (`uint8(len/2)` pre-DP wraparound vs exact post-DP `votes > len/2`), `TimeChallenge` (`now > start + delay`), `Halt` (admin vs TSS-signed `tss_nonce += 1`), `Unhalt` cooldown, `Emergency` reset, `CanPerformAction` 4-gate readiness, PR #347 `ChangeTssECDSAPubKey` off-curve & `LeftPad32` spork gating + 88B signature-string cap, `WrapToken` fee/burn/lock conservation, `UnwrapToken` unique `(tx_hash, log_index)`, permanent `RevokeUnwrapRequest`, `Redeem` claim-once & balance conservation, `Swap` `apply_decay` `(epoch - 90 + 1) / 30` schedule & `RetrieveAssets` single-claim zeroing |
| 10. Sync & Reorg | `test/bend/sync_reorg/` | 24 | 49 | `ALL PROOFS CHECK` | Stage-2 `PreverifiedFlags` exact Go sentinel error precedence (`MomentumStatic` PR #350 + `AccountBlock` PR #339), Stage-4b `ChangesHash` strict `< j` lower-height barrier & within-height wait-before-post-hash precedence + exact `>= i` rewind/index unwind + C3 split anti-poisoning (`AccountBlock` & non-empty `Momentum.ChangesHash` -> non-poisoning `UncommittedBody` incl. alternate-valid-signature law; empty `Momentum.ChangesHash` -> poisoning `MChangesHashInvalid`; a verdict on the header -> poisoning; a wrong hash, signature or producer -> the peer is quarantined and the hash not remembered), who is quarantined and what is remembered for every kind of import failure as go-zenon-v1 `reorg.go` decides it (an account-block that panics the VM quarantines the peer and poisons nothing), `!now.Before(until)` TTL expiry, strict `>` 30-block reorg cap & `ImportDeferred` non-blocking prefix `0..i` commit, and the `RequestBudget` of go-zenon-v1 `budget.go`: a DB miss costs `8x` a hit, a request waits up to 4 s for its tokens or else is served on debt, it is refused only where the balance would fall below `-max_debt` (or no refill can ever cover it), and a refused request is charged as well. Momentums that a peer merely passed on (go-zenon-v1 PR #239): nobody answers for them, they show that the peer holds the parent only, and a session goes for one only if the node was left without it. A momentum ahead of the local clock is held against its server only if the producer elected for its slot did not sign it |
| 11. Selector & RPC | `test/bend/selector_rpc/` | 16 | 10 | `ALL PROOFS CHECK` | `ContentSelector` ordering (contract groups first, whole, first-seen; user groups k-way merged by Dynamic Plasma price with the cross-address exact-price tie broken by the LARGER hash vs `AccountPool` same-height replacement by the strictly SMALLER hash), all 5 consensus budgets (RLP wire bytes from the worst-case header, protobuf content bytes, `MaxBasePlasmaInMomentum`, `MaxContractBlocksInMomentum`, `ValidPrice`), atomic contract-receive + descendant batches (dangling `ContractSend` never committed; over-cap batch dropped whole and poisoned), `skippedAddresses` per-address contiguity, JSON-RPC 2.0 `1000`-element batch cap (whole batch `-32600`, nothing executed) and `25_000_000`-byte response budget (strict `>`; crossing call executed but answered `-32003`; everything later `-32003` unexecuted; later notifications dropped; every non-notification answered once) |
| **Total** | **11 suites** | **307** | **250** | **11 / 11 verified** | Zero `@unsafe`, zero `?TODO`, 100% witnessed mutant catch rate |

Nothing in `test/bend/` is compiled into production `znnd` or `libznn` binaries, and since Phase 8 no crate carries fault-injection code at all: the `bend-faults` Cargo feature and `crates/zenon-vm/src/bend_faults.rs` were deleted, so `crates/**` contain `0` fault hooks (`grep -rn "bend-faults\|bend_faults\|BEND_FAULTS" crates/` is empty and CI enforces it). The `48` node faults of Step 5 exist only as transient source-overlay mutations in `test/bend/node_faults.py`, written into a throw-away hardlinked mirror of the workspace (see [§4](#4-step-5-transient-source-overlay-faults-48-faults-11-suites)).

---

## Prerequisites

| Tool | Notes |
|---|---|
| Bend 2.0.40 | Either native (`${BEND_HOME:-$HOME/.bend}/bin/bend`, fast mode) or containerized via `test/bend/Dockerfile` (SHA-256 pinned release archive). `run.sh` asserts exact `bend $BEND_VERSION` (`bend 2.0.40`) equality in Step 0 (for Steps 1 & 3, native or Docker) AND inside the Step 2 verdict environment (`$VIMAGE` or host-Lean mode) when `VERDICT!=0`, exiting 1 immediately on mismatch. |
| Docker | Used for `BEND_MODE=docker` and for Step 2 (`--verdict` with Lean 4.34.0 via `test/bend/Dockerfile.verdict`) |
| Python 3.9+ | Standard library only (`mutants.py`, `node_faults.py`, `plus.py`) |
| Rust / Cargo | Required for Steps 4–6 (`cargo test --package zenon-node --test bend_laws`) |

---

## Running `test/bend/run.sh`

```sh
# Steps 1–3 only (formal proofs, Lean 4.34.0 --verdict, all 250 witnessed mutants) using native Bend when present:
NODE=0 FAULTS=0 DEPTH=0 test/bend/run.sh

# Force containerized Bend 2.0.40 for steps 1–3:
BEND_MODE=docker NODE=0 FAULTS=0 DEPTH=0 test/bend/run.sh

# Single rule check:
RULES=storage_overlay NODE=0 FAULTS=0 DEPTH=0 test/bend/run.sh

# Layer-local Rust differential trace parity & law tests (Suites 1–11):
cargo test --locked -p zenon-common --test bend_arith_abi
cargo test --locked -p zenon-abi --test bend_arith_abi
cargo test --locked -p zenon-store --test bend_storage_overlay
cargo test --locked -p zenon-pow --test bend_plasma_dp
cargo test --locked -p zenon-chain --test bend_pool_recency
cargo test --locked -p zenon-consensus --test bend_elections_index
cargo test --locked -p zenon-vm --test bend_ledger
cargo test --locked -p zenon-vm --test bend_escrow
cargo test --locked -p zenon-vm --test bend_rewards
cargo test --locked -p zenon-vm --test bend_bridge_swap
cargo test --locked -p zenon-protocol --test bend_sync_reorg
cargo test --locked -p zenon-pillar --test bend_selector_rpc
cargo test --locked -p zenon-node --test bend_selector_rpc

# Fast check skipping Lean kernel re-verification:
VERDICT=0 NODE=0 FAULTS=0 DEPTH=0 test/bend/run.sh

# Full 6-step pipeline (Steps 1–6, incl. crates/zenon-node/tests/bend_laws.rs, the 13 layer-local
# runners and all 48 transient source-overlay faults):
test/bend/run.sh
BEND_MODE=native VERDICT=0 DEPTH=0 test/bend/run.sh   # Steps 1, 3, 4, 5 with native Bend
DEPTH=4 SHARDS=6 test/bend/run.sh

# Step 5 on its own (all 48 faults, or the named ones), and the catalog check CI runs without building:
python3 test/bend/node_faults.py --check
python3 test/bend/node_faults.py --list
python3 test/bend/node_faults.py --run test/bend/.scratch/out [fault-name ...]
```

### Environment Variables

| Variable | Default | Meaning |
|---|---|---|
| `BEND_VERSION` | `2.0.40` | Pinned Bend version; `run.sh` fails immediately if `bend version` does not equal `bend $BEND_VERSION` (checked for Steps 1 & 3 and again inside Step 2's verdict environment) |
| `BEND_MODE` | `auto` | `auto` (uses native `${BEND_HOME:-$HOME/.bend}/bin/bend` if executable, else Docker), `native`, or `docker` |
| `BEND_BIN` | `${BEND_HOME:-$HOME/.bend}/bin/bend` | Path to native Bend 2.0.40 binary |
| `BEND_IMAGE` | `go-zenon-bend:2.0.40` (if cached) or `zenon-rs-bend:2.0.40` | Docker image containing Bend 2.0.40 |
| `BEND_VERDICT_IMAGE` | `$BEND_IMAGE-verdict` | Docker image adding pinned Lean 4.34.0 for `bend --verdict` |
| `BEND_VERDICT_ALLOW_HOST_LEAN` | `0` | Set to `1` to permit native `lean` in Step 2 only when host `lean --version` matches `4.34.0`; otherwise Step 2 always uses `$BEND_VERDICT_IMAGE` |
| `RULES` | `ledger escrow plasma rewards arith_abi storage_overlay pool_recency elections_index bridge_swap sync_reorg selector_rpc` | Rule directories run in Steps 1–3 |
| `VERDICT` | `1` | `0` skips Step 2 (Lean BendTT kernel recheck) |
| `NODE` | `1` | `0` skips Step 4 (`zenon-node` differential comparison) |
| `FAULTS` | `1` | `0` skips Step 5 (`node_faults.py` transient source-overlay faults) |
| `DEPTH` | `2` | Sequence length for Step 6 (`0` skips Step 6) |
| `SHARDS` | `1` | Parallel shard processes for Step 6 |
| `BEND_RANDOM` | `40` | Random scenarios per rule in Step 4 (`0` runs written scenarios only; forced to `0` by `node_faults.py`) |
| `BEND_SEED` | `1` | Starting RNG seed for Step 4 random scenarios |
| `OUT` | `test/bend/.scratch/out` | Output directory for logs |
| `ZENON_OVERLAY_ARMED_FILE` | set per fault by `node_faults.py` | Append-only file the overlay-injected fault code writes `bend-fault-armed: <name>` into (from any thread); unset otherwise, and read by no production crate |
| `NODE_FAULTS_BUILD_TIMEOUT` / `NODE_FAULTS_TEST_TIMEOUT` | `3600` / `1800` s | Per-build and per-test time limits in Step 5 (a timeout is `ERROR`) |

### The Six Verification Steps

| Step | Command / Mechanism | Pass Condition |
|---|---|---|
| **0. version** | `bend version` (native or Docker) | Exact match to `bend $BEND_VERSION` (`bend 2.0.40`), otherwise immediate exit 1 |
| **1. proofs** | `bend <rule>/PROOF.bend --check-only` | Exit 0 and prints `ALL PROOFS CHECK` |
| **2. verdict** | `bend version` check + `bend <rule>/PROOF.bend --verdict` (in pinned Lean 4.34.0 container `$VIMAGE`) | Version matches `bend $BEND_VERSION`; exit 0 and prints `ALL PROOFS CHECK` through the Lean-proven BendTT kernel (rejects `@unsafe`, `?TODO`, foreign code) |
| **3. mutants** | `mutants.py --apply` + `--check-only` + `witness.bend` + `mutants.py --judge` | Every listed mutant across all 11 suites (250 total) is `caught`: proofs fail (`SOME PROOFS FAIL`) AND its witness evaluates to `True` on the unchanged model and `False` on the mutant |
| **4. node** | Build `bend_laws` test binary once (`--no-run --message-format=json`), then execute `"$bin" --exact $NODE_TESTS --show-output --test-threads=1`; then `cargo test --locked -p <pkg> --test <runner>` for each of the 13 layer-local runners in `LAYER_TESTS` | Every expected top-level test in `NODE_TESTS` is listed by `--list`, runs, passes (`test <name> ... ok`), and agrees trace-for-trace with the Bend models; every layer-local runner passes with at least one test run |
| **5. node faults** | `node_faults.py --check`, then `node_faults.py --run`: SHA-256 snapshot of the whole working tree, hardlink mirror at `test/bend/.scratch/overlay-ws/` building into `test/bend/.scratch/target-faults/`, clean-mirror baseline of every target test, then each of the `48` faults written into the mirror (unlink + fresh `O_EXCL` file + `+2 s` mtime bump), its test binary rebuilt and run alone with `--exact --show-output --test-threads=1` and `BEND_RANDOM=0`, and the mirror file restored the same way | Baseline: every target test passes and arms nothing. Each fault: `running 1 test`, `bend-fault-armed: <name>` in `$ZENON_OVERLAY_ARMED_FILE` (and, for `bend_laws`, inside `---- <test> stdout ----`), `test <test> ... FAILED`, and the exact pinned evidence (`bend_laws`: `(scenario, node_line, model_line)` + any `bend-check:` regex; layer-local runners: the pinned assertion text). Working-tree SHA-256 identical after every fault and at exit; `48/48 caught` |
| **6. exhaustive** | Sharded direct execution of compiled `"$bin" --exact $EXHAUSTIVE_NAMES --show-output --test-threads=1` with `BEND_DEPTH=D BEND_SHARD=i/N` | Zero Cargo lock contention across shards; every sequence of length `1..depth` in every alphabet agrees between node and model, every `exhaustive:` report appears inside its own `---- <name> stdout ----` block, and each shard's SHA-256 sequence-name digest matches `summary.py` |

---

## Rule 1: Ledger Double-Spend & Value Conservation (`test/bend/ledger/`)

Models account balances (`Bal`), account-chain heights, send blocks, confirmation via momentums (`Tick`), and per-receiver `IsReceived` marks (`Send.got`), mirroring `vm.applyTransfer`/`enoughFunds`, `accountBlockVerifier.previous`/`fromHash`, and `accountStore.MarkAsReceived`.

> **Layer-local Rust runner (Phase 4):** `crates/zenon-vm/tests/bend_ledger.rs` (`cargo test --locked -p zenon-vm --test bend_ledger`) drives real v2 `zenon-vm` (`Supervisor`, `Chain`, `ConsensusImpl`, `UserVmCtx`, `GenesisVmCtx`, `Chain::rollback_to`, `VersionedStore`): 1 of 4 tests invokes live Bend 2.0.40 `test/bend/ledger/trace.bend` across scripted & random ledger scenarios (native + docker, panics-never-skips), and 3 tests verify replacement single-spend, `Chain::rollback_to` conservation, and 3-way `ExecError` separation (`Revert` vs `VmRunPanic` vs `FatalStore`).

### Laws (20)

| Law(s) | Statement |
|---|---|
| `no_value_created` | For every state and sequence of blocks, `Bal.sum(bals) + Sends.pending(sends)` is invariant |
| `overspend_refused` | A send exceeding sender balance is always `Refused` |
| `receive_once` | Once an account receives a send, receiving the same send again yields `Miss` |
| `recipient_rule_holds_the_total`, `without_recipient_rule_value_appears` | With `strict=True`, two receivers on one send keep total `10`; without it, total inflates to `15` |
| `receive_only_by_the_addressee`, `receive_only_when_confirmed` | A receive is accepted only if addressed to the receiver and confirmed by a momentum |
| `receive_credits_the_amount_of_the_send`, `receive_marks_only_that_send` | Accepted receive credits exact send amount to receiver and marks only that send |
| `send_debits_the_sender`, `send_is_recorded_as_sent` | Accepted send debits exact amount from sender and records exact send entry |
| `credit_changes_one_balance`, `debit_changes_one_balance` | Credit/debit modifies only the targeted account |
| `momentum_only_confirms` | `Tick` confirms all sends and mutates no balances, heights, addresses, amounts, marks, or counter |
| `send_only_at_the_next_height`, `receive_only_at_the_next_height` | Blocks are accepted only at `1 + height[account]` |
| `send_raises_its_height`, `receive_raises_its_height` | Accepted blocks increment only their own account height by `1` |
| `send_takes_the_next_number`, `receive_keeps_the_count` | Accepted send advances `next` by `1`; receive leaves `next` unchanged |

### Mutants (16 — all witnessed)
`no-balance-check`, `no-debit`, `no-received-check`, `no-received-mark`, `no-recipient-rule`, `double-credit`, `credit-wrong-account`, `debit-wrong-account`, `send-to-wrong-account`, `receive-unconfirmed`, `receive-confirms-others`, `momentum-redirects`, `send-keeps-number`, `no-height-check`, `height-not-raised`, `send-not-recorded`.

---

## Rule 2: Contract Escrow & Lock Payouts (`test/bend/escrow/`)

Models contracts that custody value in entries and pay each entry once: HTLC (`Create`, `Unlock`, `Reclaim`), PTLC (`Claim`, `Reclaim`), Fusion locks (`Create`, `Reclaim`), Stake locks pre-`DynamicPlasmaSpork` (`Cancel` emptying the entry in place) and post-`DynamicPlasmaSpork` (`Reclaim` refusing repeat cancels with `ErrStakeAlreadyRevoked`), plus VM rollback refunds (`Failed`).

### Laws (33)

| Law(s) | Statement |
|---|---|
| `vault_keeps_value` | For every vault and call sequence, `Bal.sum(bals) + Entries.held(entries)` is invariant |
| `unlock_takes_the_entry`, `reclaim_takes_the_entry`, `claim_takes_the_entry` | Every payout reduces entry count by exactly 1 |
| `windows_do_not_overlap` | `now < expiry` and `now >= expiry` are mutually exclusive |
| `unlock_only_in_time`, `claim_only_in_time`, `reclaim_only_when_due`, `cancel_only_when_due` | Unlock/claim pay only before expiry; reclaim/cancel pay only from expiry on |
| `reclaim_only_by_the_maker`, `cancel_only_by_the_maker` | Only the entry maker may reclaim or cancel |
| `unlock_needs_the_preimage`, `claim_needs_the_signature` | `key=False` always returns `Gone` |
| `unlock_pays_what_the_entry_holds`, `claim_...`, `reclaim_...`, `cancel_...` | Payout amount equals exact entry amount |
| `unlock_leaves_the_others`, `claim_...`, `reclaim_...`, `cancel_...` | Payout modifies only the targeted entry (removing it, or zeroing it for pre-spork cancel) |
| `cancel_empties_the_entry` | After any accepted `Cancel`, the entry holds `0` so repeat cancels pay `0` |
| `failed_call_changes_nothing`, `covered_failed_call_is_accepted` | Refused contract call refunds the exact amount and leaves vault unchanged |
| `unlock_pays_once`, `reclaim_pays_once`, `claim_pays_once`, `wrong_preimage_pays_nothing`, `only_the_maker_reclaims`, `second_cancel_pays_zero`, `early_cancel_refused`, `cancel_by_another_refused`, `second_cancel_is_accepted` | End-to-end concrete verification stories |

### Mutants (17 — all witnessed)
`unlock-keeps-entry`, `reclaim-keeps-entry`, `claim-keeps-entry`, `cancel-keeps-amount`, `refund-doubled`, `refund-missing`, `payout-from-another`, `claim-after-expiry`, `failed-call-refused`, `second-cancel-refused`, `payout-doubled`, `entry-doubled`, `payout-drops-another`, `reclaim-before-expiry`, `reclaim-by-anyone`, `unlock-without-preimage`, `unlock-after-expiry`.

---

## Rule 3: Plasma, PoW (PR #346), Dynamic Plasma & Spork Gating (`test/bend/plasma/`)

Models Zenon's plasma subsystem (`vm/plasma.go`, `vm/vm.go`, `vm/embedded/implementation/plasma.go`, `vm/embedded/implementation/spork.go`, `chain/cache/spork.go`, `dp/dp.go`, `pow/pow.go`, `verifier/account_block.go`, `verifier/momentum.go`, `pillar/worker_momentum.go`, `pillar/content_selector.go`), including a shared Euclidean division library (`test/bend/plasma/arith.bend`) proving `Nat.divmod` specification, floor bounds, cancellation, and divisor anti-monotonicity from first principles.

Key `go-zenon/dev` behavioral parity captured directly in the model:
- **Fusion admission rules (`implementation/plasma.go:46-82`, `vm/plasma.go:64,97,126`)**: `Fuse{from, beneficiary, amount}` enforces `amount > 0`, `amount >= fuse_min`, and `amount % fuse_unit == 0`, fixes `expiry = height + fuse_expiry`, and caps usable fused plasma per account at `Nat.min(fused[acc], max_fused_acc)` while conserving uncapped locked QSR.
- **`Submit` -> `pending` -> `Tick` selection vs standalone `Confirm` separation**:
  - `Submit` models pool admission (`vm.enoughPlasma` + `verifier.AccountBlock` with `strictPoW=true`, NO `dp.ValidPrice`), locks `used[from] += fused_req`, and enqueues the block into `pending`.
  - `Tick` models momentum closing (`worker_momentum` + `content_selector`): selects pending blocks passing `Dp.valid_price` and `MaxBasePlasmaInMomentum` (with a per-address skipped set so once any block from `from` is skipped, every later pending block from `from` is also skipped per `pillar/content_selector.go:325-335`), attributes nominal base plasma via `Dp.compute_base`, releases `used[from]` **ONLY for confirmed/included blocks** (retaining `used[from]` and `pending` entries for unconfirmed blocks per `vm/plasma.go:76-101`), advances prices post-spork, increments `height`, and resets `mom_fused = mom_pow = 0`.
  - `Confirm` models standalone in-momentum verification (`strictPoW=false` preserving pre-spork legacy PoW replay, plus post-spork `verifier.Momentum`'s `dp.ValidPrice` and `MaxBasePlasmaInMomentum`) without mutating `pending`, `used`, or momentum base-plasma totals; `Tick` is the sole momentum-building and pricing transition.
- **Pre-spork vs post-spork plasma caps & genesis height-1 guard**: `Pow.to_plasma` and `Plasma.max_block` lift caps (`max_pow_pre`/`max_plasma_pre` -> `max_plasma_dp`) when `DynamicPlasmaSpork` is enforced; `Spork.enforced` enforces `height > 1` (`chain/cache/spork.go:19`), and `ActivateSpork` schedules enforcement at `height + spork_delay`.
- **Exact `dp.nextResourcePrice` (Euclidean `Div` vs truncated `Quo`)**: returns `cur` directly at `used == target`; divides by `target` then `price_denom` (using `Nat.div_ceil` on `step_down` to match Go's Euclidean `big.Int.Div` toward $-\infty$, verified directly by `dp_step_down_euclidean_exact` and mutant `dp-step-down-uses-quo`); clamps to `[floor(cur*(100-pct)/100), floor(cur*(100+pct)/100)]`; floors at `scale` (`MinResourcePrice`).

### Laws (54)

| Law(s) | Statement |
|---|---|
| `qsr_conserved`, `fusion_plasma_balance_conserved`, `fused_equals_locked_preserved` | `Bal.sum(bals) + Fusions.held(fusions)` and `Bal.sum(bals) + Bal.sum(fused)` are invariant; `total_fused == total_locked` is preserved across every sequence |
| `cancel_refuse_no_amplification` | Full-state story: fusing 6 QSR (fixed expiry `1 + 2 = 3`), ticking to height 3, cancelling, retrying cancel, and re-fusing 6 QSR produces exact expected state |
| `fuse_below_min_refused`, `fuse_non_multiple_refused`, `over_account_fusion_cap_refused` | `Fuse` refuses `amount < fuse_min` or `amount % fuse_unit != 0`; `Submit` refuses `used + fused_req > max_fused_acc` even when uncapped `fused` is larger |
| `zero_plasma_block_refused`, `zero_base_block_refused`, `below_threshold_block_refused`, `over_max_block_plasma_refused`, `unbacked_fusion_plasma_refused` | Pool admission (`Submit`) refuses zero plasma, zero base, below-threshold plasma, above-cap plasma, and unbacked fusion |
| `confirm_zero_plasma_refused`, `confirm_zero_base_refused`, `confirm_below_threshold_refused`, `confirm_over_max_block_refused`, `confirm_unbacked_fusion_refused` | Inclusion verification (`Confirm`) enforces the same anti-spam plasma floors and fusion backing |
| `over_max_base_in_mom_refused`, `tick_respects_max_base_in_mom` | Post-spork `Confirm` and `Tick` pending-block selection never exceed `MaxBasePlasmaInMomentum` |
| `dp_underpriced_confirm_refused`, `dp_multiplier_refuses_1x`, `submit_admits_underpriced_to_pool`, `dp_multiplier_accepts_2x_nominal_base`, `confirm_is_stateless`, `confirm_then_tick_same_as_tick` | Post-spork `Confirm` refuses `(fused_req*wp + pow_p*fp)*scale < base*fp*wp`, accepts 2x blocks statelessly (`apply(s, Confirm{...}) == s`), and never perturbs a subsequent `Tick` (`[Confirm, Tick] == [Tick]`); `Submit` admits underpriced blocks to `pending` (it means "is pending": the price may have risen since. The account pool itself takes no new underpriced block, which `account_pool_liveness_tests.rs` covers) |
| `select_skipped_account_stays_pending`, `tick_skips_descendant_of_skipped_account`, `tick_keeps_unconfirmed_used_and_pending`, `tick_confirms_priced_and_releases_used` | `Tick` enforces per-address skip (`content_selector.go:325-335`) so later pending blocks from a skipped account stay pending with `used` retained while other accounts confirm and release `used` |
| `dp_tick_advances_prices_on_congestion`, `tick_resets_momentum_base_totals`, `pre_spork_tick_keeps_prices` | Post-spork `Tick` advances prices on congestion; `Tick` always resets `mom_fused`/`mom_pow` to `0`; pre-spork `Tick` never alters prices |
| `compute_base_plasma_exact` | `Dp.compute_base` conserves base plasma exactly (`fused_base + pow_base == base`) |
| `pow_target_monotonic`, `pow_target_legacy_inverts_at_half`, `pre_spork_confirm_uses_legacy_target` | **PR #346 theorems:** unsigned `Pow.target(space, d1) <= Pow.target(space, d2)` for `d1 <= d2`; legacy target wraps at `half`; pre-spork `Confirm` replays legacy PoW target |
| `strict_submit_pow_cap_refused`, `post_spork_pow_cap_refused`, `post_spork_bad_nonce_refused` | `Submit` enforces `diff <= max_diff_dp` unconditionally; post-spork `Confirm` enforces both `diff <= max_diff_dp` and `digest >= Pow.target(space, diff)` |
| `height_monotonic`, `spork_activation_irreversible`, `spork_enforcement_irreversible`, `spork_activate_sets_delay` | Height is monotonic; spork activation and enforcement are one-way; `ActivateSpork` schedules `enforce_height = height + spork_delay` |
| `spork_inactive_not_enforced`, `spork_not_enforced_at_genesis`, `spork_not_enforced_before_height`, `spork_activate_only_by_admin`, `spork_activate_once` | Spork requires admin activation (once), is never enforced when inactive, at height `1`, or before `enforce_height` |
| `dp_price_floor_held`, `dp_congestion_never_lowers_price`, `dp_step_down_euclidean_exact` | `Dp.next_price >= scale`, congestion never lowers price, and under-target step-down matches Euclidean `Div` (`next_price(20, 9, 10, 10, 50, 20) == 19`, rejecting truncated `Quo` which yields `20`) |
| `cancel_takes_the_entry`, `cancel_only_by_owner`, `cancel_only_when_expired` | Fusion cancellation removes 1 entry and requires `from == owner` and `height >= expiry` |

### Mutants (37 — all witnessed)
`fuse-double-fused`, `cancel-keeps-fused`, `cancel-keeps-entry`, `cancel-by-anyone`, `cancel-before-expiry`, `fuse-below-min-accepted`, `fuse-non-multiple-accepted`, `zero-plasma-accepted`, `zero-base-accepted`, `over-max-plasma-accepted`, `unbacked-fusion-accepted`, `fusion-cap-dropped`, `dp-price-not-enforced`, `compute-base-wrong-split`, `pow-target-inverted`, `strict-pow-cap-dropped`, `post-spork-no-pow-cap`, `post-spork-bad-nonce-accepted`, `pre-spork-confirm-uses-unsigned`, `confirm-below-threshold-accepted`, `max-base-in-mom-dropped`, `tick-clears-unconfirmed-used`, `tick-never-advances-prices`, `tick-keeps-mom-totals`, `prices-move-before-spork`, `select-same-account-skip-dropped`, `select-does-not-mark-skipped`, `confirm-mutates-mom-totals`, `spork-reactivate-allowed`, `spork-unauthorized-activate`, `spork-zero-delay`, `spork-enforced-at-height-1`, `spork-enforced-before-height`, `dp-floor-dropped`, `dp-step-up-lowers`, `dp-step-down-uses-quo`, `tick-drops-height`.

---

## Rule 4: Epoch Rewards & Delegation Accounting (`test/bend/rewards/`)

Models Zenon's epoch reward settlement and delegation accounting (`vm/embedded/implementation/pillars.go`, `sentinel.go`, `stake.go`, `common.go`, `consensus/api.go`, `consensus/points.go`), importing `test/bend/plasma/arith.bend` to prove exact proportional distribution caps under integer floor division.

Key `go-zenon/dev` behavioral parity captured directly in the model:
- **Zero-lock pointer delegation & per-epoch snapshots (`pillars.go:579, 924-1040`, `consensus/api.go:101-129`)**: `Delegate{backer, pillar}` never debits/locks ZNN, requires an active pillar, and replaces any earlier delegation in place; `Undelegate{backer}` deletes the backer's entry (refusing if absent). `AdvanceEpoch{}` snapshots `(cur_epoch, dels, znn)` into `snaps`, and `SettlePillar` reads epoch `ep`'s snapshot rather than live delegations so undelegating after an epoch closes does not forfeit rewards earned in that epoch.
- **Two-pool Pillar split, `<= 100` validation & `EpochRewardTermsSpork` (`pillars.go:54-62, 445-495, 553-618, 757-804, 902-919`)**: `UpdatePillar` rejects `give_block > 100` or `give_del > 100`. Under `EpochRewardTermsSpork` (`spork_terms=True`), `UpdatePillar` records baseline terms at epoch 0 (if absent) and schedules the new split at `effectiveEpoch = cur_epoch + 1`, so unsettled earlier epochs retain the prior split.
- **Pillar `produced / expected` delegation scaling (`pillars.go:659, 675-683`)**: `expected == 0` yields `0` for both `BlockReward` and `DelegationReward`; otherwise `DelegationReward = floor(floor(del_budget * produced * del_weight / expected) / total_del_weight)`.
- **Mid-epoch vs post-revocation eligibility & wired Sentinel strict `> 90%` uptime (`sentinel.go:254`)**: `Revoke` records `rev_ep = Some{cur_epoch}` so `ep > rev_ep` earns `0`. `Sentinel.uptime_ok(active_secs, epoch_dur)` (`epoch_dur * 90 < active_secs * 100`) is wired directly into `Entity.pool_weight(Sentinel{}, ...)` inside `SettleSentinel`.
- **Multi-epoch settlement loops & `DynamicPlasmaSpork` cap (`pillars.go:713-736`, `sentinel.go:323-339`)**: `SettlePillar`, `SettleSentinel`, and `SettleStake` each loop over all due epochs (`due = cur_epoch - contract_ep`), capped at `max_ep_per_call` (`50` on-chain) when `spork_dp == True` and unbounded pre-spork, returning `Accepted{s}` (exact no-op success) when `due == 0`.
- **Per-contract isolated `Deposits` & `Collect{role, account}` (`common.go:168-215`)**: Pillar, Sentinel, and Stake `RewardDeposit` tables are stored independently in `Deposits{pillar_deps, sentinel_deps, stake_deps}`; `Collect{role, account}` drains only that contract's deposit table, leaving other contracts' deposits untouched, and refuses when zero.

### Laws (53)

| Law(s) | Statement |
|---|---|
| `znn_balances_conserved`, `unique_backers_preserved`, `delegation_weight_bounded_by_znn` | `L.Bal.sum(znn)` is strictly conserved; unique backers are preserved; `Dels.total_weight(dels, znn) <= L.Bal.sum(znn)` |
| `redelegate_sets_target_pillar`, `redelegate_preserves_total_weight`, `undelegate_removes_backer`, `undelegate_subtracts_weight`, `delegate_revoked_pillar_refused` | Re-delegation replaces cleanly without duplicating weight; undelegation leaves zero ghost weight; delegating to revoked/unknown pillar is refused |
| `invalid_pillar_give_block_refused`, `invalid_pillar_give_del_refused`, `valid_pcts_preserved`, `valid_prod_preserved`, `terms_valid_pcts_preserved` | `UpdatePillar` refuses `> 100`; entity percentages, `produced <= expected`, and scheduled reward terms validity are preserved across every sequence |
| `post_revocation_pillar_block_zero`, `post_revocation_pillar_del_zero`, `post_revocation_pool_zero`, `pre_revoked_pool_zero`, `ineligible_pool_zero`, `zero_expected_pillar_block_zero`, `zero_expected_pillar_del_zero` | Post-revocation (`ep > rev_ep`), pre-revoked, ineligible, and `expected == 0` entities always receive `0` |
| `sentinel_exact_90_pct_ineligible`, `sentinel_exact_90_pct_pool_zero`, `sentinel_uptime_wired_in_settle` | Exact 90% uptime fails `Sentinel.uptime_ok`, yields `0` in `Entity.pool_reward(Sentinel{}, ...)`, and is excluded inside `SettleSentinel` |
| `pillar_split_exact`, `pillar_budget_cap`, `sentinel_budget_cap`, `stake_budget_cap`, `total_rewards_bounded_by_budget`, `payouts_bounded_by_budget` | Two-pool split is exact; Pillar (with `Terms.resolve` + `produced/expected`), Sentinel, and Stake pools never exceed authorized epoch budgets across arbitrary multi-epoch settlements |
| `no_double_claim`, `collect_zero_refused`, `collect_conserves_rewards`, `collect_credits_exact_amount`, `collect_role_isolation` | `Bal.drain` prevents double-claim; `Collect{role, acc}` refuses zero, conserves total rewards, credits exact deposit, and leaves every other contract's deposit table untouched |
| `pillar_epoch_monotonic`, `sentinel_epoch_monotonic`, `stake_epoch_monotonic`, `settle_pillar_not_due_noop`, `settle_sentinel_not_due_noop`, `settle_stake_not_due_noop`, `settle_pillar_never_exceeds_cur_epoch`, `settle_pillar_post_spork_capped`, `settle_sentinel_post_spork_capped`, `settle_stake_post_spork_capped`, `settle_pillar_pre_spork_drains_all`, `settle_pillar_advances_independently` | Ratchets are monotonic, never exceed `cur_epoch`, succeed as no-op when `due == 0`, advance at most `max_ep_per_call` post-spork, drain all due epochs pre-spork, and advance independently per contract |
| `revoke_only_by_owner`, `revoke_only_when_active`, `revoke_sets_inactive` | Only owner can revoke an active entity, setting `active=False` |
| `settle_uses_epoch_snapshot`, `epoch_reward_terms_protects_unsettled_epoch`, `pillar_produced_expected_factor_story`, `epoch_lifecycle_story` | Concrete stories proving snapshot payout after `Undelegate`, `EpochRewardTermsSpork` protection of unsettled epochs, `produced/expected` scaling, and full end-to-end multi-epoch lifecycle state equality |

### Mutants (31 — all witnessed)
`redelegate-duplicates-entry`, `undelegate-keeps-del`, `delegate-revoked-pillar`, `invalid-pillar-pct-accepted`, `post-revocation-earns`, `pre-revoked-earns`, `ineligible-entity-earns`, `zero-expected-pillar-earns`, `sentinel-90-pct-accepted`, `sentinel-uptime-unwired`, `pillar-split-overpays`, `pillar-double-budget`, `sentinel-double-budget`, `stake-double-budget`, `double-claim-leaves-deposit`, `collect-zero-accepted`, `collect-double-payout`, `collect-wrong-account`, `collect-drains-other-contract`, `settle-pillar-not-due`, `settle-sentinel-not-due`, `settle-stake-not-due`, `settle-ignores-spork-cap`, `pillar-ratchet-stuck`, `revoke-by-anyone`, `revoke-twice-allowed`, `revoke-keeps-active`, `settle-uses-live-dels`, `terms-spork-ignored`, `terms-schedule-immediate`, `pillar-ignores-produced-ratio`.


> **Known gap (Phase 8 Wave B2, open):** at `DEPTH >= 3` Step 6 shows `exhaustive_rewards` disagreeing on every sequence that contains `Undelegate -> AdvanceEpoch -> SettlePillar` (`28` of `4,680` sequences at `DEPTH=4`; CI runs `DEPTH=2`). The model settles epoch `e` from the snapshot taken at `AdvanceEpoch` (`settle_uses_epoch_snapshot`). go-zenon `GetPillarDelegationsByEpoch` (`consensus/api.go:97-129`) instead averages the delegations sampled at each of the epoch's election ticks (tick `t` uses the last momentum before the end of tick `t - 2`), so a change made early in epoch `e` counts for 10 of its 12 ticks. The node matches go-zenon: `crates/zenon-node/tests/pillar_epoch_parity.rs` checks go-zenon's `TestConsensus_1`/`TestConsensus_2` weights and reward splits, and v1 `b2ffbd0` shows the same difference. Fixing the model needs per-tick averaging in `rewards.bend` and re-proved laws; see `docs/BASELINE_MANIFEST.md` §8.1.
---

## Rule 5: Arithmetic, Modular Wraparound, Bech32 & ABI Parity (`test/bend/arith_abi/`)

Models Zenon's foundational `L0`–`L2` numeric, Bech32, and ABI invariants (`zenon-common::math::{Uint, Int, WireInt}`, `zenon-common::types::bech32`, `zenon-pow`, `zenon-abi`), verified directly by Lean 4.34.0 `--verdict` (`ALL PROOFS CHECK`) and checked trace-for-trace against Rust without requiring `zenon-node` via **`crates/zenon-common/tests/bend_arith_abi.rs`** (run by `.github/workflows/bend.yml`).

### Laws (18)

| Domain | Law(s) | Statement |
|---|---|---|
| **Signed Euclidean `Div` vs `Quo` & DP** | `floor_div_euclidean_identity`, `floor_rem_in_range`, `floor_div_strictly_below_trunc_on_neg_rem`, `floor_div_eq_trunc_when_nonneg_or_exact`, `dp_step_down_monotone`, `dp_step_down_strict_boundary` | `floor_div(a, b) * b + floor_rem(a, b) == norm(a)` with `0 <= floor_rem(a, b) < b`; `floor_div(-m, b) == trunc_div(-m, b) - 1` when `m % b > 0` and exact agreement otherwise; below-target `Dp.next_price` is monotone and strictly steps down when `cur` sits above `scale` and `min_next` |
| **Modular Wraparound & Legacy PoW** | `wrap_mod_lt_base`, `wrap_mod_idempotent`, `wrap_mod_add_hom`, `pow_legacy_wrap_boundary` | `Wrap.mod(x, base)` lies in `[0, base)`, is idempotent, and is an additive homomorphism; PR #346 legacy PoW target wraps `diff == half` to signed `-half` yielding target `2` |
| **Bech32 `convert_bits(5, 8, pad=true)`** | `bech32_5to8_bitstream_conserved`, `bech32_address_payload_len_exact`, `bech32_zts_payload_len_exact` | Bitstream value, `ceil(5*n/8)` byte count, and `< 256` output bounds are conserved for all 5-bit inputs; valid payloads decode to `20B` Address iff `len ∈ {31, 32}` and `10B` ZTS iff `len ∈ {15, 16}` |
| **ABI Issue #269 Aliasing Guard** | `abi_alias_budget_conserved_and_bounded`, `abi_alias_step_exceeding_rem_refused` | Accepted dynamic elements satisfy `decoded == sum(elem_len) <= total_len`; any element exceeding `total_len - decoded` is refused prior to allocation |
| **PR #339 Canonical ABI Repack** | `pr339_post_spork_classification`, `pr339_pre_spork_never_trailing`, `pr339_failed_unpack_defers` | Post-`DynamicPlasmaSpork` (`len > 4`): trailing bytes -> `ErrTrailingBytes`, equal-length dirty padding -> `ErrHashInvalid`, byte-identical -> `RepackAccepted`; pre-spork never returns `ErrTrailingBytes`; `len <= 4` or failed unpack defers to `ValidateSendBlock` |

### Mutants (12 — all witnessed)
`floor-div-uses-trunc`, `floor-rem-uses-raw-mod`, `dp-next-price-uses-quo`, `wrap-mod-drops-reduce`, `pow-legacy-uses-unsigned`, `bech32-pad-false`, `bech32-final-pad-no-shift`, `abi-alias-ignores-decoded`, `abi-alias-drops-accumulate`, `pr339-trailing-before-spork`, `pr339-noncanon-returns-trailing`, `pr339-failed-unpack-trailing`.

### Layer-Local Differential Runners (`zenon-common` & `zenon-abi`)
Invokes `test/bend/arith_abi/trace.bend` (`Trace.run(qs)`) directly against `zenon-common` (`I512::euclidean_div_rem`/`floor_div`/`trunc_div`, `U256::div_rem`/`low_u64`, `I512::to_u256_twos_complement`, `bech32::convert_bits`, `Address::from_bytes`, `ZenonTokenStandard::from_bytes`) via `cargo test --locked -p zenon-common --test bend_arith_abi` and against `zenon-abi` (`AbiContract::unpack_method` Issue #269 aliasing guard, PR #339 canonical repack/trailing bytes, `abi::u256`) via `cargo test --locked -p zenon-abi --test bend_arith_abi`. Excluded from `.github/workflows/test.yml` (which has no Bend binary/image) and executed unconditionally in `.github/workflows/bend.yml` using the exact Bend 2.0.40 binary or Docker image (`BEND_IMAGE`) built by `run.sh`.

---

## Rule 6: Storage Overlay, Stage-5 BatchCommitter, C1 HotStateCache & ChainCache (`test/bend/storage_overlay/`)

Models Zenon v2's `L1` storage engine (`crates/zenon-store/src/{overlay,patch,batch_committer,hot_cache,historical}.rs`), verified directly by Lean 4.34.0 `--verdict` (`ALL PROOFS CHECK`) and checked trace-for-trace against Rust via **`crates/zenon-store/tests/bend_storage_overlay.rs`** (run by `.github/workflows/bend.yml`).

### Laws (24)

| Domain | Law(s) | Statement |
|---|---|---|
| **`FlatOverlay` `save`/`reset`/`done`** | `overlay_reset_without_save_noop`, `overlay_reset_twice_idempotent`, `overlay_done_preserves_mutations_and_clears_savepoint`, `overlay_save_ops_reset_restores_slots`, `overlay_rollback_untouched_falls_through_and_omits_patch`, `overlay_rollback_restores_presave_value`, `overlay_explicit_delete_emits_patch_tombstone` | `reset()` without an active savepoint is a strict no-op; rolling back an untouched key restores `None` (falls through to `base`, omitted from `Patch`, never `Deleted`); rolling back an overwrite restores pre-save value; explicit `delete()` emits `0x00` `PatchDel` even on absent base keys; `done()` keeps mutations and clears savepoint |
| **Lexicographic `Patch` / `ChangesHash`** | `patch_strictly_sorted_no_dups`, `patch_order_independent`, `patch_overwrite_keeps_latest` | `Overlay.into_patch` is strictly sorted with no duplicate keys, independent of key insertion order (`k1 != k2`), and retains only the latest write per key |
| **Stage-5 `BatchCommitter` & `rb_patch`** | `batch_read_hierarchy_matches_serial`, `batch_overlay_read_matches_serial`, `rb_patch_left_inverse_native_delete`, `batch_synth_rb_matches_serial`, `batch_drain_flushes_durably`, `batch_pop_restores_ancestor_multi_height` | `FlatOverlay -> B_staging -> B_frozen -> base` agrees identically with serial single-height execution; synthesized `rb_patch` is a left-inverse across native physical deletes (`Put`/`Delete` over `Absent`/`Present`); `drain()` flushes durably; multi-height `pop()` restores exact ancestor state |
| **`HotStateCache` C1 Coherence** | `hot_cache_stale_prefetch_discarded`, `hot_cache_reader_bypasses_mismatched_tx_id`, `hot_cache_commit_preserves_reader_coherence`, `hot_cache_commit_and_pop_advance_all_shards_monotonically` | Stale prefetcher fills (`snap_tx_id != shard.committed_tx_id`) are always discarded; readers on `FrontierView(T)` read shards iff `committed_tx_id == T` (zero torn reads); both commit and `pop()` strictly advance `committed_tx_id` monotonically across ALL shards |
| **`ChainCache` `[0x01]` Shadow & Prune** | `chain_cache_empty_shadow_zeros_at_and_after`, `chain_cache_empty_preserves_earlier_heights`, `chain_cache_phys_delete_exposes_earlier`, `chain_cache_prune_preserves_find_value_ge_ack` | Logical `CacheExtractor::delete` writes 1-byte `[0x01]` (`CacheEmpty{}`) shadowing heights `>= h` while preserving `< h`; physical delete exposes earlier entries; `prune_account_cache(ack_h)` drops strictly expired `< baseline_h` while keeping the highest entry `<= ack_h` so `find_value(q)` is invariant for all `q >= ack_h` |

### Mutants (16 — all witnessed)
`overlay-reset-without-save-unwinds`, `overlay-done-keeps-savepoint`, `overlay-get-untouched-returns-none`, `overlay-rollback-leaves-tombstone`, `overlay-delete-sets-untouched`, `patch-insert-unsorted`, `patch-insert-duplicates-key`, `batch-read-skips-staging`, `batch-read-skips-frozen`, `rb-synth-always-deletes`, `hot-cache-accepts-stale-prefetch`, `hot-cache-reader-ignores-tx-id`, `hot-cache-pop-reuses-old-tx-id`, `chain-cache-delete-phys-instead-of-empty`, `chain-cache-prune-drops-baseline`, `chain-cache-prune-keeps-expired`.

### Layer-Local Differential Runner (`crates/zenon-store/tests/bend_storage_overlay.rs`)
Invokes `test/bend/storage_overlay/trace.bend` (`Trace.run(qs)`) directly against real `zenon-store` (`FlatOverlay`, `VersionedStore` on both `MemEngine` & `RedbEngine`, 256-shard `HotStateCache`, and `RedbEngine` `TableId::ChainCache` 1-byte `[0x01]` tagging & reverse `DoubleEndedIterator` scan) via `cargo test --locked -p zenon-store --test bend_storage_overlay`. Excluded from `.github/workflows/test.yml` and executed unconditionally in `.github/workflows/bend.yml`.

---

## Rule 7: AccountPool, Batch Atomicity, Acknowledgement Recency & IBD Fast-Path (`test/bend/pool_recency/`)

Models Zenon v2's `L4` account pool & acknowledgement-recency invariants (`go-zenon@175f3056` `chain/account_pool.go:347-470`, `chain/acknowledgement_recency.go`; `crates/zenon-chain/src/{account_pool.rs, acknowledgement_recency.rs}`), verified directly by Lean 4.34.0 `--verdict` (`ALL PROOFS CHECK`) and checked trace-for-trace against Rust via **`crates/zenon-chain/tests/bend_pool_recency.rs`** (run by `.github/workflows/bend.yml`).

### Laws (21)

| Domain | Law(s) | Statement |
|---|---|---|
| **Same-Height `<` Hash Replacement & Spend-Once** | `priority_strict_order`, `same_price_smaller_hash_wins`, `replacement_drops_competitor_and_descendants`, `replacement_equal_or_larger_hash_rejected`, `pool_spend_never_exceeds_stable_balance`, `insert_below_stable_height_refused` | Priority order is strict (`Batch.head` highest-height block compared against competitor `Batch.first`, restated universally for any incoming multi-block batch `cand` in Law 4); at equal price, strictly smaller hash replaces pending block at `(addr, height)` and drops competitor + descendants atomically, unless the pending batch is an embedded contract's with a `ChangesHash`, which no price replaces (Law 3, go-zenon-v1 `account_pool.go:1605-1608`, `ErrEmbeddedBlockImmutable`); equal/larger hash is rejected; cumulative pending spend never exceeds stable balance; insertions below stable height are refused |
| **Atomic `ContractReceive` + Descendant Batch (`batch_id`), `force_add` Keep-Later & Repeats** | `insert_then_pop_roundtrip_atomic`, `pop_removes_entire_batch_id`, `batch_atomicity_invariant_preserved`, `force_add_identical_and_commit_keep_later_pending`, `rebase_drops_confirmed_keeps_valid_suffix`, `rebase_evicts_ack_above_frontier` | Explicit `batch_id` binds parent receive block and descendants atomically; `insert -> pop` round-trips cleanly; `pop` removes the entire `batch_id` with zero partial-batch leaks; Law 10 proves BOTH (a) batch-boundary `force_add` keep-later under well-formedness (`wf1`/`wf2`) preserving later pending blocks `B(h2) <- C(h3)` (including replacing `[d2, H3]` with `[d2', H3]` when `H3` is byte-identical but descendant `d2'` differs in a stored non-hashed field, witnessed by mutant `dup-check-compares-head-bytes-only` & unit test `forced_readd_batch_with_modified_descendant_replaces_batch_and_keeps_tip`) AND (b) **what becomes of a repeat, a block that is pending already (go-zenon-v1 `account_pool.go:1562-1603`, `1768-1773`)**: with `force == True` one that is the same in all bytes is a clean no-op (a head match compares ALL blocks across both batches via `Blocks.equal_bytes`; a bare descendant match requires single-block `PoolBlock.equal_bytes`); without force every repeat, matched on `(height, hash)`, is refused and changes nothing (`ErrBlockAlreadyInPool`, or `ErrAccountBlockGap` if it has another previous block), except that a contract receive without plasma takes the place of a pending copy with plasma and everything above it stays (the hash covers neither the plasma nor the `ChangesHash`, which has to be the same). Witnessed by the mutants `insert-ignores-pending-descendant-dup`, `repeat-is-accepted`, `plasma-correction-refused`, `any-copy-replaces-contract-receive` and `plasma-correction-drops-later-pending`, and by the live Bend trace (scenario #7 and the embedded ones; committed-block duplicates return `PoolRefused` with the pool unchanged). The model tells an embedded contract's block from a user's by `sig_tag`: an odd number is a signature, an even one a `ChangesHash`, and `0` the zero hash. **What the model cannot say** (the unit tests in `account_pool_liveness_tests.rs` have it): every batch of a contract counts as a contract receive, while go-zenon-v1 corrects the plasma only for `BlockTypeContractReceive` (`account_pool.go:1587`); there is no repeat with another previous hash at the same height, which is `ErrAccountBlockGap` in go-zenon-v1, forced or not; and there is no user's block with a `ChangesHash`, which go-zenon-v1 lets the price replace (1605). `rebase` preserves whole atomic batches (`AcctPool{new_sh, new_sb, suffix_stack}`, Law 11) and evicts blocks acknowledging heights above the new momentum frontier (Law 12). **Intentional Non-Consensus Safety Hardening (`docs/BUG_CATALOG.md` `RS-25`):** Mid-batch fork (`previous` strictly inside an atomic pending `[descendants..., head]` batch -> `SplitMiss -> PoolRefused` before mutating) and mid-batch `rebase` (stable frontier advancing onto a descendant inside an atomic batch -> whole-batch preservation / dropping the partial batch) intentionally enforce strict atomic-batch boundary preservation rather than Go's non-atomic pool wipe or slicing an atomic batch — unreachable in consensus because a `ContractSend` descendant cannot be confirmed standalone without its parent `ContractReceive` |
| **`AcknowledgementRequirement` Canonical-Hash & Per-Spork Cache-Active Freshness** | `ack_genesis_and_prespork_accept`, `ack_embedded_exempt`, `ack_parent_fastpath_and_noncanonical_rejected`, `ack_spork_set_freshness_and_delayed_activation`, `ack_monotonic_advance_reorg_and_filter_cuts` | Genesis height-1 and pre-spork always accept; embedded accounts are exempt; `ack == parent` fast-path always accepts while `ack_h > parent_h` and non-canonical hashes are rejected (`ErrNotCanonical`); NO fixed consensus age bound (`360` is `maximumCacheHeightDifference`, not a consensus cutoff) — `evaluate` returns `ErrStale` iff any spork enforced at `parent_h` (`enforcement_h <= parent_h`) is not cache-active at `ack_h` (`ack_h >= 2` per `chain/cache/spork.go:19`, `cache_active_h <= ack_h`, `enforcement_h <= ack_h`, catching both height-1 and delayed activation when `cache_active_h > enforcement_h`); filtering cuts per-account pending suffix monotonically on first invalid block across frontier advances and bounded reorgs |
| **`uncommitted_count == 0` IBD Fast-Path & `StableAccountView`** | `uncommitted_count_invariant_preserved`, `ibd_fast_path_commit_equiv_slow`, `ibd_fast_path_failed_commit_equiv_slow`, `read_miss_returns_stable_view_no_alloc` | `uncommitted_count` tracks exact pending block count; when `uncommitted_count == 0`, the IBD fast path produces 100% observationally identical pool state and views as the full slow path on both committed and failed momentums (**scope note N40:** Laws 19–20 prove pool-state equivalence given identical commit validity `ok`, and `commit_momentum_*` models momentum commit/restore without composing post-commit recency eviction, which is modeled and proven separately by Laws 12–17); `PoolSystem.read_account` on a read miss returns `StableAccountView` without inserting an empty manager entry |

### Mutants (30 — all witnessed)
`priority-tie-uses-le`, `priority-tie-reverses-hash`, `priority-uses-first-not-head`, `replace-keeps-old-batch`, `insert-skips-balance-check`, `insert-allows-below-stable`, `pop-drops-only-last-block`, `force-add-drops-later-pending`, `insert-ignores-pending-descendant-dup`, `dup-check-compares-head-bytes-only`, `better-price-replaces-immutable-batch`, `immutable-ignores-changes-hash`, `immutable-ignores-embedded`, `repeat-is-accepted`, `plasma-correction-refused`, `any-copy-replaces-contract-receive`, `plasma-correction-drops-later-pending`, `rebase-drops-valid-suffix`, `rebase-keeps-ack-above-frontier`, `ack-enforces-at-height-1`, `ack-checks-embedded`, `ack-allows-above-parent`, `ack-skips-canonical-hash-check`, `ack-uses-enforcement-height-not-cache-active`, `ack-height1-active`, `ack-filter-keeps-blocks-above-cut`, `uncommitted-count-not-updated`, `ibd-fast-path-skips-stable-update`, `slow-failed-commit-skips-restore`, `read-miss-allocates-empty-manager`.

### Layer-Local Differential Runner (`crates/zenon-chain/tests/bend_pool_recency.rs`)
Invokes `test/bend/pool_recency/trace.bend` (`Trace.run(qs)`) directly against real `zenon-chain` (`AccountPool` replacement, atomic `ContractReceive`+descendant batches, `force_add` keep-later, repeats of pending blocks with and without force, an embedded contract's batches with and without a `ChangesHash`, whether each batch is accepted or refused, and for nine scenarios also which error go-zenon-v1 gives, mid-batch fork refusal, `AcknowledgementRequirement` per-spork cache-active freshness & height-1 rule, and `uncommitted_count == 0` IBD fast-path + zero-alloc `StableAccountView`) via `cargo test --locked -p zenon-chain --test bend_pool_recency`. Excluded from `.github/workflows/test.yml` and executed unconditionally in `.github/workflows/bend.yml`.

---

## Rule 8: Delegation Index, Elections, Points `EndHash` & Finality Watermark (`test/bend/elections_index/`)

Models Zenon v2's `L4`/`L5` incremental delegation index, election algorithm, consensus points/`EndHash` continuity, and finality-watermark reorg invariants (`go-zenon@175f3056` `consensus/{election.go, election_algorithm.go, points.go, api/api.go}`, `chain/momentum/embedded.go`, `protocol/chain_bridge.go`; `crates/zenon-chain/src/indexes/delegation_index.rs`, `crates/zenon-consensus/src/{election_algorithm.rs, election.rs, points.rs, chain_ticker.rs, api_impl.rs}`, `crates/zenon-store/src/batch_committer.rs`), verified directly by Lean 4.34.0 `--verdict` (`ALL PROOFS CHECK`) and checked trace-for-trace against Rust via **`crates/zenon-consensus/tests/bend_elections_index.rs`** (run by `.github/workflows/bend.yml`).

### Laws (22)

| Domain | Law(s) | Statement |
|---|---|---|
| **`DelegationIndex` vs Full Scan** | `delegation_index_matches_full_scan`, `delegation_index_sorted_output_matches_full_scan`, `pillar_revoke_excludes_from_active_and_preserves_backers`, `redelegate_conserves_total_weight_and_moves_exact_balance`, `undelegate_removes_backer_and_subtracts_exact_weight`, `non_delegating_znn_change_preserves_index_and_weights`, `same_momentum_znn_and_delegate_order_independent`, `unwind_reorg_restores_exact_pre_momentum_index` | Master equivalence theorem proving incremental `DelegationIndex` (active pillars, `backer_to_pillar`, delegator-scoped `znn_balances`, `pillar_weights`, undo ring) and its sorted output agree identically with brute-force full-state `ComputePillarDelegations` across pillar register/revoke, backer delegate/re-delegate/undelegate, delegating vs non-delegating ZNN balance updates, same-momentum multi-ops (order-independent), and bounded reorg unwind |
| **Election Algorithm & `GoRandV1` Determinism** | `sort_pd_strict_order_and_deterministic`, `select_producers_empty_returns_err`, `perm_consumes_tap_at_i0_and_bijection`, `filter_by_weight_top_n_and_reserve_partition`, `select_producers_exact_slot_count_and_determinism`, `select_producers_unique_when_enough_pillars` | Weight-descending deterministic sort with ascending name tie-break (`SortPDDByWeight`), empty-delegation refusal, `GoRandV1::perm` consuming its `i=0` RNG tap and producing a bijection, top-30 primary / reserve partition with sorted `group_a` & `group_b` (`election_algorithm.go:105`) and per-round RNG re-seeding on small-group fill (`election_algorithm.go:113`), universal exact deterministic slot count & sort-invariance across **all** non-empty pillar lists (Law 13 has no `len > node_count` guard), and producer uniqueness when enough active pillars exist |
| **`Points`, `EndHash` Continuity (`B11 #6`) & 0-Loop `ElectionManager::epoch_proof_cache`** | `point_left_append_enforces_end_hash_continuity`, `point_cache_invalidates_stale_end_hash`, `delete_momentum_invalidates_reorged_points_and_cursors`, `epoch_delegation_zero_loop_matches_tick_scan` | `Point::left_append` enforces strict `EndHash` / `PrevHash` continuity (B11 `#6`); cached period & compound/epoch points invalidate stale `EndHash`; Law 17 models production `PointsImpl::delete_momentum` (rewinding `last_completed_period`/`last_completed_epoch` strictly below `min(frontier_tick, del_tick)` and deleting affected existing keys while skipping absent keys — intentional non-consensus v2 improvement over Go's no-op tracked in `docs/BUG_CATALOG.md` `RS-26` alongside unconditional read-time `EndHash` checks); Law 18 models production `ElectionManager::epoch_proof_cache` (keyed by `(epoch, proof_hash)` with canonical-branch gating so non-canonical/forked epochs never enter the cache, canonical hits return 0-loop exact epoch delegations matching the tick scan, and forked proof hashes miss without clobbering canonical entries) |
| **`FinalityWatermark` & Go `> 30` Reorg Cap** | `finality_watermark_zero_preserves_exact_go_30_cap`, `finality_watermark_clamps_reorg_depth`, `reorg_depth_strictly_above_30_always_rejected`, `finality_watermark_monotonic_across_advances` | When `finalized_height == 0` (v2 production default), reorg eligibility is 100% identical to Go's exact `30`-deep cap (`frontier - target <= 30`, strict `> 30` always rejected); when `finalized_height > 0`, any reorg with `target < finalized_height` is strictly rejected (`Finalized`); watermark advances are strictly monotonic |

### Mutants (17 — all witnessed)
`deleg-index-includes-revoked-pillar`, `deleg-redelegate-forgets-old-weight`, `deleg-znn-updates-non-backer`, `deleg-same-mom-ignores-patch-znn`, `deleg-unwind-applies-forward-order`, `sort-pd-tie-breaks-descending-name`, `select-producers-empty-returns-ok`, `perm-skips-i0-rng-draw`, `election-skips-group-a-sort`, `election-skips-round-reseed`, `filter-random-allows-duplicate-from-group-a`, `point-left-append-skips-end-hash-check`, `point-cache-serves-stale-end-hash`, `epoch-cache-stores-non-canonical-epoch`, `reorg-cap-uses-ge-30-instead-of-gt-30`, `finality-watermark-ignores-floor`, `finality-watermark-allows-regression`.

### Layer-Local Differential Runner (`crates/zenon-consensus/tests/bend_elections_index.rs`)
Invokes `test/bend/elections_index/trace.bend` (`Trace.run(qs)`) directly against real production Rust implementations — `zenon_chain::indexes::DelegationIndex`, `zenon_consensus::DefaultElectionAlgorithm` (incl. small-group sorted `group_a`; per-round re-seed parity is additionally bound against Go oracle vectors by `oracle_election_algorithm_schedules` in `crates/zenon-consensus/tests/oracle_parity.rs`), `PointsImpl::{get_point_at, delete_momentum}` (period & compound `EndHash` validation + `RS-26` reorg invalidation; multi-epoch range invalidation & rollback cache clearing are additionally bound by `points.rs` unit tests `delete_momentum_rewinds_watermarks_invalidates_db_and_keeps_end_hash_strict` / `delete_momentum_skips_absent_db_keys_without_spurious_writes` and `consensus.rs` `from_chain_end_to_end_indexes_seal_verifier_and_rollback`), `ElectionManager::epoch_delegations_at` (canonical proof-hash-gated 0-loop `epoch_proof_cache`), and `zenon_store::VersionedStore` `FinalityWatermark` — via `cargo test --locked -p zenon-consensus --test bend_elections_index`. Excluded from `.github/workflows/test.yml` and executed unconditionally in `.github/workflows/bend.yml`.

---

## Rule 11: Momentum Content Selection & JSON-RPC Batch Caps (`test/bend/selector_rpc/`)

Models Zenon v2's `L8`/`L9` pillar content selector and JSON-RPC 2.0 batch limits (`go-zenon@175f3056` `pillar/content_selector.go` (`sortBlocksByPriority`, `groupHeap`, `filterBlocksToCommit`, `compareBlockPriority`), `dp/dp.go:234-249` (`HigherPrice`), `chain/account_pool.go` (`higherPricedBlock`); `go-zenon-v1@5bc3368` `internal/rpc/{batch.go,types.go}` (`splitBatch`, `executeBatchRaw`, `MaxBatchCalls`, `MaxBatchResponseBytes`); `crates/zenon-pillar/src/content_selector.rs`, `crates/zenon-chain/src/account_pool.rs` (`higher_priced_block`), `crates/zenon-node/src/rpc/server/{json,handler,server,client}.rs`), verified directly by Lean 4.34.0 `--verdict` (`ALL PROOFS CHECK`) and checked trace-for-trace against Rust by two layer-local runners (run by `.github/workflows/bend.yml`).

### Laws (16)

| Domain | Law(s) | Statement |
|---|---|---|
| **Ordering & Tie-Break Polarity** | `selector_price_tie_larger_hash_first_vs_pool_smaller_hash`, `selector_contract_groups_first_then_price_merge_by_height` | Contract groups are emitted first, whole and height-ordered in first-seen order; user groups are k-way merged by `HigherPrice` with an exact price tie broken by the larger hash (`bytes.Compare > 0`), while the `AccountPool` same-height replacement prefers the strictly smaller hash |
| **Five Consensus Budgets** | `selector_wire_budget_never_exceeded`, `selector_proto_budget_never_exceeded`, `selector_base_plasma_budget_never_exceeded`, `selector_contract_block_budget_never_exceeded`, `selector_commits_only_valid_price_blocks` | The committed content never exceeds `MaxDetailedMomentumWireSize` (from the worst-case header + list-prefix allowance), `MaxMomentumContentBytes`, `MaxBasePlasmaInMomentum`, or `MaxContractBlocksInMomentum`, and every committed user block meets the Dynamic Plasma price floor |
| **Atomic Contract Batches** | `selector_never_commits_dangling_contract_send`, `selector_contract_batch_over_count_cap_dropped_whole_and_poisoned`, `selector_contract_batch_over_byte_budget_dropped_whole_and_poisoned` | A `ContractSend` is committed only with the `ContractReceive` that closes its batch; a batch over a cap is dropped whole and every address it holds is poisoned |
| **`skippedAddresses` Contiguity** | `selector_skipped_address_never_commits_again`, `selector_any_skip_poisons_only_its_address` | Once a block is skipped (plasma, price, lower bound, encoding, wire, protobuf), no later block of that address commits, while other addresses keep committing |
| **JSON-RPC Batch Caps** | `rpc_batch_over_1000_items_rejected_whole`, `rpc_batch_answers_every_non_notification_once`, `rpc_batch_within_response_cap_executes_every_element`, `rpc_batch_over_response_cap_answers_rest_32003_unexecuted` | More than `1000` elements are answered with one `-32600` and nothing executes; every non-notification is answered exactly once; within the `25_000_000`-byte budget every element executes; past it (strict `>`) the crossing answer is replaced by `-32003`, every later call and invalid element is answered `-32003` without executing, and later notifications are dropped (go-zenon-v1 `executeBatchRaw`) |

Law 14 (`rpc_batch_answers_every_non_notification_once`) is about the elements of the model: calls, notifications, and invalid requests that are answered on both sides of the budget. Two kinds of object are left out, because `executeBatchRaw` treats them differently past the budget: one with neither a method nor an id is answered `-32600` within the budget and skipped past it, and a reply with an id is skipped within it and answered `-32003` past it. Recorded answers of go-zenon-v1 pin both (`batch_response_budget` in `testdata/vectors/rpc_v1_results.json`).

Law 16 (`rpc_batch_over_response_cap_answers_rest_32003_unexecuted`) changed its meaning when go-zenon-v1 became the reference; it is not just a stronger form of the old law. It used to say that the answer which crosses the budget is still delivered, as in go-zenon, and now says that this answer is replaced by `-32003`. The owner agreed to this change on 2026-12-26.

### Mutants (10 — all witnessed)
`selector-tiebreak-smaller-hash`, `selector-user-skip-forgets-poison`, `selector-commits-dangling-contract-send`, `selector-contract-partial-commit`, `selector-drops-wire-cap`, `selector-drops-proto-cap`, `selector-drops-contract-count-cap`, `selector-drops-base-plasma-cap`, `rpc-response-cap-uses-ge`, `rpc-omits-batch-item-cap`.

### Layer-Local Differential Runners
- **`crates/zenon-pillar/tests/bend_selector_rpc.rs`** (`cargo test --locked -p zenon-pillar --test bend_selector_rpc`): drives `QContent`, `QSort`, `QFilter` and `QCmp` against the real `MomentumContentSelector` through all three production entry points (`content`, `content_owned`, `content_arcs`, which must agree block for block, the last returning the caller's own `Arc`s) and the real `zenon_chain::account_pool::higher_priced_block` (the comparator `AccountPool` applies for same-height replacement once Dynamic Plasma is active). Every size the model consumes is measured from the real block (`account_block_rlp_length`, `AccountHeader::rlp_encoded_len`, `AccountBlock::proto_encoded_len`, the raw-field lower bound) and the budgets are the real constants (`worst_case_momentum_header_size() + LIST_PREFIX_ALLOWANCE`, `MAX_DETAILED_MOMENTUM_WIRE_SIZE`, `MAX_MOMENTUM_CONTENT_BYTES`, `DynamicPlasma` caps and `valid_price`). Scripted scenarios hit each budget at its exact boundary (an exact-fit block vs one byte over; a contract batch filling the protobuf budget exactly vs one byte over; the contract-count cap filled exactly), atomic batch drops spanning two embedded addresses, encode failures (negative amounts, also in a descendant), and `skippedAddresses` contiguity for every skip reason; 48 seeded random rounds add unsanitized `QContent`, sanitized `QSort`, and `QFilter` over distinct-hash priority orders (re-sorting a priority order is not idempotent under exact (price, hash) ties across addresses, because the emitted order changes first-seen order — Go's behaviour too). User blocks always carry non-zero base plasma so the model's head scan pops exactly what `container/heap` pops.
- **`crates/zenon-node/tests/bend_selector_rpc.rs`** (`cargo test --locked -p zenon-node --test bend_selector_rpc`): drives `QRpc` against the real `Server` with the real `MAX_BATCH_REQUESTS = 1000` and `MAX_BATCH_RESPONSE_BYTES = 25_000_000` (no test seam lowers the budget) on both server-side batch paths — the HTTP request-body handler (`Server::serve_single_request_bytes`) and the persistent-connection `StreamCodec` path behind WebSocket/IPC (`Server::serve_codec`) — through a registered `bend.blob` method that returns a result of exactly the requested size and counts every execution, so answers AND executed calls are compared. Covers the `1000`/`1001` item boundary for calls, notifications and mixed batches, the empty batch, the exact-budget boundary (all execute), strict crossing by a call or an invalid element, `-32003` for the crossing element and everything after it, unexecuted later calls, dropped notifications, and 36 seeded random batches straddling both caps.

Both runners respect `BEND_MODE=auto|native|docker` (`BEND_BIN`, `BEND_IMAGE`) and write their per-run Bend programs under `BEND_SCRATCH` (default: the gitignored `test/bend/.scratch`, so a Docker daemon that only shares the workspace — e.g. Colima on macOS — can mount them), and fail — never skip — when Bend 2.0.40 is unavailable. They are excluded from `.github/workflows/test.yml` and executed unconditionally in `.github/workflows/bend.yml`.

---

## Rust Verification Harness Contract (`crates/zenon-node/tests/bend_laws.rs`)

Steps 4, 5, and 6 of `test/bend/run.sh` drive the integration test target `bend_laws` in crate `zenon-node`. Implementers of `zenon-node` must match this exact CLI, naming, trace, and fault-injection contract so `test/bend/run.sh` passes end-to-end.

### 1. Required Top-Level Test Function Names

All `#[test]` functions in `crates/zenon-node/tests/bend_laws.rs` **MUST be top-level functions** (not nested inside `mod ... { ... }`), so `bend_laws --list` prints bare `<name>: test` matching `^[A-Za-z0-9_]+: test$`. `run.sh` compiles `bend_laws` once via `--no-run --message-format=json`, runs `"$bin" --list`, and requires **exact** set equality on non-exhaustive tests (`NODE_TESTS`) and exhaustive tests (`EXHAUSTIVE_TESTS`):

**Step 4 (`NODE_TESTS` — 10 tests):**
- `ledger_model_matches_node` (BL-1: written + `BEND_RANDOM` random scenarios vs `ledger/trace.bend`)
- `replacement_spends_once` (BL-2: pending height replacement spends at most once)
- `rollback_keeps_total` (BL-3: chain rollback conserves balances + transit and drops orphaned receives)
- `escrow_model_matches_htlc` (BE-1: written + random HTLC & refund scenarios vs `escrow/trace.bend`)
- `escrow_model_matches_ptlc` (BE-2: written + random PTLC & refund scenarios vs `escrow/trace.bend`)
- `escrow_model_matches_stake` (BE-3: pre-`DynamicPlasmaSpork` Stake vs `escrow/trace.bend` `Cancel`)
- `escrow_model_matches_stake_after_spork` (BE-5: post-`DynamicPlasmaSpork` Stake vs `escrow/trace.bend` `Reclaim`)
- `escrow_model_matches_fusion` (BE-4: Fusion locks vs `escrow/trace.bend` `Reclaim`)
- `plasma_model_matches_node` (BP-1: fusion conservation/min/unit/cap, zero/below-threshold/unbacked refusal, Submit->pending->Tick selection vs Confirm separation, PR #346 PoW target & cap, Dynamic Plasma multiplier & `ComputeBasePlasma`, `DynamicPlasmaSpork` gating vs `plasma/trace.bend`)
- `rewards_model_matches_node` (BR-1: Pillar/Sentinel/Stake multi-epoch settlement & spork cap, dynamic delegation & epoch snapshots, `<= 100` & `EpochRewardTermsSpork`, Pillar `produced/expected`, post-revocation/Sentinel >90% uptime, per-contract isolated `CollectReward` vs `rewards/trace.bend`)

**Step 6 (`EXHAUSTIVE_TESTS` — 8 tests, `name:alphabet_size:extra_depth:tag`):**
- `exhaustive_ledger:11:0:x`
- `exhaustive_ledger_after_send:11:0:y`
- `exhaustive_htlc:9:0:x`
- `exhaustive_ptlc:9:0:x`
- `exhaustive_stake:6:1:x`
- `exhaustive_fusion:6:1:x`
- `exhaustive_plasma:8:0:x`
- `exhaustive_rewards:8:0:x`

### 2. Bend Trace Formats (`trace.bend`)

Each rule's `trace.bend` defines `Trace.run(...) -> String`, which the Go oracle (`tools/go-oracle/`) and Rust harness invoke (respecting `BEND_MODE`, `BEND_BIN`, `BEND_IMAGE`, `BEND_SCRATCH`) in chunks (recommended <= 400 scenarios per Bend invocation) and compare line-for-line against the node output:

| Rule | `Trace.run` Output Format |
|---|---|
| `ledger` | `<A\|R marks> <bal0> <bal1> ...` |
| `escrow` | `<A\|R marks (Tick omitted)> <bal0> <bal1> ... entries <count>` |
| `plasma` | `<A\|R marks (Tick omitted)> <qsr0> ... fused <f0> ... used <u0> ... fusions <count> pending <count> h <height> spork <0\|1> prices <fp> <wp>` |
| `rewards` | `<A\|R marks> <znn0> ... del <total_del_weight> epochs <cur> <pillar> <sentinel> <stake> pdeps <p0> ... sdeps <s0> ... stdeps <st0> ... payouts <pay0> ...` |
| `arith_abi` | `" \| "`-joined per-query outputs (`fdiv <sint>`, `tdiv <sint>`, `frem <nat>`, `dp <nat>`, `wmod <nat>`, `u256 <nat>`, `powl <nat>`, `b32c err\|ok <len>[ <b_i>...]`, `b32p err\|ok <len>[ <b_i>...]`, `alias err\|ok <decoded> <count>`, `repack ok\|err_trailing\|err_hash\|err_validate`) |
| `storage_overlay` | `" \| "`-joined per-query outputs (`ov ...`, `batch ...`, `hc ...`, `cc ...`) |
| `pool_recency` | `" \| "`-joined per-query outputs (`pool h <fh> bal <avail> spend <sp> cnt <cnt> batches <bc> inserts <ok\|refused>...`, `ack checks <ok\|noncanon\|stale>... kept <addr:h>...`, `ibd eq <True\|False> unc <n> views <s:h:hash:bal\|p:h:bal:cnt>...`) |
| `elections_index` | `" \| "`-joined per-query outputs (`deleg eq <True\|False> fh <fh> sorted ... ws ... uw_fh <h> uw_sorted ...`, `elect ga <n> gb <n> err\|ok draws <d> uniq <True\|False> prods ...`, `points la err\|ok:... res hit <True\|False> end <h> del lp <none\|k> le <none\|k> kept <k> ep <nc_hit>:<hit1>:<hit2>:<fk_hit> ...`, `watermark fin <f> go <ok\|fin\|above\|deep> zero <...> v2 <...>`) |
| `bridge_swap` | `" \| "`-joined per-query outputs covering D1 guardians & majority (`d1 ...`), D2 `TimeChallenge`/`Halt`/`Unhalt`/`Emergency`/`CanPerformAction` (`d2 ...`), D3 PR #347 `ChangeTssECDSAPubKey` & 88B sig cap (`d3 ...`), D4 `WrapToken`/`UnwrapToken`/`Revoke`/`Redeem` (`d4 ...`), and D5 `Swap` `apply_decay`/`RetrieveAssets` (`d5 ...`) — verified line-for-line by `crates/zenon-vm/tests/bend_bridge_swap.rs` |
| `sync_reorg` | `" \| "`-joined per-query outputs covering S1 Stage-2 `PreverifiedFlags` precedence (`s1 ...`), S2 Stage-4b `< j` ordering / rewind / C3 alt-sig anti-poisoning (`s2 ...`), S3 `UncommittedBody` / `VmRunPanic` / TTL expiry (`s3 ...`), S4 30-block reorg cap & `ImportDeferred` (`s4 ...`), S5 `RequestBudget` sequences (`budget served:<ns waited>:<balance>`, `refused:<balance>`, `settled:<balance>`, `exceeded:<balance>`), and S6 relayed momentums (`recv rej <bool> quar <bool>`, and `head` with what the node makes of the peer at each local height: `b` behind, `s` worth a session, `-` neither) — verified line-for-line by `crates/zenon-protocol/tests/bend_sync_reorg.rs` |
| `selector_rpc` | `" \| "`-joined per-query outputs (`content <hashes> wire <n> proto <n> plasma <n> contracts <n>`, `filter <hashes> wire ... contracts <n>`, `sort <hashes>`, `cmp sel <gt\|eq\|lt> pool <true\|false>`, `rpc reject_too_large`, `rpc reject_empty`, `rpc answers <ok:id\|err:id:code\|err:null:code>,... exec <n>`) — verified line-for-line by `crates/zenon-pillar/tests/bend_selector_rpc.rs` (`QContent`/`QSort`/`QFilter`/`QCmp`) and `crates/zenon-node/tests/bend_selector_rpc.rs` (`QRpc`) |

### 3. Structured Stdout Protocol (Steps 4, 5, 6 — `--show-output`)

`run.sh` and `node_faults.py` invoke the compiled `bend_laws` binary directly with `--exact <tests...> --show-output --test-threads=1` (NOT `--nocapture`, so libtest never interleaves `test <name> ... ` with stdout lines and always places each test's stdout inside a dedicated `---- <name> stdout ----` section).

The harness MUST emit these plain lines via `println!` on the main test thread (stdout, NOT `eprintln!`):

- **Scenario mismatch (required on any disagreement; `node_faults.py` checks exact `(scenario, node, model)` tuple equality):**
  ```text
  bend-diff: <scenario-name>: the node and the model disagree
    node:  <node trace line>
    model: <model trace line>
  ```
- **Direct node-state invariant check failure (e.g., entry still present after accepted unlock, refund amount mismatch, beneficiary fused plasma drift):**
  ```text
  bend-check: <scenario-name> step <idx>: <details>
  ```
- **Unreadable call/state (causes `node_faults.py` to classify run as `ERROR`, never `caught`):**
  ```text
  bend-unreadable: <scenario-name>: the call could not be read back: <reason>
  ```
- **Armed fault acknowledgement (required inside `---- <test> stdout ----` by `node_faults.py` for `bend_laws` targets; `ArmedMarkerGuard` copies it on the main test thread from `$ZENON_OVERLAY_ARMED_FILE` — see §4):**
  ```text
  bend-fault-armed: <fault-name>
  ```
- **Step 6 exhaustive summary line (one per test per shard, printed inside `---- <rust_test_name> stdout ----`):**
  ```text
  exhaustive: test=<rust_test_name> shard=<i>/<n> depth=<d> steps=<k> compared=<c> names=<sha256_hex> different=<diff>
  ```
  where `names` is the lowercase hex SHA-256 of `"\n"`-joined sequence names (`<tag>-<s0>.<s1>...`) in the shard's exact deterministic order (`length = 1..=d`, lexicographic, `count % n == i`).

### 4. Step 5: Transient Source-Overlay Faults (48 Faults, 11 Suites)

Step 5 shows that the Rust-vs-model comparisons notice real bugs. Since Phase 8 (`docs/ARCHITECTURE_UPGRADE_PLAN.md` §8.2) the faults are **transient source-overlay mutations**: `crates/**` contain no fault hooks, no `bend-faults` Cargo feature and no `ZENON_BEND_FAULT` switch. `test/bend/node_faults.py` declares each fault as `(name, suite, description, rel_path, target_anchor, mutated_replacement, package, test_binary, test_name, expected_match)` (plus optional further anchor/replacement pairs in the same file) and runs it like this:

1. **Working-tree snapshot.** SHA-256 of every file in the real working tree (the same walk as the mirror; `.git/`, `target/`, `test/.scratch/`, `test/bend/.scratch/`, `website/{node_modules,build,.docusaurus}/` are skipped) and `git status --porcelain` are recorded.
2. **Hardlink mirror.** `scripts/mutate_check.py`'s `sync_hardlink_mirror` materializes `test/bend/.scratch/overlay-ws/`, building into the shared incremental cache `CARGO_TARGET_DIR=test/bend/.scratch/target-faults/`. `Cargo.lock` is always an independent copy (distinct inode) and every cargo call passes `--locked`.
3. **Baseline.** Every distinct target test is built and run on the clean mirror and must pass (`running 1 test`, `test <name> ... ok`) without arming anything.
4. **Hardlink-safe mutation.** Each anchor must occur exactly once in the REAL file. The mutated text is written into the mirror by `os.unlink(dst)` FIRST and then a brand-new file created with `O_CREAT | O_EXCL` (never written through a hardlink), whose inode must differ from the real file's, with its mtime bumped to `now + 2 s` so Cargo cannot miss the edit within 1-second mtime granularity. The target test binary is rebuilt incrementally in the mirror and run alone (`<test> --exact --show-output --test-threads=1`, `BEND_RANDOM=0`).
5. **Restore and re-check.** The mirror file is restored the same way (unlink + a fresh byte-identical copy + mtime bump; re-hardlinking and then bumping the mtime would bump the REAL file's mtime, since a hardlink shares the inode), and the working-tree SHA-256 snapshot must still match exactly; any difference aborts the run. At exit the snapshot and `git status --porcelain` are checked again, and every package built from a mutated or restored copy is `cargo clean -p`'d from `target-faults/` before the mirror is re-hardlinked, so no later run can reuse a faulted artifact.

**Anti-staleness and thread safety.** Every replacement carries an armed marker (`@@ARMED@@` / `@@ARMED_TRUE@@` in `node_faults.py`) that appends `bend-fault-armed: <name>` to the file named by `$ZENON_OVERLAY_ARMED_FILE` at the moment the faulty path changes behavior (for a dropped guard: exactly when the guard would have fired). Appending to a file works from any thread (tokio workers, pipeline stages), so the marker can never race libtest's per-test stdout capture. `crates/zenon-node/tests/bend_laws.rs` additionally copies the markers onto the failing test's own stdout on the main test thread (`ArmedMarkerGuard`), and for `bend_laws` targets `node_faults.py` requires both. A fault is `caught` only if exactly its own marker fired (otherwise `STALE`: the mutated code never ran), exactly one test ran and FAILED (a pass is `MISSED`), and the failure is the pinned one — the exact `bend-diff:` tuple `(scenario, node_line, model_line)` plus any required `bend-check:` regex for `bend_laws`, or the exact assertion text (copied from the real faulted run, in order) for the layer-local runners. A build failure, crash, timeout, unreadable call, model/tooling failure or a different failure is `ERROR`, never `caught`.

The `21` `bend_laws` faults keep the exact upstream tuples: the `3` ledger and `10` escrow tuples are verbatim from `go-zenon/dev/test/bend/node_faults.py`, and the `4` plasma and first `4` rewards tuples are pinned to the real `go run -overlay` outputs in `testdata/vectors/bend_plasma_rewards_traces.json`. Per suite: `arith_abi` 4, `storage_overlay` 5, `plasma` 4, `pool_recency` 3, `elections_index` 4, `ledger` 3, `rewards` 6, `escrow` 10, `bridge_swap` 2, `sync_reorg` 4, `selector_rpc` 3 (= `48`).

| # | Suite | Fault | Mutated file | Bug | Target test (`package --test binary test`) | Pinned evidence |
|---:|---|---|---|---|---|---|
| 1 | `arith_abi` | `abi-alias-budget-disabled` | `zenon-abi/src/abi/unpack.rs` | drops the Issue #269 cumulative decoded-byte budget for aliased dynamic elements (abi::unpack) | `zenon-abi --test bend_arith_abi bend_arith_abi_issue269_aliasing_guard_parity` | `QAbiAlias: Bend vs zenon-abi mismatch on case 'alias_over_budget_re... / left: "alias err" / right: "alias ok 256 4"` |
| 2 | `arith_abi` | `abi-trailing-bytes-accepted` | `zenon-abi/src/abi/contract.rs` | accepts call data with trailing bytes after the canonical PR #339 repack (abi::contract) | `zenon-abi --test bend_arith_abi bend_arith_abi_pr339_repack_and_trailing_bytes_parity` | `QAbiRepack: Bend vs zenon-abi mismatch on case 'trailing_0_1 (dp_en... / left: "repack err_trailing" / right: "repack err_hash"` |
| 3 | `arith_abi` | `floor-div-uses-trunc` | `zenon-common/src/math/int.rs` | drops the negative-dividend floor adjustment, so Int floor_div truncates toward zero (Go Div vs Quo) | `zenon-common --test bend_arith_abi bend_arith_abi_signed_div_and_rem_parity` | `Bend vs Rust signed division parity mismatch on batch 0 / left: "fdiv -15 \| tdiv -15 \| frem 0 \| fdiv -8 \| tdiv -7 \| frem 1 \| ... / right: "fdiv -15 \| tdiv -15 \| frem 0 \| fdiv -7 \| tdiv -7 \| frem 1 \|...` |
| 4 | `arith_abi` | `bech32-pad-drops-last-group` | `zenon-common/src/types/bech32.rs` | convert_bits with pad=true drops the final partial 5-to-8 bit group (types::bech32) | `zenon-common --test bend_arith_abi bend_arith_abi_bech32_convert_and_payload_parity` | `QBech32Convert mismatch / left: "b32c ok 0 \| b32c ok 0 \| b32c ok 1 0 \| b32c err \| b32c ok 1 8... / right: "b32c ok 0 \| b32c ok 0 \| b32c ok 0 \| b32c err \| b32c ok 0 \| ...` |
| 5 | `storage_overlay` | `overlay-rollback-untouched-becomes-deleted` | `zenon-store/src/overlay.rs` | records a never-written key's undo entry as a tombstone, so reset() deletes it (FlatOverlay) | `zenon-store --test bend_storage_overlay bend_storage_overlay_flat_overlay_parity` | `QOverlay mismatch at scenario #0 / left: "ov gets none none none none patch 1:del 2:del 3:del" / right: "ov gets 10 20 none none patch"` |
| 6 | `storage_overlay` | `hot-cache-accepts-stale-prefetch` | `zenon-store/src/hot_cache.rs` | accepts a Stage-3 prefetch fill whose snapshot tx id is stale (HotStateCache C1) | `zenon-store --test bend_storage_overlay bend_storage_overlay_hot_cache_c1_parity` | `QHotCache mismatch at scenario #0 / left: "hc txids 5 5 reads 999 22 none" / right: "hc txids 5 5 reads 11 22 none"` |
| 7 | `storage_overlay` | `overlay-changes-unsorted` | `zenon-store/src/overlay.rs` | emits the FlatOverlay patch in first-write order instead of lexicographic key order (ChangesHash) | `zenon-store --test bend_storage_overlay bend_storage_overlay_flat_overlay_parity` | `QOverlay mismatch at scenario #1 / left: "ov gets none 200 none patch 2:put:200 1:del" / right: "ov gets none 200 none patch 1:del 2:put:200"` |
| 8 | `storage_overlay` | `rollback-patch-omits-delete` | `zenon-store/src/batch_committer.rs` | the Stage-5 rollback patch omits the delete of a key that was absent before the batch (rb_patch left-inverse) | `zenon-store --test bend_storage_overlay bend_storage_overlay_batch_committer_parity` | `QBatch MemEngine gets mismatch at scenario #1 / left: "batch gets 100 200 none 40" / right: "batch gets 100 200 none none"` |
| 9 | `storage_overlay` | `snapshot-range-includes-upper-bound` | `zenon-store/src/engine/redb_engine.rs` | a redb snapshot range scan includes its exclusive upper bound (ChainCache baseline lookup) | `zenon-store --test bend_storage_overlay bend_storage_overlay_chain_cache_parity` | `QChainCache mismatch at scenario #0 / left: "cc len 2 vals 50 50 0 0 0" / right: "cc len 2 vals 0 50 50 0 0"` |
| 10 | `plasma` | `plasma-zero-accepted` | `zenon-vm/src/vm.rs` | accepts a user account block with zero plasma (vm::check_plasma) | `zenon-node --test bend_laws plasma_model_matches_node` | `bend-diff: zero-plasma` tuple |
| 11 | `plasma` | `plasma-cancel-keeps-fused` | `zenon-vm/src/embedded/implementation/group_b/plasma.rs` | cancels a fusion without debiting beneficiary fused plasma (embedded::plasma) | `zenon-node --test bend_laws plasma_model_matches_node` | `bend-diff: cancel-refuse-no-amplification` tuple + `bend-check:` |
| 12 | `plasma` | `plasma-post-spork-no-pow-cap` | `zenon-vm/src/verifier/account_block.rs` | drops the strict/post-spork PoW difficulty cap (verifier::account_block, 3 sites) | `zenon-node --test bend_laws plasma_model_matches_node` | `bend-diff: post-spork-pow-cap` tuple |
| 13 | `plasma` | `plasma-dp-price-skipped` | `zenon-vm/src/verifier/momentum.rs` | skips Dynamic Plasma multiplier validation during momentum verification (verifier::momentum) | `zenon-node --test bend_laws plasma_model_matches_node` | `bend-diff: dp-multiplier` tuple |
| 14 | `pool_recency` | `pool-tiebreak-flips-hash-polarity` | `zenon-chain/src/account_pool.rs` | replaces a same-height pool entry by the larger instead of the smaller hash (AccountPool) | `zenon-chain --test bend_pool_recency bend_pool_recency_pool_replacement_batch_and_force_add_parity` | `pool.higher_priority(&mk(5, 20, 10), &mk(10, 20, 10)).is_ok()` |
| 15 | `pool_recency` | `pool-batch-boundary-ignored` | `zenon-chain/src/account_pool.rs` | splits an atomic contract-receive batch at a non-boundary block (AccountPool) | `zenon-chain --test bend_pool_recency bend_pool_recency_pool_replacement_batch_and_force_add_parity` | `QPool mismatch at scenario #17: stable_h=0 stable_bal=44 acts=[ / left: "pool h 0 bal 44 spend 0 cnt 0 batches 0 inserts ok failed refused" / right: "pool h 2 bal 7 spend 37 cnt 2 batches 1 inserts ok refused refused"` |
| 16 | `pool_recency` | `recency-drops-embedded-exemption` | `zenon-chain/src/acknowledgement_recency.rs` | applies the acknowledgement-recency requirement to embedded contract blocks (AcknowledgementRequirement) | `zenon-chain --test bend_pool_recency bend_pool_recency_acknowledgement_spork_set_parity` | `QAck mismatch at scenario #2 / left: "ack checks ok stale ok noncanon noncanon noncanon kept 1:1" / right: "ack checks ok stale ok noncanon noncanon ok kept 1:1 4:1"` |
| 17 | `elections_index` | `index-forgets-old-pillar-on-redelegate` | `zenon-chain/src/indexes/delegation_index.rs` | re-delegating to another pillar never debits the old pillar's weight (DelegationIndex) | `zenon-consensus --test bend_elections_index bend_elections_index_delegation_index_parity` | `DelegationIndex diverged from full scan!` |
| 18 | `elections_index` | `small-group-skips-weight-sort` | `zenon-consensus/src/election_algorithm.rs` | skips the weight sort of group_a when fewer pillars than NodeCount are active (ElectionAlgorithm) | `zenon-consensus --test bend_elections_index bend_elections_index_election_algorithm_parity` | `QElect #1 small/full group not invariant to input ordering / left: [PillarDelegation { name: "p0002", producing: z14gqqqqqqqqqqq... / right: [PillarDelegation { name: "p0001", producing: z14gqqqqqqqqqq...` |
| 19 | `elections_index` | `points-serves-stale-endhash` | `zenon-consensus/src/points.rs` | serves a cached finished epoch point whose EndHash no longer matches (CompoundPoints, B11 #6) | `zenon-consensus --test bend_elections_index bend_elections_index_points_endhash_and_epoch_cache_parity` | `CompoundPoints::get_point_at served stale cached EndHash! / left: 00000000000000000000000000000000000000000000000000000000000d9038 / right: 00000000000000000000000000000000000000000000000000000000000d...` |
| 20 | `elections_index` | `finality-watermark-ignored` | `zenon-store/src/batch_committer.rs` | lets a rollback pop below the finalized height (FinalityWatermark::check_pop) | `zenon-consensus --test bend_elections_index bend_elections_index_finality_watermark_parity` | `QWatermark mismatch at scenario #2 / left: "watermark fin 25 go ok zero ok v2 ok" / right: "watermark fin 25 go ok zero ok v2 fin"` |
| 21 | `ledger` | `overspend-accepted` | `zenon-vm/src/vm.rs` | accepts a send above the balance (vm::apply_transfer) | `zenon-node --test bend_laws ledger_model_matches_node` | `bend-diff: overspend` tuple |
| 22 | `ledger` | `no-received-check` | `zenon-vm/src/verifier/account_block.rs` | lets an account receive a send it has already received (verifier::account_block) | `zenon-node --test bend_laws ledger_model_matches_node` | `bend-diff: double-receive` tuple |
| 23 | `ledger` | `no-recipient-rule` | `zenon-vm/src/verifier/account_block.rs` | lets any account receive a send addressed to another (verifier::account_block) | `zenon-node --test bend_laws ledger_model_matches_node` | `bend-diff: two-receivers` tuple |
| 24 | `rewards` | `rewards-double-claim` | `zenon-vm/src/embedded/implementation/common.rs` | lets an account claim RewardDeposit twice without deleting it (embedded::common CollectReward) | `zenon-node --test bend_laws rewards_model_matches_node` | `bend-diff: double-claim` tuple |
| 25 | `rewards` | `rewards-revoked-earns` | `zenon-vm/src/embedded/implementation/group_b/sentinel.rs` | pays post-revocation epoch rewards to a revoked sentinel (embedded::sentinel) | `zenon-node --test bend_laws rewards_model_matches_node` | `bend-diff: revoked-gets-zero` tuple |
| 26 | `rewards` | `rewards-undelegate-keeps-del` | `zenon-vm/src/embedded/implementation/group_b/pillars.rs` | undelegates without deleting DelegationInfo (embedded::pillars) | `zenon-node --test bend_laws rewards_model_matches_node` | `bend-diff: delegation-conservation` tuple |
| 27 | `rewards` | `rewards-epoch-resettled` | `zenon-vm/src/embedded/implementation/common.rs` | allows settling an epoch before it is due or a second time after DynamicPlasmaSpork (embedded::common) | `zenon-node --test bend_laws rewards_model_matches_node` | `bend-diff: epoch-ratchet` tuple |
| 28 | `rewards` | `sentinel-exact-90-uptime-earns` | `zenon-vm/src/embedded/implementation/group_b/sentinel.rs` | pays a sentinel whose uptime is exactly 90% of the epoch (strict > 90% became >= 90%) (embedded::sentinel) | `zenon-vm --test bend_rewards bend_rewards_revoked_sentinel_uptime_and_epoch_terms` | `[revoked-gets-zero] rewards scenario diverged from Bend model: / node : RARAARRAAAAAAA 30 30 30 4 2 6 2 4 10 10 del 108 epochs 4 4 4... / model: RARAARRAAAAAAA 30 30 30 4 2 6 2 4 10 10 del 108 epochs 4 4 4...` |
| 29 | `rewards` | `pillar-reward-ignores-missed-slots` | `zenon-vm/src/embedded/implementation/group_b/pillars.rs` | pays a pillar's delegation reward for every expected slot instead of its produced/expected ratio (embedded::pillars) | `zenon-vm --test bend_rewards bend_rewards_delegation_conservation` | `[delegation-conservation] rewards scenario diverged from Bend model: / node : AARAAR 30 30 30 4 2 6 2 4 del 108 epochs 1 1 0 0 pdeps 34166... / model: AARAAR 30 30 30 4 2 6 2 4 del 108 epochs 1 1 0 0 pdeps 33833...` |
| 30 | `escrow` | `htlc-unlock-keeps-entry` | `zenon-vm/src/embedded/implementation/group_b/htlc.rs` | pays an HTLC unlock and keeps the entry (embedded::htlc) | `zenon-node --test bend_laws escrow_model_matches_htlc` | `bend-diff: unlock-twice` tuple + `bend-check:` |
| 31 | `escrow` | `htlc-expired-unlock-succeeds` | `zenon-vm/src/embedded/implementation/group_b/htlc.rs` | reports an expired HTLC unlock as accepted without paying (embedded::htlc) | `zenon-node --test bend_laws escrow_model_matches_htlc` | `bend-diff: expiry-edge-reclaim` tuple + `bend-check:` |
| 32 | `escrow` | `htlc-reclaim-before-expiry` | `zenon-vm/src/embedded/implementation/group_b/htlc.rs` | lets the maker reclaim an HTLC before it expires (embedded::htlc) | `zenon-node --test bend_laws escrow_model_matches_htlc` | `bend-diff: expiry-edge-reclaim` tuple |
| 33 | `escrow` | `htlc-reclaim-by-anyone` | `zenon-vm/src/embedded/implementation/group_b/htlc.rs` | lets any account reclaim an expired HTLC (embedded::htlc) | `zenon-node --test bend_laws escrow_model_matches_htlc` | `bend-diff: reclaim-twice` tuple |
| 34 | `escrow` | `ptlc-unlock-keeps-entry` | `zenon-vm/src/embedded/implementation/group_b/ptlc.rs` | pays a PTLC unlock and keeps the entry (embedded::ptlc) | `zenon-node --test bend_laws escrow_model_matches_ptlc` | `bend-diff: unlock-twice` tuple + `bend-check:` |
| 35 | `escrow` | `stake-cancel-keeps-amount` | `zenon-vm/src/embedded/implementation/group_b/stake.rs` | pays a stake cancel and leaves the amount in the entry (embedded::stake) | `zenon-node --test bend_laws escrow_model_matches_stake` | `bend-diff: cancel-twice` tuple + `bend-check:` |
| 36 | `escrow` | `stake-cancel-twice-after-spork` | `zenon-vm/src/embedded/implementation/group_b/stake.rs` | accepts a second cancel of a revoked stake after DynamicPlasmaSpork (embedded::stake) | `zenon-node --test bend_laws escrow_model_matches_stake_after_spork` | `bend-diff: cancel-twice` tuple + `bend-check:` |
| 37 | `escrow` | `fusion-cancel-keeps-entry` | `zenon-vm/src/embedded/implementation/group_b/plasma.rs` | pays a fusion cancel and keeps the entry (embedded::plasma) | `zenon-node --test bend_laws escrow_model_matches_fusion` | `bend-diff: cancel-twice` tuple + `bend-check:` |
| 38 | `escrow` | `refund-missing` | `zenon-vm/src/vm.rs` | keeps the amount of a call the contract refuses (vm rollback refund) | `zenon-node --test bend_laws escrow_model_matches_htlc` | `bend-diff: refund-from-funds` tuple + `bend-check:` |
| 39 | `escrow` | `refund-doubled` | `zenon-vm/src/vm.rs` | gives back twice the amount of a call the contract refuses (vm rollback refund) | `zenon-node --test bend_laws escrow_model_matches_htlc` | `bend-diff: refund-from-funds` tuple + `bend-check:` |
| 40 | `bridge_swap` | `swap-decay-skips-current-epoch` | `zenon-vm/src/embedded/implementation/group_a/swap.rs` | counts swap-decay ticks from the epoch offset without the current epoch (embedded::swap) | `zenon-vm --test bend_bridge_swap bend_bridge_swap_d5_swap_decay_and_retrieve_parity` | `[d5_swap] mismatch at query #4 / rust : swap pct 100 r1 ok:1000:500:2 r2 err_nonexistent / bend : swap pct 90 r1 ok:900:450:2 r2 err_nonexistent` |
| 41 | `bridge_swap` | `bridge-unhalt-cooldown-ends-early` | `zenon-vm/src/embedded/implementation/group_a/bridge.rs` | treats the bridge as unhalted at exactly unhalted_at + unhalt_duration instead of after it (embedded::bridge) | `zenon-vm --test bend_bridge_swap bend_bridge_swap_d2_time_challenge_halt_unhalt_emergency_parity` | `[d2_sec] mismatch at query #8 / rust : sec halted False can True halt ok:3 unhalt err_not_halted em... / bend : sec halted True can False halt ok:3 unhalt err_not_halted em...` |
| 42 | `sync_reorg` | `preverify-trusts-block-hash` | `zenon-protocol/src/pipeline/preverify_stage.rs` | Stage-2 pre-verification marks a block's hash valid without recomputing it (PreverifyPool) | `zenon-protocol --test bend_sync_reorg bend_sync_reorg_s1_parallel_preverify_matches_serial` | `[s1_preverify] mismatch at query #17 / rust : abpre ser err_hash_invalid par err_sig_missing / bend : abpre ser err_hash_invalid par err_hash_invalid` |
| 43 | `sync_reorg` | `request-budget-reserve-keeps-tokens` | `zenon-protocol/src/request_budget.rs` | a charge that goes into debt is let through but never deducted (RequestBudget) | `zenon-protocol --test bend_sync_reorg bend_sync_reorg_s5_request_budget_8x_miss_penalty` | `[s5_budget] mismatch at query #2 / rust : budget served:0:7 served:0:6 settled:6 served:0:5 / bend : budget served:0:7 served:0:6 settled:-1 served:244141:0` |
| 44 | `sync_reorg` | `reorg-cap-refuses-depth-30` | `zenon-protocol/src/chain_bridge.rs` | refuses a side-chain reorg of exactly 30 momentums (strict > 30 cap became >=) (ChainBridge) | `zenon-protocol --test bend_sync_reorg bend_sync_reorg_s4_reorg_cap_restore_and_import_deferred` | `[s4_reorg_defer] mismatch at query #0 / rust : reorg chk misplaced fail restored:35 / bend : reorg chk ok:30 fail kept:36` |
| 45 | `sync_reorg` | `stage4b-rewind-keeps-failing-height` | `zenon-protocol/src/pipeline/commit_stage.rs` | Stage-4b rewinds to the first failing height i instead of below it (>= i unwind off by one) | `zenon-protocol --test bend_sync_reorg bend_sync_reorg_s2_stage4b_changes_hash_matches_serial_and_alt_sig` | `batch #2: what is left on the chain is not the committed prefix / left: 2 / right: 1` |
| 46 | `selector_rpc` | `selector-tiebreak-flips-hash-polarity` | `zenon-pillar/src/content_selector.rs` | orders equal-price account blocks by descending instead of ascending hash (ContentSelector) | `zenon-pillar --test bend_selector_rpc bend_selector_rpc_s1_sort_merge_and_tiebreak_polarity` | `22 wins the tie with 10, which holds back 11 / left: [51, 50, 60, 61, 21, 31, 10, 11, 22] / right: [51, 50, 60, 61, 21, 31, 22, 10, 11]` |
| 47 | `selector_rpc` | `rpc-batch-cap-allows-1001` | `zenon-node/src/rpc/server/handler.rs` | accepts a JSON-RPC batch of 1001 elements (maxBatchRequests + 1) (rpc::server::handler) | `zenon-node --test bend_selector_rpc bend_selector_rpc_r1_batch_item_cap_and_empty_batch` | `1001 calls / left: "rpc answers ok:1,ok:2,ok:3, / right: "rpc reject_too_large"` |
| 48 | `selector_rpc` | `rpc-response-budget-uses-ge` | `zenon-node/src/rpc/server/handler.rs` | overflows the batch response budget at exactly maxBatchResponseBytes instead of strictly above (rpc::server::handler) | `zenon-node --test bend_selector_rpc bend_selector_rpc_r2_response_budget_boundary_and_post_overflow` | `answers that fill the budget exactly / left: "rpc answers ok:1,err:2:-32003 exec 3" / right: "rpc answers ok:1,ok:2 exec 4"` |

---

## What a Pass Means (and Does Not Mean)

- **Steps 1–3 passing** proves mathematically (double-checked by the Lean 4.34.0-proven BendTT kernel) that all 307 laws hold universally over all natural-number inputs for all eleven Bend models, and that every one of the 250 deliberate protocol faults both breaks the proofs and falsifies a concrete law witness.
- **Steps 4–6 passing** provides strong empirical evidence (written scenarios, seeded random scenarios, 13 layer-local trace runners, 48 transient source-overlay faults across all 11 suites with a clean-mirror baseline and a byte-identical working tree, and exhaustive bounded sequences) that `zenon-rs` conforms to the proven Bend models, but does not constitute a direct formal proof over the Rust compiler or network layer.
- Bend executable traces (`trace.bend` / `witness.bend`) operate on numbers below `2^48`; the universal proofs in `PROOF.bend` hold over unbounded Peano `Nat`.

## Adding a Law or Rule

1. Read `${BEND_HOME:-$HOME/.bend}/guide/GUIDE.md` (or run `bend guide`) before editing any `.bend` file.
2. Never weaken `LAWS.bend`, insert `@unsafe` or `?TODO`, or drop a mutant to obtain a green check.
3. To add a law: add the claim to `<rule>/LAWS.bend`, prove `def Laws.<name>` in `<rule>/PROOF.bend`, add a corresponding mutant to `mutants.py` and its computed witness to `<rule>/witness.bend`, and run `NODE=0 FAULTS=0 DEPTH=0 test/bend/run.sh` to confirm Steps 1, 2 (`--verdict`), and 3 (`caught`) all pass.
