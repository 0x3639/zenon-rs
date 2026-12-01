---
id: concurrency-and-ownership
title: Concurrency & Ownership
sidebar_position: 3
---

# Concurrency & Ownership Model

`zenon-rs` translates `go-zenon`'s goroutines and `sync.Mutex` fields into explicit Rust ownership, strict lock ordering, and zero mutable process-globals (specified in `OWNERSHIP.tsv`).

## Mandatory Lock Hierarchy

Locks are acquired in a strict partial order across subsystems to prevent deadlocks:

```text
chain.insert (&InsertGuard)
  └─▶ accountPool.changes
        ├─▶ momentumPool.changes
        ├─▶ chainCache.changes
        ├─▶ accountPool.plasma      (strict leaf lock)
        └─▶ memdbManager.changes    (strict leaf lock)
```

Key invariants enforced in production code and unit tests:

- **Unlock before broadcast:** `MomentumPool` releases its `changes` lock before broadcasting momentum insert/rollback events to listeners (`Consensus`, `AccountPool`, `RpcSubscribe`, `P2P Broadcaster`), preventing re-entrant self-deadlocks.
- **Refresh Dynamic Plasma outside `changes`:** `insert_momentum` and `delete_momentum` refresh the `DynamicPlasma` pricing cache before acquiring `accountPool.changes`.
- **No blocking across `.await`:** Synchronous `parking_lot::Mutex` locks guard short in-memory critical sections and are never held across `.await` suspension points.
- **Read-only pool lookups:** `AccountPoolImpl` read paths (`get_patch`, `get_account_store`, `get_frontier_account_store`, `get_uncommitted_account_blocks_by_address`) use `lookup_account_manager_locked` without opening snapshots or allocating empty managers on cache misses (PR `#4`).

## Zero Mutable Process-Globals

Rather than mutating package-level global variables (as `go-zenon` tests do for spork addresses, clocks, and fusion/stake durations), `zenon-rs` threads an immutable **`Arc<ProtocolParams>`** through every node, chain, VM, consensus, and verifier instance.

This guarantees:
- Deterministic, race-free parallel execution under `cargo test --workspace`.
- Multiple isolated nodes (e.g., devnet mocks or Bend law harnesses) running simultaneously inside one process without cross-talk.

## Memory Safety Boundary

- `#![forbid(unsafe_code)]` is enabled across the core crates (`zenon-pow`, `zenon-chain`, `zenon-consensus`, `zenon-vm`, `zenon-genesis`, `zenon-protocol`, `zenon-pillar`, `zenon-node`, and `zenon-app` binaries).
- Zero `unsafe` blocks exist in `zenon-common`, `zenon-abi`, `zenon-nom`, `zenon-wallet`, or `zenon-p2p`.
- The sole `#[allow(unsafe_code)]` module in the entire workspace is `crates/zenon-app/src/libznn.rs`, exposing the C-ABI `RunNodeWithConfig` entrypoint.
