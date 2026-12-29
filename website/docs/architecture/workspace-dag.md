---
id: workspace-dag
title: 16-Crate Workspace DAG
sidebar_position: 1
---

# 16-Crate Acyclic Workspace DAG

Every one of the **56 Go package directories** in the `go-zenon/dev` of the first port maps deterministically into **16 workspace crates** under `crates/`: 15 production crates plus the dev-only `zenon-testkit`. Each crate has a layer rank, and `scripts/check_dag.py` enforces `rank(dependency) < rank(crate)` for every internal edge, across `[dependencies]` **and** `[dev-dependencies]`.

## Layer Topology

Arrows point from a dependency to the crate that uses it. Edges implied by a longer path are omitted; the table below lists every direct dependency. `zenon-testkit` (layer `-1`, zero dependencies) is a dev-dependency of most crates and is not drawn.

```mermaid
flowchart TD
    C["L0 · zenon-common"]
    ABI["L1 · zenon-abi"]
    ST["L1 · zenon-store"]
    NOM["L2 · zenon-nom"]
    W["L2 · zenon-wallet"]
    P2P["L2 · zenon-p2p"]
    POW["L3 · zenon-pow"]
    CH["L4 · zenon-chain"]
    CO["L5 · zenon-consensus"]
    VM["L6 · zenon-vm"]
    GEN["L6.5 · zenon-genesis"]
    PR["L7 · zenon-protocol"]
    PI["L8 · zenon-pillar"]
    N["L9 · zenon-node"]
    APP["L9.5 · zenon-app"]

    C --> ABI & ST & W
    ST --> NOM & P2P
    NOM & ABI --> POW
    POW --> CH
    CH --> CO
    CO --> VM
    VM --> GEN
    VM & P2P --> PR
    GEN -. dev .-> PR
    PR & W --> PI
    PI & GEN --> N
    N --> APP
```

## Two Structural Adjustments vs Go's Package Graph

1. **`zenon-abi` extracted from `zenon-vm`:** In Go, `dp`, `chain/*`, `consensus`, `verifier`, and `protocol` import `vm/constants` and `vm/embedded/definition`, while `vm` imports `chain` and `consensus`. Separating `vm/constants`, `vm/abi`, and `vm/embedded/definition` into `zenon-abi` (layer 1) eliminates the crate cycle.
2. **`RpcError` trait in `zenon-common`:** In Go, `common/errors.go` imports `rpc/server` solely for `ErrorCode() int`. Defining `pub trait RpcError` in `zenon-common::errors` removes that upward dependency.

The v2 re-architecture also moved canonical RLP into `zenon-common::rlp` and stateless Ed25519 verification and randomness into `zenon-common::crypto`, so `zenon-pow`, `zenon-vm` and `zenon-genesis` no longer depend on `zenon-wallet`, and split physical storage out of `zenon-common` into `zenon-store`.

## Complete Crate Breakdown

| Layer | Crate | Go Packages Covered | Internal Dependencies | Core Responsibility |
|---:|---|---|---|---|
| -1 | `zenon-testkit` | *(none)* | *(none; dev-only)* | Zero-dependency tape-based shrinking property-test harness |
| 0 | `zenon-common` | `common`, `common/crypto`, `common/types`, `metadata` | *(none)* | Primitives, FIPS-202 SHA3-256 / Keccak-256 / Ed25519 / secp256k1, `Uint<N>`/`Int<N>`/`WireInt`, `protowire` and RLP codecs, ranked `Mutex`/`RwLock`, KV traits, `ProtocolParams` |
| 1 | `zenon-abi` | `vm/constants`, `vm/abi`, `vm/embedded/definition` | common | Embedded constants, ABI pack/unpack + strict canonical re-pack validation, contract definitions |
| 1 | `zenon-store` | `common/db` (physical and overlay storage) | common | `redb` state engine (5 tables), `HeightLog`, `WriteOnceStore`, `AtomicSnapFile`, `FlatOverlay`, `HotStateCache`, `VersionedStore` Stage-5 flusher, `Patch` (`Batch.Dump()`) |
| 2 | `zenon-nom` | `chain/nom` | common, store | `AccountBlock`, `Momentum`, `DetailedMomentum`, stack-safe iterative Protobuf/RLP/JSON codecs |
| 2 | `zenon-wallet` | `wallet` | common | BIP-39 mnemonics, SLIP-0010 Ed25519 derivation, Argon2id + AES-256-GCM keyfiles, keystore manager |
| 2 | `zenon-p2p` | `p2p`, `p2p/discover`, `p2p/legacy`, `p2p/libp2p`, `p2p/switcher` | common, store | Legacy DevP2P/RLPx, P2P-A (`/znn/eth/1`, `/znn/kad/1.0.0`), spork-gated `SwitcherServer` |
| 3 | `zenon-pow` | `pow`, `dp` | common, nom, abi | PoW target/nonce validation and Dynamic Plasma Euclidean resource pricing |
| 4 | `zenon-chain` | `chain`, `chain/store`, `chain/account`, `chain/momentum`, `chain/cache` | common, abi, nom, pow, store | Account/momentum stores, mailbox sequencer, account & momentum pools, ack recency, chain cache, spork/time/delegation indexes |
| 5 | `zenon-consensus` | `consensus`, `consensus/api`, `consensus/storage` | common, abi, nom, chain, store | Pillar election schedule, consensus points, epoch weight & delegation tracking |
| 6 | `zenon-vm` | `verifier`, `vm`, `vm/vm_context`, `vm/embedded/*` | common, abi, nom, pow, chain, consensus, store | Static & contextual verifiers, VM execution context, supervisor, all 12 embedded contracts |
| 6.5 | `zenon-genesis` | `chain/genesis`, `chain/genesis/mock` | common, abi, nom, chain, store, vm (dev: consensus) | Embedded mainnet genesis, custom `genesis.json` loader, mock devnet genesis |
| 7 | `zenon-protocol` | `protocol`, `protocol/downloader`, `protocol/fetcher` | common, abi, nom, pow, chain, consensus, vm, p2p, store (dev: genesis) | P2P handler, downloader, fetcher, broadcaster, peer quarantine, chain bridge, sync pipeline stages |
| 8 | `zenon-pillar` | `pillar` | common, wallet, abi, nom, pow, chain, consensus, vm, protocol, store | Pillar momentum producer worker, content selector, schedule updater |
| 9 | `zenon-node` | `node`, `zenon`, `zenon/mock`, `rpc/*`, integration tests | every production crate in layers 0–8 | Node wiring, pure-Tokio HTTP/1.1 + WebSocket JSON-RPC transport and server, all RPC namespaces, legacy data-dir check, cross-layer test harnesses |
| 9.5 | `zenon-app` | `app`, `cmd/znnd`, `cmd/libznn`, `cmd/devnet-keygen`, `cmd/plasma-setvars`, `test/devnet/genesishash` | common, wallet, abi, nom, pow, genesis, p2p, node (dev: chain, store) | `znnd`, `devnet-keygen`, `plasma-setvars`, `genesishash` binaries and `libznn` C-FFI `cdylib` |

## External Dependencies

The workspace declares exactly **15** direct external crates in `[workspace.dependencies]`: `sha3`, `sha2`, `hmac`, `ed25519-dalek`, `curve25519-dalek`, `k256`, `aes-gcm`, `aes`, `ctr`, `getrandom`, `zeroize`, `serde`, `serde_json`, `redb`, and `tokio` (v1 had 53). `Cargo.lock` resolves them to 73 external packages with 0 duplicate versions, down from 459 entries with 33 duplicated names at Commit 0 (`-84%`). `python3 scripts/check_dag.py --phase 8` fails the build on more than 15 direct crates, more than 75 external lockfile packages, any duplicate version, or a GitHub Action not pinned to a full 40-character commit SHA.

## Cross-Layer Integration Test Placement

All integration tests that need `zenon_node::mock` or `rpc/api` live under `crates/zenon-node/tests/` (`chain_tests.rs`, `protocol_mock_tests.rs`, `verifier_context_test.rs`, `bend_laws.rs`, `bend_selector_rpc.rs`) rather than in lower-crate `[dev-dependencies]`, which would break the layer order and make Cargo compile duplicate incompatible crate graphs.
