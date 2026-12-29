---
id: mixed-testnet-fuzzing
title: Go and Rust Nodes in One Network
sidebar_position: 3
---

# Go and Rust Nodes in One Network

Three pillars of [`go-zenon-v1`](https://github.com/zenon-network/go-zenon-v1) and three of `zenon-rs` make one chain in a network of their own, and a suite tries to make them disagree: `crates/zenon-node/examples/mixed_testnet_fuzzer/`. Everything about it is in `docs/MIXED_TESTNET_FUZZING.md`.

## What It Compares

- **Every answer, byte for byte.** After every phase all six nodes get the same few thousand questions: every momentum, every account chain, everything that the read-only RPC methods say about all twelve contracts, and all 82 methods with odd parameters.
- **The whole state, entry by entry,** whenever nodes are down.
- **Refusals** with their code and text, **subscriptions** over WebSocket with every message, and every byte that a node sends to a **hostile peer**.
- **The same chain made three times:** six Go pillars, six Rust pillars, and three and three, with the same keys and the same user blocks. All three chains have to be the same to the last byte.
- **When a pillar begins to produce:** started in its own slot, or far behind the chain, a Rust pillar has to make the same slots as a Go one.
- **Lost slots:** while all six pillars run and know each other, none may miss its slot. The suite counts them for each kind.

## Phases

| Phase | What happens |
|---:|---|
| **1** | Start over legacy devp2p, rules before the sporks |
| **2** | Five sporks are activated while the network runs; nodes restart during the switch to libp2p |
| **3** | All twelve contracts, good calls and refused ones |
| **4** | Blocks that break a rule, broken contract calls, broken RPC requests |
| **5** | Two spends of the same height at once, a burst of large blocks |
| **6** | A hostile peer: 187 attacks on a node of each kind |
| **7** | `SIGKILL`, a halt of all nodes, only two nodes left, `znnd rollback` |
| **8** | A Go fork against a Rust fork, both with contract receives; each side has to give way once |
| **9** | The same chain three times, over the first `Update()` with rewards |
| **10** | Each kind takes the whole chain from only the other kind, over both P2P stacks and after a rollback |
| **11** | An unknown spork stops all nodes at the same height |

## Running It

```bash
git clone https://github.com/zenon-network/go-zenon-v1.git /tmp/go-zenon-v1
git -C /tmp/go-zenon-v1 fetch origin pull/239/head
tools/go-v1-mixed-testnet/build.sh /tmp/go-zenon-v1 /tmp/v1

ZENON_GIT_COMMIT=$(git rev-parse HEAD) cargo build --release --locked -p zenon-app --bin znnd
cargo build --release --locked -p zenon-node --example mixed_testnet_fuzzer

./target/release/examples/mixed_testnet_fuzzer \
  --go-znnd /tmp/v1/bin/znnd --go-statedump /tmp/v1/bin/statedump \
  --rs-znnd ./target/release/znnd \
  --work-dir /tmp/zenon-mixed --base-port 41000 --seed 1337
```

A run takes about 80 minutes. It uses only `127.0.0.1`, a genesis of its own and its work directory.

## Results

Against `go-zenon-v1` `0839de28` (`dev` with pull request #239) on 2026-12-29, all eleven phases, **no finding**:

- 107,651 questions were asked in 20 comparisons, and none was answered differently;
- the whole state was compared 13 times, up to 6,438 entries, and was always equal;
- all 187 attacks of the hostile peer went as `go-zenon-v1` does it;
- `rs1` undid 18 momentums while it ran, and then `go1` 18, and all six had the same chain again;
- Go, Rust and mixed pillars made the same chain;
- while the net was whole, no pillar lost a slot: Go made 145, Rust 134.

That was seed 2390. The seeds 1618, 31415 and 4242, against `5bc3368` and with 171 attacks, had no finding either, nor had five runs with earlier, less strict versions of the suite.

The suite found two differences, which are fixed.

- An empty momentum with a wrong changes hash and a producer that does not have the slot was refused for the producer, and `go-zenon-v1` refuses it for the changes hash. So `zenon-rs` held it against another peer, and did not remember the momentum.
- A Rust pillar left some of its own slots empty that a Go pillar makes. That happened when it was started in its own slot, when it started behind the chain, and when the clock of the machine was corrected. Blocks, state and answers were the same.

One difference is kept, for momentums with account blocks: `zenon-rs` asks for the hash, the signature and the producer before it executes the blocks, and `go-zenon-v1` after that. If such a momentum has a second fault, the logs name different ones. Both refuse it.

The suite of `go-zenon-v1` itself, with two nodes each of `go-zenon`, `go-zenon-v1` and `zenon-rs`, passed all ten phases without a finding as well.

## History: Runs Against `go-zenon`

Before 2026-12-28 the reference was `go-zenon` `175f305`, and the suite had ten phases and compared a choice of fields.

:::note Recorded v1 Baseline & v2 Phase 8 Runs
The table below summarizes the original 10-phase run of `zenon-rs` v1 (commit `64eb6a7`, `--seed 1337`) against `go-zenon` `175f305`. Phase 8 v2 results across both the in-tree `3 go-zenon/dev + 3 zenon-rs v2` harness and the 3-way `2 go-zenon/dev + 2 go-zenon-v1 + 2 zenon-rs v2` harness (`0` chain splits and `0` state divergences, plus the open Phase 10 transient RPC visibility note and Go-side liveness timeouts) are recorded in `docs/BASELINE_MANIFEST.md` §8.4 and `docs/MIXED_TESTNET_FUZZING.md` §7.
:::

| Phase | Adversarial Scenario | Empirical Outcome (v1) |
|---:|---|---|
| **1** | Legacy DevP2P 6-node bootstrap & pre-spork assertions | Both Go & Rust produced bit-for-bit identical `v1` momentums |
| **2** | Live 5-spork activation ladder (`Libp2pSpork` live cutover, `DynamicPlasmaSpork` `v1→v2`, `PTLCSpork`, `EmbeddedRefundSpork`, `EpochRewardTermsSpork`) + S-7/S-7b + PR `#174/#179/#223/#339/#346` | All 5 sporks activated cleanly at exact heights with `0` splits |
| **3** | Full exercise of all 12 embedded contracts + WebSocket `ledger.subscribe` parity | `12 / 12` contracts + WS streams matched `100%` |
| **4** | 27 verifier adversarial rules, 240 ABI mutation fuzz rounds, RPC boundary/batch attacks, `accountPool` lookup-miss probe | `27/27` verifier & `240/240` ABI mutations matched `100%` |
| **5** | 15 simultaneous Go-vs-Rust double-spend races, duplicate token race, 72-block Dynamic Plasma congestion burst | `15/15` single-winner convergence; `nextFusionPrice` hit `1100` with `0` splits |
| **6** | Rogue P2P `/znn/eth/1` wire attacker (PR `#350` bad Ed25519 pubkeys, tampered `ChangesHash`, 1024-dup `GetBlocksMsg`, invalid side-chains, junk protobuf/TCP) | `0` panics / `0` splits; surfaced Issue `#1` (fixed in PR `#3`) |
| **7** | Abrupt `SIGKILL` crash recovery (`rs2` + `go2`), full 6-node 25s halt + Rust-first staggered restart (S-5), 4-node quorum loss & recovery | Clean crash & quorum recovery across all 6 nodes |
| **8** | **Bidirectional 3v3 Network Partition & Competing Fork Reorg:** Go-longer (`zenon-rs` reorgs onto Go) AND Rust-longer (`go-zenon` reorgs onto `zenon-rs`) with conflicting double-spends | Both competing forks rolled back cleanly and converged `100%` |
| **9** | Cold 7th-node cross-implementation genesis sync (`rs-cold ← go1`, `go-cold ← rs1`) with `"P2PBackend": "libp2p"` | Both synced `1..412` bit-for-bit across all 8 sporks + reorged history |
| **10** | Unknown spork emergency halt & S-4c post-halt restart refusal | All 6 validators halted identically at `h = 420` (`enforcementHeight = 421`) |

### Issues Found Then

Across **420+ mixed momentums** (`Go = 202`, `Rust = 209`) in the v1 baseline run, **zero consensus splits or state divergences** occurred. Two non-consensus DoS/hygiene issues matching post-`175f305` upstream `go-zenon` PRs were identified and fixed:

1. **[Issue #1](https://github.com/0x3639/zenon-rs/issues/1) → [PR #3](https://github.com/0x3639/zenon-rs/pull/3)** *(upstream PR `#350`)*: Classify invalid Ed25519 public-key lengths in `momentum_static` as `VerifierError::MSignatureInvalid` rather than `Internal` so downloader peer quarantine and `rejectedCandidates` engage.
2. **[Issue #2](https://github.com/0x3639/zenon-rs/issues/2) → [PR #4](https://github.com/0x3639/zenon-rs/pull/4)** *(upstream PRs `#351`, `#355`, `#357`)*: Avoid allocating empty `AccountManager` entries or redundant DB snapshots on `AccountPoolImpl` read misses.
