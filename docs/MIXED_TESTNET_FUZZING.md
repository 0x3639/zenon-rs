# Mixed-Validator Adversarial Fuzzing & Consensus Split Testbed (`3 go-zenon + 3 zenon-rs`)

This document describes the reproducible **6-node mixed-validator adversarial testbed and fuzzer** implemented in [`crates/zenon-node/examples/mixed_testnet_fuzzer/`](../crates/zenon-node/examples/mixed_testnet_fuzzer/).

The goal of this testbed is to actively try to **split, fork, crash, or diverge** `zenon-rs` against the reference `go-zenon` implementation (`dev` commit `175f30560fa7347880f0c98cabb1ad27ba849f06`) while both implementations co-produce momentums on the same live network.

The harness was ported to the v2 workspace in Phase 7 and runs whatever `znnd` you build from this tree, so the Rust nodes are v2 nodes: ledger state in `zenon-store` (`redb` `state.db` + `HeightLog` + `WriteOnceStore` under `nom/`), legacy DevP2P/RLPx until `Libp2pSpork` and the in-tree P2P-A stack (`zenon_p2p::modern`) after it, and the pure-Tokio HTTP/1.1 + WebSocket JSON-RPC server. The harness itself uses the same in-tree pieces: `zenon_node::rpc::transport::{client, ws}` for every HTTP and WebSocket call, `zenon_common::math` `WireInt`/`I512` amounts, and a P2P-A `ModernBackend` for the Phase 6 attacker. [Section 6](#6-empirical-results--discovered-issues) records the Phase 8 release-gate runs with the v2 `znnd` (2026-12-05) next to the historical v1 (`64eb6a7`) baseline.

---

## 1. Topology & Design

| Role | Nodes | Implementation | Notes |
|---|---|---|---|
| **Active Pillars (Go)** | `go1`, `go2`, `go3` | `go-zenon` (`znnd`) | 3 genesis Pillars with deterministic producer/owner keys |
| **Active Pillars (Rust)** | `rs1`, `rs2`, `rs3` | `zenon-rs` v2 (`znnd`) | 3 genesis Pillars with deterministic producer/owner keys |
| **Cold Late-Joiners** | `rs-cold`, `go-cold` | `zenon-rs`, `go-zenon` | Spawned in Phase 9 to sync `1..tip` exclusively from the *other* implementation |
| **Rogue P2P Attacker** | `rogue-fuzzer-peer` | `zenon_p2p::modern::backend::ModernBackend` (P2P-A) peer | Connects directly over `/znn/eth/1` in Phase 6 to inject malformed wire frames & momentums |

### Deterministic Devnet Parameters

- **Chain ID:** `69`
- **Devnet-only Mnemonic:** Hardcoded test mnemonic in [`cluster.rs`](../crates/zenon-node/examples/mixed_testnet_fuzzer/cluster.rs) (deriving 6 Pillar owner/producer pairs, 1 `SporkAddress`, 20 pre-funded user accounts, and 1 legacy Swap secp256k1 claim entry).
- **Genesis Sporks:**
  - Enabled at genesis (`height = 1`): `AcceleratorSpork`, `HtlcSpork`, `BridgeAndLiquiditySpork`.
  - Unactivated at genesis (activated live on-chain in Phase 2): `Libp2pSpork`, `DynamicPlasmaSpork`, `PTLCSpork`, `EmbeddedRefundSpork`, `EpochRewardTermsSpork`.
- **Port Allocation (relative to `--base-port`, default `39100`):**
  - Validator `i` (`0..5` = `go1, go2, go3, rs1, rs2, rs3`):
    - P2P TCP/UDP: `base_port + i*10`
    - HTTP JSON-RPC: `base_port + i*10 + 1`
    - WebSocket RPC: `base_port + i*10 + 2`
  - Cold sync nodes (`rs-cold`, `go-cold`): `base_port + 70..82`.
- **Continuous Chain-Split & State-Parity Watchdog:**
  - After every phase (and critical sub-steps), `MixedCluster::assert_no_chain_split` compares every momentum hash, `previousHash`, `changesHash`, `timestamp`, `version`, `nextFusionPrice`, `nextWorkPrice`, and producer across all running nodes from the last verified height to tip.
  - `MixedCluster::assert_embedded_state_parity` compares full RPC state dumps across Go and Rust for `embedded.spork.getAll`, `embedded.pillar.getAll`, `embedded.token.getAll`, `embedded.sentinel.getAll`, `embedded.accelerator.getAll`, `embedded.swap.getLegacyPillars`, `embedded.swap.getAssets`, `embedded.bridge.getBridgeInfo`, `embedded.liquidity.getLiquidityInfo`, and `embedded.plasma.get`.
  - Any mismatch immediately records a `CRITICAL` finding in `report.json` and aborts the run.

---

## 2. Prerequisites & Building Binaries

### 2.1 Build `go-zenon` Reference Binary (`go-znnd`)

```sh
git clone https://github.com/zenon-network/go-zenon.git /tmp/go-zenon-ref
cd /tmp/go-zenon-ref
git checkout 175f30560fa7347880f0c98cabb1ad27ba849f06
go build -o /tmp/zenon-live-sync/go-znnd ./cmd/znnd
```

### 2.2 Build `zenon-rs` Binary (`znnd`) and Fuzzer

From the `zenon-rs` repository root:

```sh
cargo build --release --locked -p zenon-app --bin znnd
cargo build --release --locked -p zenon-node --example mixed_testnet_fuzzer
```

---

## 3. Running the Suite

### Full 10-Phase Adversarial Run

```sh
cargo run --release --locked -p zenon-node --example mixed_testnet_fuzzer -- \
  --go-znnd /tmp/zenon-live-sync/go-znnd \
  --rs-znnd ./target/release/znnd \
  --work-dir /tmp/zenon-mixed-fuzz \
  --seed 1337 \
  --abi-fuzz-rounds 240
```

### CLI Options

| Flag | Default | Description |
|---|---|---|
| `--go-znnd <PATH>` | `/tmp/zenon-live-sync/go-znnd` | Path to the `go-zenon` binary |
| `--rs-znnd <PATH>` | `./target/release/znnd` | Path to the `zenon-rs` binary |
| `--work-dir <DIR>` | `/tmp/zenon-mixed-fuzz` | Isolated data/config/log directory (never touches `~/.znn` or `~/Library/znn`) |
| `--seed <U64>` | `1337` | Deterministic PRNG seed for ABI mutation fuzzing, double-spend races, and unseen-address probes |
| `--abi-fuzz-rounds <N>` | `240` | Number of deterministic ABI mutation fuzz transactions sent differentially to `go1` and `rs1` |
| `--base-port <U16>` | `39100` | Base localhost TCP/UDP port for the 6 validators + 2 cold sync nodes |
| `--start-phase <1..10>` | `1` | Start or resume at phase `N` (when `> 1`, reopens existing `--work-dir` and verifies continuity) |
| `--max-phase <1..10>` | `10` | Stop cleanly after completing phase `N` |

### Outputs & Artifacts

Every run writes to `--work-dir`:
- `genesis.json` — generated deterministic 6-Pillar devnet genesis.
- `<node>/` (`go1`..`go3`, `rs1`..`rs3`, `rs-cold`, `go-cold`) — isolated `config.json`, deterministic `network-private-key`, `wallet/`, `network/` (peer stores), and the node's own databases (LevelDB for `go-zenon`; `zenon-store`'s `nom/state.db`, `nom/history/` and `nom/write_once/` for `zenon-rs`).
- `<node>.log` — each node's stdout/stderr log, next to the node directories.
- `report.json` — structured JSON summary (`elapsed_sec`, `seed`, `genesis_hash`, `last_verified_height`, `production` Go/Rust momentum counts, `completed_phases`, `findings`, and `outcome`).

---

## 4. The 10 Adversarial Phases

### Phase 1: Legacy DevP2P Bootstrap & Pre-Spork Verification
- Boots all 6 validators (`3 Go + 3 Rust`) over legacy DevP2P/RLPx (`MinConnectedPeers = 3`).
- Confirms both Go and Rust Pillars co-produce momentums bit-for-bit across `h = 1..10+`.
- Verifies pre-`DynamicPlasmaSpork` invariants: `version == 1`, `nextFusionPrice == 0`, `nextWorkPrice == 0`, pre-DP `UserReceive` with non-empty `data` accepted (**PR #179**), pre-`PTLCSpork` `PTLC.Create` refused, non-`SporkAddress` `Spork.ActivateSpork` refused, and pre-DP PoW-only user transactions confirmed cleanly.

### Phase 2: Live Spork Activation Ladder (All 5 Upgrade Sporks)
Activates every remaining upgrade spork on the live mixed network via signed `Spork.ActivateSpork` calls from `SporkAddress`, asserting exact enforcement height cutovers across all 6 nodes:
1. **`Libp2pSpork`**: Live P2P transport switchover from legacy DevP2P/RLPx to libp2p (`/znn/eth/1`, `/znn/kad/1.0.0`) without stopping any validator: `go-zenon` moves to `go-libp2p`, `zenon-rs` to P2P-A, and the two must keep peering.
2. **`DynamicPlasmaSpork`**: Exact `v1` -> `v2` momentum cutover at `enforcementHeight` (`h = dp_enf - 1` stays `v1`; `h = dp_enf` transitions to `v2` with non-zero prices). Exercises:
   - **S-7 / S-7b (PR #280, #333)**: Stale `momentumAcknowledged` refusal & recovery.
   - **PR #179**: Post-DP `UserReceive` with non-empty `data` refused identically.
   - **PR #174**: `Plasma.SetVariables` refused from regular account, accepted from `SporkAddress`.
   - **PR #339 (PL-8)**: Non-canonical ABI left-padding refused identically.
   - **PR #346**: Exact PoW difficulty boundary (`required - 1` refused, `required` accepted).
   - **PR #223**: Oversized embedded call data (`> 16 KiB`) refused identically.
3. **`PTLCSpork`**, **`EmbeddedRefundSpork`**, and **`EpochRewardTermsSpork`**: Activated sequentially with full state parity checks after each cutover.

### Phase 3: Full Exercise of All 12 Embedded Contracts & WebSocket Subscriptions
Runs live positive and adversarial negative transactions across every embedded contract while streaming `ledger.subscribe` (`momentums`, `allAccountBlocks`) over WebSocket on both `go1` and `rs1` (**PR #146**):
1. **Plasma**: `Fuse`, `CancelFuse`, genesis fusion cancel refund (`withdrawHeight = 1`), refusal cases.
2. **Token**: `IssueToken`, `Mint`, user transfers, `Burn`, `UpdateToken`.
3. **Pillar**: `Delegate`, change delegation, `Undelegate`, `DepositQsr`/`WithdrawQsr`, `UpdatePillar` (**PR #288** `EpochRewardTermsSpork`), `Register` 7th Pillar, `Revoke`, `CollectReward`.
4. **Sentinel**: `DepositQsr`, `Register`, early `Revoke`, `CollectReward`, `WithdrawQsr`.
5. **Stake**: 1-month & 12-month `Stake`, invalid duration refusal, early `Cancel`, `CollectReward`.
6. **Accelerator**: `CreateProject` (`1 ZNN` fee), `VoteByName` (Go + Rust Pillars achieving quorum), `VoteByProdAddress`, `AddPhase`, `UpdatePhase`, `Donate`.
7. **HTLC**: SHA3-256 `Create`/`Unlock`, SHA-256 `Create`/post-expiry `Reclaim`, `DenyProxyUnlock`/`AllowProxyUnlock`.
8. **PTLC**: Ed25519 `Unlock`, BIP-340 `ProxyUnlock`, secp256k1 scalar `Unlock`, `CreateWithReclaimLock` + `ReclaimWithSignature` (**PR #216**), invalid off-curve `[0x02, 0x00..]` and small-order `[0x00; 32]` Ed25519 point refusals (**PR #162**).
9. **Swap**: `RetrieveAssets` with valid secp256k1 signature + invalid signature refusal.
10. **Spork**: Verified across all 8 implemented sporks.
11. **Bridge** & **12. Liquidity**: `Donate`, `ChangeTssECDSAPubKey` invalid curve/padding guard (**PR #347**), `SetTokenTuple` `> 10000 bps` guard (**PR #210**), plus 14 admin/method parity probes (`Fund`, `BurnZnn`, `WrapToken`, `Halt`/`Unhalt`, `Emergency`, `NominateGuardians`, `ProposeAdministrator`, `ChangeAdministrator`, `SetIsHalted`, `SetAdditionalReward`, `LiquidityStake`, `CancelLiquidityStake`, `SetNetwork`, etc.).

### Phase 4: Historical `go-zenon` PR Regressions, ABI Mutation Fuzzer & `accountPool` Probe
- **4A — 27 Differential Verifier Adversarial Cases** (B-5a..B-5n, B-10..B-14; **PRs #67, #179, #182, #248, #327**): bad version, wrong chain ID, bad hash, bad signature, bad pubkey, invalid block types (`ContractSend`/`ContractReceive` via RPC), height/previous-hash gaps, unseen account with `height > 1`, wrong-recipient receive, double-receive, zero-amount/insufficient-balance, embedded-as-sender RPC refusal, etc.
- **4B — Deterministic ABI Mutation Fuzzer** (`--abi-fuzz-rounds`, default `240` rounds across all 12 contracts; **PRs #185, #205, #255, #273, #336, #338, #339**): 9 mutation classes — non-canonical left padding, random truncation, trailing garbage, bit flips preserving selector, huge dynamic offset/length bombs (`0x7fff...`), random selectors, empty calldata, sub-4-byte calldata, and invalid UTF-8 in dynamic tails. Every single mutation must yield identical accept/reject on `go1` and `rs1`.
- **4C — JSON-RPC Boundary, Nesting, Paging & Batch Attacks** (**PRs #89, #180, #189, #190, #215, #219, #250, #251**): `null` inside `descendantBlocks`, 1,000-digit `amount` strings, `u64::MAX`/`u32::MAX` paging wraparound, 10 KB string parameters, and 500-call JSON-RPC HTTP batches.
- **4D — `accountPool` Lookup-Miss Probe** (**PRs #351, #355, #357**): Queries `1,500` random unseen addresses across `ledger.getAccountInfoByAddress`, `ledger.getUnconfirmedBlocksByAddress`, and `embedded.plasma.get` on `rs1` while tracking RSS delta.

### Phase 5: Concurrent Chaos, Simultaneous Double-Spend Races & Congestion Burst
- **5A — 15 Simultaneous Go-vs-Rust Double-Spend Races**: Submits two conflicting signed spends from the same account/height to `go1` and `rs1` concurrently at the same millisecond (`tokio::join!`) and verifies all 6 nodes converge on the exact same single winner.
- **5B — Concurrent Duplicate Token Issuance Race**: Submits conflicting `Token.IssueToken` transactions simultaneously to `go1` and `rs1` and verifies clean convergence.
- **5C — Dynamic Plasma Congestion Burst**: Blasts 72 chained 1-KiB blocks across multiple accounts to drive Dynamic Plasma pricing upward (`nextFusionPrice`) and stress `content_selector` momentum byte/plasma budgets with zero splits.

### Phase 6: Rogue Adversarial Libp2p Wire Fuzzer
Launches a rogue P2P-A peer (`ModernBackend`) speaking `/znn/eth/1` directly against `rs1` and `go1`, completing `STATUS_MSG` and injecting:
1. **PR #350 Bad Ed25519 Pubkey Momentums**: Served through both downloader sync (`GET_BLOCK_HASHES` -> `GET_BLOCKS` -> `BLOCKS_MSG`) and `NEW_BLOCK_MSG` gossip with 1, 31, 33, and 64-byte public keys to verify `VerifierError::MSignatureInvalid` classification and peer quarantine.
2. **Tampered `ChangesHash`** momentum signed by a real Pillar key.
3. **Oversized `GET_BLOCKS_MSG`** containing 1,024 duplicate hashes (**PR #84, #129**).
4. **Invalid 3-block competing side-chain** offered via `NEW_BLOCK_HASHES_MSG` (**PR #83, #175, #244**).
5. **Corrupted/truncated Protobuf payloads** inside `NEW_BLOCK_MSG`, `BLOCKS_MSG`, and `TX_MSG` (**PR #141, #154**).
6. **Raw TCP junk burst** (`2 KiB` of `0xFF`) directly to `rs1`'s P2P-A listener (**PR #252**).

### Phase 7: Crash, Full Halt/Restart & Quorum Recovery
- **7A — Abrupt `SIGKILL` & Crash Recovery**: Kills `rs2` and `go2` mid-flight with `SIGKILL` while the 4 survivors keep producing and confirm a transfer, restarts both, and verifies full 6-node convergence and that the recovered `rs2` has the transfer confirmed while it was down. On `rs2` this exercises `zenon-store` recovery (reopen at the last committed `redb` transaction, `HeightLog` tail truncation, re-sync of momentums that were only staged in memory); on `go2`, LevelDB journal recovery.
- **7B — Full 6-Node Chain Halt & Staggered Restart (S-5)**: Gracefully stops all 6 nodes for 25 seconds (skipping multiple Pillar election windows), restarts Rust validators first and Go validators second, and verifies persisted spork state and resumed production.
- **7C — Minority Quorum Loss & Rejoin**: Stops 4 of 6 nodes (dropping below `MinConnectedPeers = 3` so production halts), confirms stall, restarts the 4 nodes, and verifies full recovery.

### Phase 8: Intentional 3-Go vs 3-Rust Network Partition & Bidirectional Competing Fork Reorg
Tests true competing chain splits and deep rollbacks in **both directions**:
- **8A (Go-longer -> Rust reorgs onto Go)**: Reconfigures `go1..go3` and `rs1..rs3` into isolated 3-node islands (`MinConnectedPeers = 2`), submits conflicting double-spend transactions (`go_tx` on Go island, `rs_tx` on Rust island), lets Go grow longer while both islands mine competing momentums at the same fork height, heals the mesh, and verifies all 3 `zenon-rs` nodes roll back their competing fork and converge bit-for-bit onto Go (`go_tx` confirmed, `rs_tx` dropped).
- **8B (Rust-longer -> Go reorgs onto Rust)**: Repeats the isolated 3v3 partition in reverse, letting the Rust island build the heavier competing chain, heals the mesh, and verifies all 3 `go-zenon` nodes roll back their competing fork and converge bit-for-bit onto `zenon-rs` (`rs_tx` confirmed, `go_tx` dropped).

### Phase 9: Cold 7th-Node Cross-Implementation Sync from Genesis
Spawns two brand-new nodes from genesis (`h = 1`) with `"P2PBackend": "libp2p"` (**PR #121** — required when cold-joining a post-`Libp2pSpork` network):
- `rs-cold` (`zenon-rs`) peering **exclusively** with `go1` (`go-zenon`).
- `go-cold` (`go-zenon`) peering **exclusively** with `rs1` (`zenon-rs`).

Verifies every momentum `1..tip` (crossing all 8 sporks and reorged history) and embedded contract state matches `go1` 100% bit-for-bit.

### Phase 10: Unknown Spork Emergency Halt & Restart Refusal (S-4 / X-4)
- Calls `Spork.CreateSpork` and `Spork.ActivateSpork` for a brand-new unimplemented spork ID.
- Verifies all 6 validators (3 Go + 3 Rust) halt identically at `enforcementHeight - 1`, never cross `enforcementHeight`, and refuse to advance on restart (**S-4c**).

---

## 5. Historical `go-zenon` PR Regression Matrix Covered

All 249 upstream PRs in `zenon-network/go-zenon` (through PR #357) were audited against `zenon-rs`. The testbed directly exercises:

| Area | Upstream `go-zenon` PRs Tested |
|---|---|
| Sporks & P2P cutover | `#121` (`P2PBackend: "libp2p"` cold join), `#280`, `#333` (S-7/S-7b ack recency), `#288` (`EpochRewardTermsSpork`) |
| Dynamic Plasma & PoW | `#174` (`Plasma.SetVariables`), `#179` (pre/post-DP receive-with-data), `#346` (exact PoW target boundary) |
| Verifier & Embedded | `#67`, `#162` (invalid Ed25519 PTLC points), `#182`, `#210` (`SetTokenTuple` > 100%), `#216` (PTLC reclaim lock), `#223` (>16 KiB call data), `#248`, `#327` (embedded sender RPC gate), `#347` (Bridge `ChangeTssECDSAPubKey`) |
| ABI Decoding & Re-pack | `#185`, `#205`, `#255`, `#273`, `#336`, `#338`, `#339` (non-canonical left-padding) |
| JSON-RPC & WS | `#89` (batch limit), `#146` (WebSocket parity), `#180`, `#189`, `#190` (`null` descendant), `#215`, `#219`, `#250`, `#251` (oversized amount) |
| P2P Wire & Downloader | `#83`, `#84`, `#129`, `#141`, `#154`, `#175`, `#244`, `#252`, **`#350`** (bad Ed25519 pubkey momentum classification) |
| Account Pool Memory | **`#351`, `#355`, `#357`** (read-miss `AccountManager` allocation DoS) |

---

## 6. Empirical Results & Discovered Issues

### Phase 8 Release-Gate Runs With `zenon-rs` v2 (`--seed 1337`, 2026-12-05)

Full tables and numbers are in [`docs/BASELINE_MANIFEST.md`](BASELINE_MANIFEST.md) §8.4. Two harnesses were run with the final release v2 `znnd`:

- **This harness, 3 `go-zenon/dev` + 3 `zenon-rs` v2:** Phases 1–7, 9 and 10 passed. Phase 8A built true competing forks, and on healing all three Rust nodes rolled back their 7-momentum fork onto the Go chain; the harness's own waits then timed out on the Go island (election schedule, go-libp2p re-peering), so 8B ran only in the second harness. Phase 6 recorded two `MEDIUM` coverage findings that apply to `go1` and `rs1` alike (the rogue P2P-A peer is cut off before either node requests its bad-pubkey blocks).
- **go-zenon-v1's harness in 3-way mode, 2 `go-zenon/dev` + 2 `go-zenon-v1` + 2 `zenon-rs` v2** (`cmd/mixed-testnet-fuzzer --ref-znnd … --v1-znnd … --rs-znnd …` in the go-zenon-v1 repository): Phases 1–4 and 6–9 passed, including both 3v3 reorg directions with the Rust nodes on either island and `rs1` `SIGKILL`ed. Phase 5 could not finish because of that harness's 45 s "next height" waits (empty slots of the unrun 7th pillar plus a go-zenon producer that skipped its own slot). Phase 10 recorded a `CRITICAL` finding: one of its 250 ms polls saw `rs1`'s rejected momentum at the unknown-spork enforcement height before it was rolled back. That momentum was never committed, and the open fix is tracked in `BASELINE_MANIFEST.md` §8.4.
- **Across all phases of both harnesses:** `0` chain splits and `0` state divergences.

**Harness fixes in Phase 8 Wave B2:**

1. `wait_contract_settle` waits until the send's paired contract receive is confirmed on both nodes. A go-zenon producer creates embedded autoreceives only after its own momentum, and a node that receives such a block before the momentum it acknowledges drops it and creates it again one slot later. The old `conf_h + 1` assumption made a Phase 3 Token transfer run before its Mint had paid out.
2. `--start-phase N` waits until every node passes the highest frontier seen at restart before comparing chains, as go-zenon-v1's harness does. Without that, a run interrupted mid-partition always resumed into the partition's own forks.

### Full 10-Phase Baseline Run (`--seed 1337`, `zenon-rs` v1 @ `64eb6a7` vs `go-zenon` @ `175f305`)

> These numbers are from the v1 port (before the v2 re-architecture, when `zenon-rs` still used `fjall` storage and `rust-libp2p`). They are kept as the historical baseline; the v2 release-gate runs are summarised above.

- **Consensus splits / state divergences / panics:** **`0`** across **`420`** mixed momentums (`Go = 202`, `Rust = 209`).
- **Spork activations:** All 5 upgrade sporks activated live cleanly (including DevP2P -> libp2p transport cutover at `h = 20` and Dynamic Plasma `v1 -> v2` cutover at `h = 29 -> 30`).
- **Embedded contracts:** `12 / 12` passed with full Go/Rust state & WebSocket parity.
- **Verifier & ABI fuzzing:** `27 / 27` verifier adversarial cases and `240 / 240` deterministic ABI mutations (`222` both-rejected, `18` both-accepted) matched Go/Rust `100%`.
- **Chaos & congestion:** `15 / 15` simultaneous Go-vs-Rust double-spend races converged on the exact same winner across all 6 nodes; 72-block congestion burst pushed `nextFusionPrice` to `1100` with `0` splits.
- **Bidirectional 3v3 competing fork reorgs:**
  - `8A` (Go-longer): True competing fork at `h = 386`; all 3 `zenon-rs` nodes rolled back cleanly and converged onto Go at `h = 393` (`go_tx = true`, `rs_tx = false`).
  - `8B` (Rust-longer): True competing fork at `h = 395`; all 3 `go-zenon` nodes rolled back cleanly and converged onto `zenon-rs` at `h = 402` (`go_tx = false`, `rs_tx = true`).
- **Cold cross-implementation sync:** Both `rs-cold <- go1` and `go-cold <- rs1` synced `1..412` bit-for-bit.
- **Unknown spork emergency halt:** All 6 validators halted identically at `h = 420` (`enforcementHeight = 421`) and refused to advance on restart.

### Issues Discovered & Fixed (v1)

Zero consensus bugs were found. Two non-consensus DoS/hygiene gaps matching post-`175f305` upstream `go-zenon` PRs were identified, filed, and fixed. The file, type and function names below are the v1 ones at the time of the fix; both fixes carry over to v2 as tracked regressions (`RS-01`, `RS-02` in [`docs/BUG_CATALOG.md`](BUG_CATALOG.md)):

1. **Issue [#1](https://github.com/0x3639/zenon-rs/issues/1) -> Fixed in PR [#3](https://github.com/0x3639/zenon-rs/pull/3)** *(ports upstream `go-zenon` PR #350)*:
   - `crates/zenon-vm/src/verifier/momentum.rs::momentum_static` mapped `verify_signature` errors (non-32-byte Ed25519 public keys) to `VerifierError::Internal` instead of `VerifierError::MSignatureInvalid`, bypassing downloader `rejectedCandidates` memory and peer quarantine.
   - Confirmed live in Phase 6 (`bad-pubkey-reoffer peer-drop=false` prior to fix).
2. **Issue [#2](https://github.com/0x3639/zenon-rs/issues/2) -> Fixed in PR [#4](https://github.com/0x3639/zenon-rs/pull/4)** *(ports upstream `go-zenon` PRs #351, #355, #357)*:
   - Read-only `AccountPoolImpl` paths (`get_patch`, `get_account_store`, `get_frontier_account_store`, `get_uncommitted_account_blocks_by_address`) called `get_account_manager_locked`, opening stable account DB snapshots and inserting empty `AccountManager` entries into `AccountPoolInner.managers` for every unseen-address read miss.
   - Confirmed via code audit and Phase 4D RSS probe (`+5.5 MiB` across 1,500 random unseen addresses prior to fix).

### Post-Fix Live Verification (PR #3 + PR #4 Combined, v1)

Rebuilding `znnd` with both PR [#3](https://github.com/0x3639/zenon-rs/pull/3) and PR [#4](https://github.com/0x3639/zenon-rs/pull/4) applied and re-running Phases 1–2, Phase 4 (`accountPool` probe), and Phase 6 (rogue libp2p attacker) on a fresh 6-node mixed cluster confirmed **`0` total findings**:

- **Phase 6 (`PR #350` wire quarantine):** `Rogue libp2p peer -> rs1: bad-pubkey-reoffer peer-drop=true` (matching `go1: bad-pubkey-reoffer peer-drop=true`), confirming `zenon-rs` immediately classifies bad-length Ed25519 pubkey momentums as `VerifierError::MSignatureInvalid` (`ErrDataInvalid`) and drops/quarantines the rogue peer.
- **Phase 4 (`PR #351/#355/#357`):** `27/27` verifier adversarial cases, `36/36` ABI mutation rounds, and `1,500 × 3` unseen-address `accountPool` queries passed with `0` findings (`0` pooled manager allocations verified by `account_pool_read_paths_do_not_allocate_manager_on_miss`).
