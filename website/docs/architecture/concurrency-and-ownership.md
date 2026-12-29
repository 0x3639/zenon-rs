---
id: concurrency-and-ownership
title: Concurrency & Ownership
sidebar_position: 3
---

# Concurrency & Ownership Model

`zenon-rs` translates the Go node's goroutines and `sync.Mutex` fields into explicit Rust ownership, a strict ascending lock hierarchy, and zero mutable process-globals. The per-struct mapping (Go concurrency model, Rust owner, lock types, ranks and invariants) is specified in `OWNERSHIP.tsv`.

## Lock Primitives and Rank Checking

Synchronous locks are `zenon_common::sync::{Mutex, RwLock}`: poison-proof wrappers over Rust's futex-backed `std::sync` locks (no `parking_lot`). A lock built with `with_rank(value, lock_rank::Lx)` carries one of eight ranks, `L0` (outermost) to `L7` (innermost leaf).

In debug and test builds every ranked acquisition is checked against a thread-local record of the ranks the thread already holds. Acquiring rank `n` while holding a lock of rank `n` or higher panics with `lock rank inversion detected`, so an ordering mistake fails the test that triggers it instead of deadlocking in production. Release builds skip the check. Locks created with plain `new` (for example the `HotStateCache` shards, the wallet manager lock, or the RPC server's internal maps) carry no rank and are not tracked by the check.

Async lifecycle locks that must be held across `.await` (`Node::state`, `SwitcherServer::lifecycle`, `ModernBackend::lock`, the HTTP/WS servers' `lifecycle`) are `tokio::sync` locks and sit outside the rank scheme.

## Lock Hierarchy (L0–L7)

Locks are always acquired in strictly ascending rank order:

| Rank | Locks (owner::field) | Crate |
|---:|---|---|
| `L0` | `Worker::working`: the pillar producer slot | `zenon-pillar` |
| `L1` | `Chain::insert`, taken through `acquire_insert` as the `InsertGuard` single-writer token | `zenon-chain` |
| `L2` | `ConsensusImpl::lifecycle` | `zenon-consensus` |
| `L3` | Only `WindowedFetcherCoordinator::active_windows` (Stage-1 windowed fetch coordinator in `pipeline/fetcher_stage.rs`, not wired into the live sync path) | `zenon-protocol` |
| `L4` | `AccountPool::ap_mu` (all mutable pool state, including Dynamic Plasma), `ProtocolManager::admission` | `zenon-chain`, `zenon-protocol` |
| `L5` | `MomentumPool::store` (the `VersionedStore`), `ConsensusDb` and `ElectionManager` caches, protocol `PeerSet::peers`, `Downloader::state`, `Fetcher::state`, `BroadcastQueue::state`, `ModernServer` peer and Kademlia tables, Yamux session stream maps | several |
| `L6` | Leaves: the `MomentumEventHub` listener list, `SporkIndex` / `TimestampIndex` / `DelegationIndex`, `ChainCache::last_plasma`, `AdmissionFence::state`, per-peer protocol state, quarantine maps, pillar worker/manager state, per-stream Yamux state | several |
| `L7` | `LocalTaskTracker` (protocol task tracker) | `zenon-protocol` |

The chain path follows the same order:

```text
Worker::working (L0, pillar slot only)
  └─▶ Chain::insert (L1, InsertGuard)
        └─▶ AccountPool::ap_mu (L4)
              └─▶ MomentumPool::store (L5, VersionedStore)
                    └─▶ MomentumEventHub / indexes / ChainCache::last_plasma (L6 leaves)
```

Key invariants:

- **Unlock before callback:** event hubs keep listeners in a copy-on-write `Arc` slice. A broadcast clones the slice, drops the hub lock, and only then calls the listeners. `MomentumPool` drops `store` (`L5`) before broadcasting momentum insert/rollback events (still under `InsertGuard`), because listeners such as `AccountPool` (`L4`) call back into `MomentumPool` and `ChainCache`.
- **Broadcast after the insert lock:** the pillar worker generates its momentum and auto-receive blocks under `Chain::insert` and releases it before broadcasting over P2P.
- **Lock-free readers:** RPC handlers and other readers never take the store lock. They clone an `Arc` of the committed `FrontierView` from an `AtomicView` (16 striped `RwLock` slots, no `unsafe`), and the 256-shard `HotStateCache` serves a hit only when the shard's `commit_tx_id` matches the reader's snapshot.
- **No sync lock across `.await`:** `zenon_common::sync` guards are scoped to short in-memory sections. Code that needs the chain insert lock from async context reaches it through `spawn_blocking` or a dedicated OS thread.
- **IBD fast path:** while the account pool is empty (`uncommitted_count == 0`), frontier reads skip `ap_mu` entirely, and read misses for addresses without a pool manager return a stable view without allocating one.

## Start and Stop Order

`Node` holds its `tokio::sync::RwLock` state lock across `start()`, `unwind_start()`, and `stop()`; `unwind_start()` releases resources directly and never calls `stop()` (which would re-acquire the lock).

```text
Node::new    <DataDir>/.lock (DirLock)
             -> ZenonImpl::new: refuse the data dirs of Go nodes and of zenon-rs v1,
                then open zenon-store under <DataDir>/nom, commit or check the genesis,
                and build Chain and the rest of the core
             -> wallet directory, producer keyfile
             -> SwitcherServer, which asks the chain itself whether Libp2pSpork is active

Node::start  Zenon::init  (chain -> consensus -> event printer -> subscribe -> pillar)
             -> Zenon::start (chain -> consensus -> event printer -> subscribe
                              -> protocol)
             -> HTTP / WebSocket RPC
             -> pillar producer
             -> P2P SwitcherServer LAST

Node::stop   pillar producer
             -> HTTP / WebSocket RPC (end the calls, stop accepting, force-close connections
                after 1 s, wait until no call runs)
             -> P2P SwitcherServer
             -> Zenon::stop (subscribe -> protocol -> event printer
                             -> task group -> consensus
                             -> Chain::stop: Stage-5 drain + store close)
             -> wallet manager
             -> release DirLock
```

**Large merges have a thread of their own:** a commit merges only small runs of the `WriteOnceStore`; `zenon-store-merger` merges large ones beside it, and the next commit puts the result in their place. A stop ends a merge that is under way. A rollback lets it go on, and puts what it deletes in front of it.

## A Panic Stops the Node

As in `go-zenon-v1`, a panic in any task ends the process: `znnd` logs it, stops, and exits with code `2`. Only code that runs inside of `zenon_common::panics::recover` is an exception, and that is where `go-zenon-v1` recovers too, for example around a JSON-RPC handler or the run of the VM on an account-block.

## Stopping

`Node::stop` is idempotent, runs every step even when an earlier one fails, and joins the errors. RPC stops before any storage closes, so no in-flight handler reads a closed store.

## Zero Mutable Process-Globals

Rather than mutating package-level global variables (as `go-zenon` tests do for spork addresses, clocks, and fusion/stake durations), `zenon-rs` threads an immutable **`Arc<ProtocolParams>`** through every node, chain, VM, consensus, and verifier instance.

This guarantees:
- Deterministic, race-free parallel execution under `cargo test --workspace`.
- Multiple isolated nodes (e.g., devnet mocks or Bend law harnesses) running simultaneously inside one process without cross-talk.

## Memory Safety Boundary

- 15 of the 16 workspace crates declare `#![forbid(unsafe_code)]` at the crate root.
- `zenon-app` declares `#![deny(unsafe_code)]` and allows it in exactly one module, `crates/zenon-app/src/libznn.rs`, which exposes the C-ABI entry points `RunNode`, `RunNodeWithConfig` and `StopNode`.
- The v1 concurrency dependencies were replaced by safe in-tree code: `AtomicView` instead of `arc-swap`, std `File::try_lock` (`DirLock`) instead of `fs2`, `zenon_common::sync` instead of `parking_lot`, and `zenon_common::cancel::CancellationToken` instead of `tokio-util`.
