---
id: workspace-dag
title: 14-Crate Workspace DAG
sidebar_position: 1
---

# 14-Crate Acyclic Workspace DAG

Every one of the **56 Go package directories** in `go-zenon/dev` maps deterministically into **14 workspace crates** under `crates/`. The dependency graph is strictly acyclic (enforced across both `[dependencies]` and `[dev-dependencies]`).

## Layer Topology

```mermaid
flowchart TD
    L0["Layer 0 · zenon-common"]
    L1A["Layer 1 · zenon-abi"]
    L1B["Layer 1 · zenon-nom"]
    L1C["Layer 1 · zenon-wallet"]
    L1D["Layer 1 · zenon-p2p"]
    L2["Layer 2 · zenon-pow"]
    L3["Layer 3 · zenon-chain"]
    L4["Layer 4 · zenon-consensus"]
    L5["Layer 5 · zenon-vm"]
    L6A["Layer 6 · zenon-genesis"]
    L6B["Layer 6 · zenon-protocol"]
    L7["Layer 7 · zenon-pillar"]
    L8["Layer 8 · zenon-node"]
    L9["Layer 9 · zenon-app"]

    L0 --> L1A & L1B & L1C & L1D
    L1A & L1B & L1C --> L2
    L1A & L1B & L2 --> L3
    L3 --> L4
    L1C & L2 & L3 & L4 --> L5
    L5 --> L6A
    L1D & L3 & L4 & L5 --> L6B
    L6A -. dev .-> L6B
    L5 & L6B --> L7
    L6A & L6B & L7 --> L8
    L8 --> L9
```

## Two Structural Adjustments vs Go's Package Graph

1. **`zenon-abi` extracted from `zenon-vm`:** In Go, `dp`, `chain/*`, `consensus`, `verifier`, and `protocol` import `vm/constants` and `vm/embedded/definition`, while `vm` imports `chain` and `consensus`. Separating `vm/constants`, `vm/abi`, and `vm/embedded/definition` into Layer 1 (`zenon-abi`) eliminates the crate cycle.
2. **`RpcError` trait in `zenon-common`:** In Go, `common/errors.go` imports `rpc/server` solely for `ErrorCode() int`. Defining `pub trait RpcError` in `zenon-common::errors` removes that upward dependency.

## Complete Crate Breakdown

| Layer | Crate | Go Packages Covered | Core Responsibility |
|---:|---|---|---|
| 0 | `zenon-common` | `common`, `common/crypto`, `common/types`, `common/db`, `metadata` | Primitives, FIPS-202 SHA3-256 / Keccak-256 / Ed25519 / secp256k1, `fjall` LSM KV + `PatchHash`, `ProtocolParams` |
| 1 | `zenon-abi` | `vm/constants`, `vm/abi`, `vm/embedded/definition` | Embedded constants, ABI pack/unpack + strict canonical re-pack validation, contract definitions |
| 1 | `zenon-nom` | `chain/nom` | `AccountBlock`, `Momentum`, `DetailedMomentum`, stack-safe iterative Protobuf/RLP/JSON codecs |
| 1 | `zenon-wallet` | `wallet` | BIP-39 mnemonics, Ed25519 derivation, Argon2id + AES-256-GCM keyfiles, keystore manager |
| 1 | `zenon-p2p` | `p2p`, `p2p/discover`, `p2p/legacy`, `p2p/libp2p`, `p2p/switcher` | Legacy DevP2P/RLPx, libp2p (`/znn/eth/1`, `/znn/kad/1.0.0`), live spork transport switcher |
| 2 | `zenon-pow` | `pow`, `dp` | PoW target/nonce validation and Dynamic Plasma Euclidean resource pricing |
| 3 | `zenon-chain` | `chain`, `chain/store`, `chain/account`, `chain/momentum`, `chain/cache` | Account/momentum stores, mailbox sequencer, account & momentum pools, ack recency, chain cache |
| 4 | `zenon-consensus` | `consensus`, `consensus/api`, `consensus/storage` | Pillar election schedule, consensus points, epoch weight & delegation tracking |
| 5 | `zenon-vm` | `verifier`, `vm`, `vm/vm_context`, `vm/embedded/*` | Static & contextual verifiers, VM execution context, supervisor, all 12 embedded contracts |
| 6 | `zenon-genesis` | `chain/genesis`, `chain/genesis/mock` | Embedded mainnet genesis, custom `genesis.json` loader, mock devnet genesis |
| 6 | `zenon-protocol` | `protocol`, `protocol/downloader`, `protocol/fetcher` | P2P handler, downloader, fetcher, broadcaster, peer quarantine, chain bridge |
| 7 | `zenon-pillar` | `pillar` | Pillar momentum producer worker, content selector, schedule updater |
| 8 | `zenon-node` | `node`, `zenon`, `zenon/mock`, `rpc/*`, integration tests | Node wiring, HTTP/WS JSON-RPC servers, all RPC namespaces, `bend_laws` & `e2e` test harnesses |
| 9 | `zenon-app` | `app`, `cmd/znnd`, `cmd/libznn`, `cmd/devnet-keygen`, `test/devnet/genesishash` | `znnd`, `devnet-keygen`, `genesishash` binaries and `libznn` C-FFI `cdylib` |

## Cross-Layer Integration Test Placement

All integration tests that need `zenon_node::mock` or `rpc/api` live under `crates/zenon-node/tests/` (`chain_tests.rs`, `embedded_tests.rs`, `bend_laws.rs`, `e2e.rs`) rather than lower-crate `[dev-dependencies]`, preventing Cargo from compiling duplicate incompatible crate graphs.
