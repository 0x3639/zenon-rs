---
id: mixed-testnet-fuzzing
title: 6-Node Mixed-Validator Fuzzing
sidebar_position: 3
---

# 6-Node Mixed-Validator Adversarial Fuzzing

To stress-test real cross-implementation consensus before mainnet Pillar deployment, we built a reproducible **6-node mixed-validator adversarial testbed** (`3 go-zenon + 3 zenon-rs` Pillars + 2 cold cross-sync nodes + a rogue libp2p attacker) in `crates/zenon-node/examples/mixed_testnet_fuzzer/`.

## Architecture & Topology

- **Validators:** `go1`, `go2`, `go3` (`go-zenon/dev 175f305`) + `rs1`, `rs2`, `rs3` (`zenon-rs`) co-producing momentums on Chain ID `69`.
- **Watchdog:** After every phase, compares every momentum (`hash`, `previousHash`, `changesHash`, `version`, `nextFusionPrice`, `nextWorkPrice`, producer) and full embedded RPC state across all running nodes.
- **Deterministic & Isolated:** Uses a devnet-only mnemonic, isolated `--work-dir`, and `--seed` PRNG; never touches `~/.znn` or `~/Library/znn`.

## Running the 10-Phase Suite

:::note Branch Availability
The `mixed_testnet_fuzzer` example binary is introduced by [PR #6](https://github.com/0x3639/zenon-rs/pull/6) (`fuzz/mixed-validator-testnet`). Ensure PR #6 is merged into your checkout (or check out `fuzz/mixed-validator-testnet`) before building the example target.
:::

```bash
# 1. Build reference go-zenon binary
git clone https://github.com/zenon-network/go-zenon.git /tmp/go-zenon-ref
(cd /tmp/go-zenon-ref && git checkout 175f30560fa7347880f0c98cabb1ad27ba849f06 && go build -o /tmp/go-znnd ./cmd/znnd)

# 2. Build zenon-rs binary & fuzzer
cargo build --release --locked -p zenon-app --bin znnd
cargo build --release --locked -p zenon-node --example mixed_testnet_fuzzer

# 3. Run all 10 adversarial phases
cargo run --release --locked -p zenon-node --example mixed_testnet_fuzzer -- \
  --go-znnd /tmp/go-znnd \
  --rs-znnd ./target/release/znnd \
  --work-dir /tmp/zenon-mixed-fuzz \
  --seed 1337 \
  --abi-fuzz-rounds 240
```

## Summary of All 10 Phases

| Phase | Adversarial Scenario | Empirical Outcome |
|---:|---|---|
| **1** | Legacy DevP2P 6-node bootstrap & pre-spork assertions | Both Go & Rust produced bit-for-bit identical `v1` momentums |
| **2** | Live 5-spork activation ladder (`Libp2pSpork` live cutover, `DynamicPlasmaSpork` `v1→v2`, `PTLCSpork`, `EmbeddedRefundSpork`, `EpochRewardTermsSpork`) + S-7/S-7b + PR `#174/#179/#223/#339/#346` | All 5 sporks activated cleanly at exact heights with `0` splits |
| **3** | Full exercise of all 12 embedded contracts + WebSocket `ledger.subscribe` parity | `12 / 12` contracts + WS streams matched `100%` |
| **4** | 27 verifier adversarial rules, 240 ABI mutation fuzz rounds, RPC boundary/batch attacks, `accountPool` lookup-miss probe | `27/27` verifier & `240/240` ABI mutations matched `100%` |
| **5** | 15 simultaneous Go-vs-Rust double-spend races, duplicate token race, 72-block Dynamic Plasma congestion burst | `15/15` single-winner convergence; `nextFusionPrice` hit `1100` with `0` splits |
| **6** | Rogue libp2p `/znn/eth/1` wire attacker (PR `#350` bad Ed25519 pubkeys, tampered `ChangesHash`, 1024-dup `GetBlocksMsg`, invalid side-chains, junk protobuf/TCP) | `0` panics / `0` splits; surfaced Issue `#1` (fixed in PR `#3`) |
| **7** | Abrupt `SIGKILL` WAL recovery (`rs2` + `go2`), full 6-node 25s halt + Rust-first staggered restart (S-5), 4-node quorum loss & recovery | Clean WAL & quorum recovery across all 6 nodes |
| **8** | **Bidirectional 3v3 Network Partition & Competing Fork Reorg:** Go-longer (`zenon-rs` reorgs onto Go) AND Rust-longer (`go-zenon` reorgs onto `zenon-rs`) with conflicting double-spends | Both competing forks rolled back cleanly and converged `100%` |
| **9** | Cold 7th-node cross-implementation genesis sync (`rs-cold ← go1`, `go-cold ← rs1`) with `"P2PBackend": "libp2p"` | Both synced `1..412` bit-for-bit across all 8 sporks + reorged history |
| **10** | Unknown spork emergency halt & S-4c post-halt restart refusal | All 6 validators halted identically at `h = 420` (`enforcementHeight = 421`) |

## Discovered & Fixed Issues

Across **420+ mixed momentums** (`Go = 202`, `Rust = 209`), **zero consensus splits or state divergences** occurred. Two non-consensus DoS/hygiene issues matching post-`175f305` upstream `go-zenon` PRs were identified and fixed:

1. **[Issue #1](https://github.com/0x3639/zenon-rs/issues/1) → [PR #3](https://github.com/0x3639/zenon-rs/pull/3)** *(upstream PR `#350`)*: Classify invalid Ed25519 public-key lengths in `momentum_static` as `VerifierError::MSignatureInvalid` rather than `Internal` so downloader peer quarantine and `rejectedCandidates` engage.
2. **[Issue #2](https://github.com/0x3639/zenon-rs/issues/2) → [PR #4](https://github.com/0x3639/zenon-rs/pull/4)** *(upstream PRs `#351`, `#355`, `#357`)*: Avoid allocating empty `AccountManager` entries or redundant DB snapshots on `AccountPoolImpl` read misses.
