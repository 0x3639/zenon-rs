---
id: intro
title: Overview
sidebar_position: 1
---

# zenon-rs

**zenon-rs** is a pure-Rust full-node and Pillar validator implementation of the **Zenon Network of Momentum (NoM)**, ported 1:1 behaviorally from [`zenon-network/go-zenon`](https://github.com/zenon-network/go-zenon) (`dev` commit `175f30560fa7347880f0c98cabb1ad27ba849f06`, including PRs `#339`, `#344`, `#346`, and `#347`).

:::warning Early Beta Status
`zenon-rs` is an **early beta release** intended for testing, auditing, and mixed-network validation. Do not deploy production Pillar keys without independent review and cold backups.
:::

## Why `zenon-rs`?

- **Client Diversity for Network of Momentum:** Provides a second, memory-safe validator implementation capable of co-producing momentums alongside `go-zenon` without consensus drift.
- **1:1 Behavioral Parity First:** Preserves exact Protobuf, RLP, ABI, JSON-RPC, WebSocket, PoW, Dynamic Plasma, wallet keyfile, spork-gating, and `goleveldb.Batch.Dump()` (`PatchHash` / `ChangesHash`) semantics before any redesign.
- **Pure-Rust `fjall` LSM Storage:** Replaces C/Go LevelDB with a `Send + Sync` pure-Rust LSM-tree engine with zero C/C++ build dependencies and fast transactional crash recovery.
- **Zero Core `unsafe`:** Every crate across Layers 0–8 (plus the `znnd` CLI) forbids `unsafe` code; the sole `unsafe` boundary in the workspace is the `extern "C"` FFI shim in `zenon_app::libznn`.
- **Four Layers of Verification:** Verified via live mainnet sync (`10.83M+` momentums hashed against `go-zenon`, `0` mismatches), 13 golden-vector oracle suites, 160 machine-checked Bend 2.0.40 + Lean 4.34.0 proofs, and a 6-node mixed-validator adversarial fuzz suite.

## Feature & Parity Matrix

| Subsystem | Coverage | Notes |
|---|---|---|
| **P2P Transports** | DevP2P/RLPx + libp2p (`/znn/eth/1`, `/znn/kad/1.0.0`) | Supports live `Libp2pSpork` cutover and direct `"P2PBackend": "libp2p"` cold joins |
| **Embedded Contracts** | `12 / 12` | Plasma, Pillar, Token, Sentinel, Swap, Stake, Accelerator, Spork, HTLC, PTLC, Bridge, Liquidity |
| **Sporks** | `8 / 8` | Accelerator, HTLC, Bridge & Liquidity, Libp2p, Dynamic Plasma, PTLC, Embedded Refund, Epoch Reward Terms |
| **JSON-RPC & WS** | HTTP `35997`, WebSocket `35998` | Full `ledger.*`, `stats.*`, `embedded.*`, and `ledger.subscribe` streams |
| **Binaries & FFI** | `znnd`, `devnet-keygen`, `genesishash`, `libznn` | Drop-in CLI flag and `config.json` schema parity with `go-zenon` |

## Where to Go Next

- **[Installation](./getting-started/installation)** — Build `znnd` and helper binaries from source (Rust 1.90+).
- **[Running a Node](./getting-started/running-a-node)** — Sync Zenon mainnet using a clean `fjall` data directory.
- **[14-Crate Workspace DAG](./architecture/workspace-dag)** — Understand the acyclic crate architecture and Go package mapping.
- **[Bend 2.0.40 Formal Verification](./verification/bend-formal-verification)** — Inspect the 160 machine-checked proofs and 101 witnessed mutants.
- **[6-Node Mixed-Validator Fuzzing](./verification/mixed-testnet-fuzzing)** — Reproduce our 3 Go + 3 Rust adversarial consensus-split testbed.
