---
id: intro
title: Overview
sidebar_position: 1
---

# zenon-rs

**zenon-rs** is a pure-Rust full-node and Pillar validator implementation of the **Zenon Network of Momentum (NoM)**, matched byte for byte to the behaviour of [`go-zenon-v1`](https://github.com/0x3639/go-zenon-v1) (`dev` commit `5bc3368`, and its pull request 239). It was first ported from [`zenon-network/go-zenon`](https://github.com/zenon-network/go-zenon) (`175f305`).

:::warning Early Beta Status
`zenon-rs` is an **early beta release** intended for testing, auditing, and mixed-network validation. Do not deploy production Pillar keys without independent review and cold backups.
:::

## Why `zenon-rs`?

- **Client Diversity for Network of Momentum:** Provides a second, memory-safe validator implementation capable of co-producing momentums alongside `go-zenon-v1` without consensus drift.
- **1:1 Behavioral Parity First:** Preserves exact Protobuf, RLP, ABI, JSON-RPC, WebSocket, PoW, Dynamic Plasma, wallet keyfile, spork-gating, and `goleveldb.Batch.Dump()` (`PatchHash` / `ChangesHash`) semantics before any redesign.
- **Pure-Rust Storage (`zenon-store`):** Replaces the Pebble or LevelDB of the Go nodes with one `redb` copy-on-write B+tree (`NomState`, `NomMeta`, `ChainCache`, `ChainCacheRb`, `Consensus` tables), an append-only `HeightLog` for per-height patches and momentums, a 256-shard `HotStateCache`, and a double-buffered Stage-5 flusher, with zero C/C++ build dependencies.
- **Small Dependency Surface:** 15 direct external crates (down from 53 in v1) and 73 external `Cargo.lock` packages with 0 duplicate versions; Protobuf, RLP, the P2P-A libp2p-protocol stack, and the HTTP/WebSocket RPC transport are implemented in-tree.
- **Zero Core `unsafe`:** 15 of the 16 workspace crates `#![forbid(unsafe_code)]`; `zenon-app` denies it and allows it only in the `extern "C"` FFI module `zenon_app::libznn`.
- **Four Layers of Verification:** A sync of the whole live mainnet with `279,839` JSON-RPC answers equal to those of `go-zenon-v1`, 14 golden-vector suites and the recorded JSON-RPC answers of `go-zenon-v1`, 307 machine-checked Bend 2.0.40 + Lean 4.34.0 laws in 11 suites, and a network of three `go-zenon-v1` and three `zenon-rs` pillars that a suite tries to split.

## Feature & Parity Matrix

| Subsystem | Coverage | Notes |
|---|---|---|
| **P2P Transports** | DevP2P/RLPx + P2P-A (in-tree libp2p protocols: `/znn/eth/1`, `/znn/kad/1.0.0`) | Supports live `Libp2pSpork` cutover and direct `"P2PBackend": "libp2p"` cold joins |
| **Embedded Contracts** | `12 / 12` | Plasma, Pillar, Token, Sentinel, Swap, Stake, Accelerator, Spork, HTLC, PTLC, Bridge, Liquidity |
| **Sporks** | `8 / 8` | Accelerator, HTLC, Bridge & Liquidity, Libp2p, Dynamic Plasma, PTLC, Embedded Refund, Epoch Reward Terms |
| **JSON-RPC & WS** | HTTP `35997`, WebSocket `35998` | Full `ledger.*`, `stats.*`, `embedded.*`, and `ledger.subscribe` streams |
| **Binaries & FFI** | `znnd`, `devnet-keygen`, `plasma-setvars`, `genesishash`, `libznn` | Drop-in CLI flag and `config.json` schema parity with `go-zenon-v1` |

## Where to Go Next

- **[Installation](./getting-started/installation)** — Build `znnd` and helper binaries from source (Rust 1.90+).
- **[Running a Node](./getting-started/running-a-node)** — Sync Zenon mainnet into a fresh data directory.
- **[16-Crate Workspace DAG](./architecture/workspace-dag)** — Understand the acyclic crate architecture and Go package mapping.
- **[Bend 2.0.40 Formal Verification](./verification/bend-formal-verification)** — Inspect the 307 machine-checked laws, 250 witnessed mutants, and 48 overlay faults.
- **[Go and Rust Nodes in One Network](./verification/mixed-testnet-fuzzing)** — Three `go-zenon-v1` and three `zenon-rs` pillars that have to agree on everything.
